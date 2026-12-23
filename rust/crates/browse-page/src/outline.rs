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

/// Adds `page` to an action's result: what changed on the page since the agent last saw it, or its outline when there is
/// nothing to compare with (a new document). Not in a script (it asks for what it needs), while a dialog pauses the
/// page, or when nothing changed.
pub(crate) async fn add_page(c: &Ctx, result: &mut Map<String, Value>) {
    if browse_core::is_in_script() || c.page.dialog().is_some() || c.page.pending_navigation().is_some() {
        return;
    }
    let options = options(true, Unasked::Usual);
    if let Ok(Ok(text)) = tokio::time::timeout(TIMEOUT, snapshot::snapshot(&c.page, &c.tab_state, &options)).await
        && !unchanged(&text)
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
        let c = open_tab(ctx, tab).await.ok()?;
        let options = options(false, if error.contains("is stale") || error.contains("Unknown snapshot ref") { Unasked::NewRefsForLookalikes } else { Unasked::Usual });
        let text = snapshot::snapshot(&c.page, &c.tab_state, &options).await;
        c.page.release().await;
        text.ok()
    })
    .await
    .ok()
    .flatten()?;
    (!text.trim().is_empty()).then(|| format!("\n\nThe page now (use these refs or names; no snapshot call needed):\n{}", cut(&text)))
}

fn options(delta: bool, unasked: Unasked) -> snapshot::Options {
    let args = json!({ "delta": delta, "timeout": TIMEOUT.as_millis() as u64 });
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
