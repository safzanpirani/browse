//! The page as it is after a call, added to that call's own result, so an agent needs no `snapshot` call to see what its
//! action did or why it failed. Measured 2026-12-23: half the turns of a run with single actions were such snapshots,
//! and most failed scripts guessed a selector and had to look at the page before the next try.

use std::time::Duration;

use browse_core::{TabId, ToolContext};
use serde_json::{Map, Value, json};

use crate::snapshot::{self, Unasked};
use crate::tools::{Ctx, open_tab};

/// How long the outline may take; a page that can't be read in time keeps the result without it.
const TIMEOUT: Duration = Duration::from_secs(3);
/// More than this is cut at a line end: enough for a form or a results list, not for a whole article.
const MAX_CHARS: usize = 3_000;

tokio::task_local! {
    pub(crate) static CALL_DEADLINE: tokio::time::Instant;
}

// A lent tab, handoff or restricted tab needs an explicit request to read its content.
pub(crate) async fn permitted(ctx: &ToolContext, tab: TabId) -> bool {
    ctx.browser.tabs().await.is_ok_and(|tabs| tabs.iter().any(|t| t.tab == tab && may_show(t)))
}

fn may_show(tab: &browse_core::TabInfo) -> bool {
    !tab.lent && tab.handoff.is_none() && !tab.options.read_only && tab.options.allowed_origins.is_none()
}

// Leave room to return the completed action before its outer timeout fires.
async fn optional(work: impl Future<Output = Option<String>>) -> Option<String> {
    let budget = CALL_DEADLINE.try_with(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now())
        .saturating_sub(Duration::from_millis(100)).min(TIMEOUT)).unwrap_or(TIMEOUT);
    if budget.is_zero() {
        return None;
    }
    tokio::time::timeout(budget, work).await.ok().flatten()
}

/// Adds `page` to an action's result: what changed on the page since the agent last saw it, or its outline when there is
/// nothing to compare with (a new document). Not in a script (it asks for what it needs), while a dialog pauses the
/// page, or when nothing changed.
pub(crate) async fn add_page(c: &Ctx, result: &mut Map<String, Value>) {
    if browse_core::is_in_script() || c.page.dialog().is_some() || c.page.pending_navigation().is_some() {
        return;
    }
    if let Some(text) = optional(async {
        if !permitted(&c.ctx, c.page.tab()).await {
            return None;
        }
        snapshot::snapshot(&c.page, &c.tab_state, &options(true, Unasked::Usual)).await.ok()
    }).await && !unchanged(&text)
    {
        result.insert("page".into(), json!(cut(&text)));
    }
}

/// Nothing to tell: an empty page, or no changed line and no changed note (a note quotes plain text such as a result).
fn unchanged(text: &str) -> bool {
    text.trim().is_empty() || text.starts_with("0 additions, 0 removals,")
}

/// Whether seeing the page helps after this error: its target wasn't found, wasn't unique or couldn't be used, or it
/// waited for something the page never showed.
pub fn helps_with(error: &str) -> bool {
    ["No element matches", "it must match one", "to be visible", "is not visible", "is disabled", "is not editable", "Can't reach", "no visible box", "timed out after", "Timed out after", "is stale", "Unknown snapshot ref"]
        .iter()
        .any(|part| error.contains(part))
}

/// The text added to an error that names a target ([helps_with]): the page as it is now, with refs to retry with.
pub async fn after_error(ctx: &ToolContext, tab: Option<TabId>, error: &str) -> Option<String> {
    let tab = tab?;
    if browse_core::is_in_script() || !helps_with(error) {
        return None;
    }
    let text = tokio::time::timeout(TIMEOUT + Duration::from_secs(1), async {
        if !permitted(ctx, tab).await {
            return None;
        }
        let c = open_tab(ctx, tab).await.ok()?;
        let options = options(false, if error.contains("is stale") || error.contains("Unknown snapshot ref") { Unasked::NewRefsForLookalikes } else { Unasked::Usual });
        snapshot::snapshot(&c.page, &c.tab_state, &options).await.ok()
    })
    .await
    .ok()
    .flatten()?;
    (!text.trim().is_empty()).then(|| format!("\n\nThe page now (use these refs or names; no snapshot call needed):\n{}", cut(&text)))
}

pub(crate) fn options(delta: bool, unasked: Unasked) -> snapshot::Options {
    // A frame can be a different signed-in site. Reading it requires an explicit snapshot.
    let args = json!({ "delta": delta, "frames": false, "timeout": TIMEOUT.as_millis() as u64 });
    snapshot::Options { unasked: Some(unasked), ..snapshot::Options::from_args(&args) }
}

fn cut(text: &str) -> String {
    if text.chars().count() <= MAX_CHARS {
        return text.trim_end().to_string();
    }
    let head: String = text.chars().take(MAX_CHARS).collect();
    let head = head.rsplit_once('\n').map_or(head.as_str(), |(lines, _)| lines);
    let left = text.lines().count() - head.lines().count();
    format!("{head}\n… {left} more lines: snapshot shows them, or its `find` the ones you need")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_optional_read_cannot_spend_the_last_of_the_action_budget() {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        let result = CALL_DEADLINE.scope(deadline, optional(async { panic!("started a read without enough time") })).await;
        assert_eq!(result, None);
    }

    #[test]
    fn private_tabs_require_an_explicit_read() {
        let mut tab = browse_core::TabInfo::simple(1);
        assert!(may_show(&tab));
        tab.lent = true;
        assert!(!may_show(&tab));
        tab.lent = false;
        tab.options.allowed_origins = Some(vec!["example.org".into()]);
        tab.url = "https://other.test/".into();
        assert!(!may_show(&tab));
    }

    #[test]
    fn a_long_outline_is_cut_at_a_line_end_and_says_how_much_is_left() {
        let line = "- button \"Save\" [ref=e1]";
        assert_eq!(cut(&format!("{line}\n")), line);
        let text = vec![line; 200].join("\n");
        let cut = cut(&text);
        assert!(cut.chars().count() < MAX_CHARS + 100);
        let kept = cut.lines().filter(|l| *l == line).count();
        assert!(cut.ends_with(&format!("… {} more lines: snapshot shows them, or its `find` the ones you need", 200 - kept)), "{cut}");
    }

    #[test]
    fn only_errors_about_a_target_show_the_page() {
        assert!(helps_with("No element matches selector \"#x\" (waited 10000 ms)"));
        assert!(helps_with("Selector \"input\" matches 2 elements; it must match one."));
        assert!(helps_with("TimeoutError: waitForFunction timed out after 60000 ms"));
        assert!(!helps_with("ReferenceError: x is not defined"));
        assert!(!helps_with("url must be a string"));
    }
}
