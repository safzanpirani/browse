//! The Labs feature `staleSnapshot`: a page tool that refuses a stale snapshot ref also returns a fresh snapshot, so
//! the agent can retry with a current ref instead of spending a call on `snapshot`. The call still fails: the stale
//! ref is refused before any input reaches it.

use std::time::Duration;

use browse_core::ToolContext;
use serde_json::Value;

use crate::snapshot;
use crate::target;
use crate::tools::open;

/// The Labs feature this belongs to (`browse_relay::settings::LABS`).
pub(crate) const LAB: &str = "staleSnapshot";

/// How long the fresh snapshot may take; past that (or on any error) the stale message stands alone.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);

/// An automatic retry outline must not replace existing refs or the explicit diff baseline.
pub(crate) async fn fresh_snapshot(ctx: &ToolContext, args: &Value, error: &anyhow::Error) -> Option<String> {
    if !target::is_stale_ref(error) {
        return None;
    }
    let tab = browse_core::require_tab(args).ok()?;
    if !ctx.browser.lab_enabled(tab, LAB).await || !crate::outline::permitted(ctx, tab).await {
        return None;
    }
    let options = crate::outline::options(false, snapshot::Unasked::NewRefsForLookalikes);
    let text = tokio::time::timeout(SNAPSHOT_TIMEOUT + Duration::from_secs(1), async {
        let c = open(ctx, args).await.ok()?;
        snapshot::snapshot(&c.page, &c.tab_state, &options).await.ok()
    })
    .await
    .ok()
    .flatten()?;
    Some(with_snapshot(&text))
}

fn with_snapshot(text: &str) -> String {
    let text = if text.trim().is_empty() { "(the page has nothing to show)" } else { text };
    format!("\n\nFresh snapshot (use these refs, no need to call snapshot again):\n{text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_stale_message() {
        assert!(with_snapshot("+ button \"Continue\" [ref=e2]").starts_with("\n\nFresh snapshot"));
        assert!(with_snapshot(" ").ends_with("(the page has nothing to show)"));
    }
}
