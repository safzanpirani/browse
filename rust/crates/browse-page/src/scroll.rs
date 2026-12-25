//! What a wheel moves, and waiting for it: the scroller at a point, whether it moved, and `scroll` with x and y.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use crate::human::Point;
use crate::input::Input;
use crate::page::{Arg, ElementOr, TabPage, v};

/// scroll's `x` and `y`: both, with a wheel distance, and nothing else that says where to scroll.
pub(crate) fn point_arg(args: &Value, dx: f64, dy: f64) -> Result<Option<Point>> {
    let given = |key: &str| args.get(key).is_some_and(|value| !value.is_null());
    if !given("x") && !given("y") {
        return Ok(None);
    }
    let Some(point) = crate::actions::point_arg(args) else { bail!("scroll needs both x and y, as numbers") };
    if ["ref", "selector", "to"].into_iter().any(given) {
        bail!("scroll takes x and y or a ref, selector or to, not both");
    }
    if ["deltaX", "deltaY"].into_iter().any(|key| given(key) && !args[key].is_number()) {
        bail!("deltaX and deltaY must be numbers");
    }
    if dx == 0.0 && dy == 0.0 {
        bail!("scroll with x and y needs deltaX or deltaY");
    }
    Ok(Some(point))
}

/// Turns the wheel at exactly `at`, once, and reports the scroller there.
pub(crate) async fn at_point(page: &Arc<TabPage>, input: &mut Input<'_>, out: &mut Map<String, Value>, at: Point, dx: f64, dy: f64) -> Result<()> {
    crate::actions::ensure_in_viewport(input, at).await?;
    let main = page.main_frame();
    let scroller = match page.call_element_result(&main, "scrollerAt", vec![v(at.x), v(at.y), v(dx), v(dy)], false).await? {
        ElementOr::Element(element) => Some(element),
        ElementOr::Status(_) => None,
    };
    let read = || async {
        match &scroller {
            Some(element) => page.call_element(element, "scrollState", vec![], false).await,
            None => page.call_value(&main, "scrollState", vec![Arg::Value(Value::Null)], false).await,
        }
    };
    let start = read().await?;
    // A human-like pointer lands on the point itself, not beside it.
    if input.human() {
        input.mark_aimed(at);
    }
    wheel(page, input, at, dx, dy).await?;
    report(out, &settle(&read, &start).await?);
    Ok(())
}

/// Give Chrome a chance to publish hit-test data after navigation *before* dispatch. Neither a stationary
/// document nor a missing wheel event proves a drop: an earlier capture listener can stop propagation.
pub(crate) async fn wheel(page: &Arc<TabPage>, input: &mut Input<'_>, at: Point, dx: f64, dy: f64) -> Result<()> {
    if input.human() {
        return input.wheel(at, dx, dy).await;
    }
    let frame = page.main_frame();
    let ready = page.call_value(&frame, "nextFrame", vec![v(120)], false);
    // A hidden tab can pause animation frames and throttle the helper's own timeout.
    let _ = tokio::time::timeout(Duration::from_millis(150), ready).await;
    input.wheel_direct(at, dx, dy).await
}

fn still(start: &Value, now: &Value) -> bool {
    now["x"] == start["x"] && now["y"] == start["y"]
}

pub(crate) fn report(out: &mut Map<String, Value>, state: &Value) {
    let y = state["y"].as_f64().unwrap_or(0.0);
    let height = state["height"].as_f64().unwrap_or(0.0);
    let client = state["clientHeight"].as_f64().unwrap_or(0.0);
    out.insert("scrollX".into(), state["x"].clone());
    out.insert("scrollY".into(), json!(y));
    out.insert("scrollHeight".into(), json!(height));
    out.insert("viewportHeight".into(), json!(client));
    out.insert("atBottom".into(), json!(y + client >= height - 2.0));
}

/// The scroll position once scrolling settles: it moved from `start` and held still for 150 ms, or it never moved
/// within 400 ms; at most about 1.2 s.
pub(crate) async fn settle<F, Fut>(read: &F, start: &Value) -> Result<Value>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let began = std::time::Instant::now();
    let mut state = read().await?;
    let mut still_since = std::time::Instant::now();
    while began.elapsed() < Duration::from_millis(1_200) {
        let moved = !still(start, &state);
        if moved && still_since.elapsed() >= Duration::from_millis(150) {
            break;
        }
        if !moved && began.elapsed() >= Duration::from_millis(400) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let next = read().await?;
        if !still(&state, &next) {
            still_since = std::time::Instant::now();
        }
        state = next;
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_needs_both_numbers_a_distance_and_no_other_target() {
        let check = |args: Value| point_arg(&args, args["deltaX"].as_f64().unwrap_or(0.0), args["deltaY"].as_f64().unwrap_or(0.0));
        assert!(check(json!({ "deltaY": 5 })).unwrap().is_none());
        assert!(check(json!({ "x": 0, "y": 0, "deltaY": 5 })).unwrap().is_some());
        for (args, says) in [
            (json!({ "x": 1, "deltaY": 5 }), "both x and y"),
            (json!({ "x": 1, "y": 2, "deltaX": "bad", "deltaY": 5 }), "must be numbers"),
            (json!({ "x": 1, "y": 2 }), "needs deltaX or deltaY"),
            (json!({ "x": 1, "y": 2, "deltaY": 5, "ref": "e1" }), "not both"),
            (json!({ "x": 1, "y": 2, "deltaY": 5, "selector": "#a" }), "not both"),
            (json!({ "x": 1, "y": 2, "to": "top" }), "not both"),
        ] {
            assert!(check(args.clone()).unwrap_err().to_string().contains(says), "{args}");
        }
    }
}
