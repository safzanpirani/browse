//! The page as it is after a call, added to that call's own result, so an agent needs no `snapshot` call to see what its
//! action did or why it failed. Measured 2026-12-23: half the turns of a run with single actions were such snapshots,
//! and most failed scripts guessed a selector and had to look at the page before the next try.

use std::time::Duration;

use browse_core::{TabId, ToolContext, ToolOutput};
use serde_json::{Map, Value, json};

use crate::snapshot;
use crate::tools::{Ctx, open_tab};

/// What an action's result may take longer for the page in it.
const AFTER_ACTION: Duration = Duration::from_millis(300);
/// The same for a new document, whose first read sets up browse's scripts, and for an error.
const ONCE: Duration = Duration::from_secs(1);
/// More than this is cut at a line end: enough for a form or a results list, not for a whole article.
const MAX_CHARS: usize = 3_000;

tokio::task_local! {
    pub(crate) static CALL_DEADLINE: tokio::time::Instant;
}

// A lent, handed-off or read-only tab, and a restricted one that left its sites, needs an explicit request to read it.
pub(crate) async fn permitted(ctx: &ToolContext, tab: TabId, delta: bool) -> Option<snapshot::Options> {
    let info = ctx.browser.tabs().await.ok()?.into_iter().find(|t| t.tab == tab && may_show(t))?;
    let mut options = options(delta);
    if info.options.allowed_origins.is_some() {
        if !ctx.browser.within_allowlist(tab, &info.url).await {
            return None;
        }
        // Relay events can lag behind a redirect. Check the same URL in the capture's JS turn.
        options.allowed_url = Some(info.url);
    }
    Some(options)
}

fn may_show(tab: &browse_core::TabInfo) -> bool {
    !tab.lent && tab.handoff.is_none() && !tab.options.read_only
}

/// `work` within `limit`, and within what the call has left to return a finished action. Err when it took longer.
async fn within<T>(limit: Duration, work: impl Future<Output = Option<T>>) -> Result<Option<T>, ()> {
    let left = CALL_DEADLINE.try_with(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now()).saturating_sub(Duration::from_millis(100))).unwrap_or(limit);
    if left.is_zero() {
        return Err(());
    }
    tokio::time::timeout(limit.min(left), work).await.map_err(|_| ())
}

/// Adds `page` to an action's result: what changed on the page since the agent last saw it, or its outline when there is
/// nothing to compare with (a new document) or controls got new refs. Not in a script (it asks for what it needs), while
/// a dialog pauses the page, or when nothing changed.
pub(crate) async fn add_page(c: &Ctx, result: &mut Map<String, Value>) {
    let limit = if result.contains_key("navigated") { ONCE } else { AFTER_ACTION };
    if browse_core::is_in_script() || c.page.dialog().is_some() || c.page.pending_navigation().is_some() {
        return;
    }
    let read = within(limit, async {
        let options = permitted(&c.ctx, c.page.tab(), true).await?;
        snapshot::snapshot(&c.page, &c.tab_state, &options).await.ok()
    });
    match read.await {
        Ok(Some(text)) if !unchanged(&text) => {
            result.insert("page".into(), json!(cut(&text)));
        }
        Ok(_) => {}
        Err(()) => {
            // Nothing was shown, so the next comparison starts from the last snapshot the agent did see.
            c.tab_state.refs.lock().unwrap().shown = None;
            result.insert("page".into(), json!("still changing or slow to read; call snapshot to see it"));
        }
    }
}

/// Nothing to tell: an empty page, or no changed line and no changed note (a note quotes plain text such as a result).
fn unchanged(text: &str) -> bool {
    text.trim().is_empty() || text.starts_with("0 additions, 0 removals,")
}

/// Whether seeing the page helps after this error: its target wasn't found, wasn't unique or couldn't be used, or it
/// waited for something the page never showed.
pub fn helps_with(error: &str) -> bool {
    [
        "No element matches",
        "it must match one",
        "to be visible",
        "is not visible",
        "is hidden (waited",
        "is disabled",
        "is not editable",
        "is read-only; waited",
        "Can't reach",
        "no visible box",
        "keeps moving",
        "kept moving",
        "kept re-rendering",
        "was removed from the page",
        "timed out after",
        "Timed out after",
        "is stale",
        "refs are stale",
        "Unknown snapshot ref",
    ]
    .iter()
    .any(|part| error.contains(part))
}

/// A failed call's message, with the page as it is now when that helps with the next try.
pub(crate) async fn error_output(ctx: &ToolContext, tab: Option<&Value>, args: &Value, error: anyhow::Error) -> ToolOutput {
    let fresh = crate::stale::fresh_snapshot(ctx, args, &error).await;
    let message = crate::page::call_error(ctx, tab, error).await;
    let now = match fresh {
        Some(fresh) => Some(fresh),
        None => after_error(ctx, browse_core::require_tab(args).ok(), &message).await,
    };
    ToolOutput::error(message + now.as_deref().unwrap_or(""))
}

/// The text added to an error that names a target ([helps_with]): the page as it is now, with refs to retry with.
pub async fn after_error(ctx: &ToolContext, tab: Option<TabId>, error: &str) -> Option<String> {
    let tab = tab?;
    if browse_core::is_in_script() || !helps_with(error) {
        return None;
    }
    let text = within(ONCE, async {
        let options = permitted(ctx, tab, false).await?;
        let c = open_tab(ctx, tab).await.ok()?;
        snapshot::snapshot(&c.page, &c.tab_state, &options).await.ok()
    })
    .await
    .ok()
    .flatten()?;
    (!text.trim().is_empty()).then(|| format!("\n\nThe page now (use these refs or names; no snapshot call needed):\n{}", cut(&text)))
}

fn options(delta: bool) -> snapshot::Options {
    // A frame can be a different signed-in site. Reading it requires an explicit snapshot.
    let args = json!({ "delta": delta, "frames": false, "timeout": ONCE.as_millis() as u64 });
    snapshot::Options { unasked: true, ..snapshot::Options::from_args(&args) }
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
        let result = CALL_DEADLINE.scope(deadline, within(AFTER_ACTION, async { panic!("started a read without enough time") })).await;
        assert_eq!(result, Err::<Option<()>, ()>(()));
    }

    #[test]
    fn private_tabs_require_an_explicit_read() {
        let mut tab = browse_core::TabInfo::simple(1);
        assert!(may_show(&tab));
        tab.lent = true;
        assert!(!may_show(&tab));
        tab.lent = false;
        tab.options.read_only = true;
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
        assert!(helps_with("button \"Go\" keeps moving (it is animating); waited 10000 ms"));
        assert!(helps_with("textbox \"Code\" is read-only; waited 10000 ms"));
        assert!(!helps_with("tab 3 is read-only"));
        assert!(!helps_with("ReferenceError: x is not defined"));
        assert!(!helps_with("url must be a string"));
    }
}
