//! Small page helpers over `browse_core::TabDriver`.

use browse_core::{CallOptions, Evaluated, Realm, Returns, TabDriver, Viewport as DriverViewport, World};
use serde_json::Value;

use crate::bail_user;

pub(crate) type Viewport = DriverViewport;

pub(crate) async fn viewport(driver: &dyn TabDriver) -> anyhow::Result<Viewport> {
    let mut viewport = driver.viewport().await?;
    // A background tab can keep reporting the emulated visual viewport while it is still laid out, and rasterized,
    // at its real (layout) size. The layout viewport is what the screenshot surface actually holds.
    if let Some(width) = viewport.layout_width.filter(|w| *w > 0.0) {
        viewport.width = width;
    }
    if let Some(height) = viewport.layout_height.filter(|h| *h > 0.0) {
        viewport.height = height;
    }
    Ok(viewport)
}

/// Live page geometry in CSS pixels, read from the page itself. `Page.getLayoutMetrics` can report a stale scroll
/// offset or the pre-emulation viewport size for a background tab while the compositor rasterizes the live layout.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Live {
    pub page_x: f64,
    pub page_y: f64,
    pub width: f64,
    pub height: f64,
    pub content_width: f64,
    pub content_height: f64,
}

const LIVE: &str = r#"(() => {
  const de = document.documentElement;
  // In quirks mode the root element's clientHeight is the document's height, not the viewport's.
  const root = document.compatMode === 'BackCompat' ? document.body : de;
  const se = document.scrollingElement || root;
  const finite = (value) => typeof value === "number" && Number.isFinite(value);
  const width = root?.clientWidth || window.innerWidth;
  const height = root?.clientHeight || window.innerHeight;
  return {
    pageX: finite(window.scrollX) ? window.scrollX : (se ? se.scrollLeft : 0),
    pageY: finite(window.scrollY) ? window.scrollY : (se ? se.scrollTop : 0),
    width: width,
    height: height,
    contentWidth: Math.max(se?.scrollWidth || 0, width),
    contentHeight: Math.max(se?.scrollHeight || 0, height),
  };
})()"#;

pub(crate) async fn live(driver: &dyn TabDriver) -> Option<Live> {
    // A paused renderer or a viewer without an isolated world must not hold up a compositor capture.
    let value = tokio::time::timeout(std::time::Duration::from_secs(2), evaluate(driver, LIVE)).await.ok()?.ok()?;
    let number = |key: &str| value.get(key).and_then(Value::as_f64).filter(|n| n.is_finite());
    let width = number("width").filter(|n| *n > 0.0)?;
    let height = number("height").filter(|n| *n > 0.0)?;
    Some(Live {
        page_x: number("pageX")?,
        page_y: number("pageY")?,
        width,
        height,
        content_width: number("contentWidth").unwrap_or(width).max(width),
        content_height: number("contentHeight").unwrap_or(height).max(height),
    })
}

/// Evaluates `expression` in the driver's isolated world of the tab's main frame and returns its JSON value.
pub(crate) async fn evaluate(driver: &dyn TabDriver, expression: &str) -> anyhow::Result<Value> {
    let frames = driver.frames().await?;
    let main = frames
        .first()
        .ok_or_else(|| anyhow::anyhow!("the page has no main frame"))?
        .id
        .clone();
    let realm = Realm { frame: main, world: World::Isolated };
    let opts = CallOptions { returns: Returns::Json, await_promise: true, user_activation: false };
    match driver.evaluate(&realm, expression, opts).await? {
        Ok(Evaluated::Json(value)) => Ok(value),
        Ok(_) => Ok(Value::Null),
        Err(err) => bail_user!("{}", err.message),
    }
}
