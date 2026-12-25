//! What a wheel moves, and waiting for it: the scroller at a point, whether it moved, and `scroll` with x and y.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use crate::human::Point;
use crate::input::Input;
use crate::page::{Arg, Element, ElementOr, TabPage, v};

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
    if dx == 0.0 && dy == 0.0 {
        bail!("scroll with x and y needs deltaX or deltaY");
    }
    Ok(Some(point))
}

/// Turns the wheel at exactly `at`, once, and reports the scroller there.
pub(crate) async fn at_point(page: &Arc<TabPage>, input: &mut Input<'_>, out: &mut Map<String, Value>, at: Point, dx: f64, dy: f64) -> Result<()> {
    crate::actions::ensure_in_viewport(input, at).await?;
    let main = page.main_frame();
    let (scroller, unseen) = match page.call_element_result(&main, "scrollerAt", vec![v(at.x), v(at.y), v(dx), v(dy)], false).await? {
        ElementOr::Element(element) => (Some(element), false),
        ElementOr::Status(status) => (None, status == "unseen"),
    };
    let read = || async {
        match &scroller {
            Some(element) => page.call_element(element, "scrollState", vec![], false).await,
            None => page.call_value(&main, "scrollState", vec![Arg::Value(Value::Null)], false).await,
        }
    };
    let start = read().await?;
    page.call_value(&main, "wheelWatch", vec![], false).await?;
    // A human-like pointer lands on the point itself, not beside it.
    if input.human() {
        input.mark_aimed(at);
    }
    input.wheel(at, dx, dy).await?;
    let mut state = settle(&read, &start).await?;
    // Right after a navigation Chrome can drop a wheel it can't hit-test yet. One that reached the page is never sent
    // again: a map or an editor may have used it without anything here moving.
    if !unseen && still(&start, &state) && room(&start, dx, dy) && page.call_value(&main, "wheelArrived", vec![], false).await? == json!(false) {
        input.wheel_direct(at, dx, dy).await?;
        state = settle(&read, &start).await?;
    }
    report(out, &state);
    Ok(())
}

/// The scroller a wheel at `at` moves before the document, and where it stands. Inside an iframe, the one around `element`.
pub(crate) async fn nested(page: &Arc<TabPage>, element: Option<&Element>, at: Point, dx: f64, dy: f64) -> Option<(Element, Value)> {
    let main = page.main_frame();
    let found = match element.filter(|e| e.frame != main) {
        Some(element) => page.call_element_result(&element.frame, "scrollerOf", vec![Arg::Element(element.clone()), v(dx), v(dy)], false).await,
        None => page.call_element_result(&main, "scrollerAt", vec![v(at.x), v(at.y), v(dx), v(dy)], false).await,
    };
    let Ok(ElementOr::Element(scroller)) = found else { return None };
    let state = page.call_element(&scroller, "scrollState", vec![], false).await.ok()?;
    Some((scroller, state))
}

pub(crate) async fn nested_moved(page: &Arc<TabPage>, nested: &Option<(Element, Value)>) -> bool {
    let Some((scroller, start)) = nested else { return false };
    page.call_element(scroller, "scrollState", vec![], false).await.is_ok_and(|now| !still(start, &now))
}

pub(crate) fn still(start: &Value, now: &Value) -> bool {
    now["x"] == start["x"] && now["y"] == start["y"]
}

/// Whether a scroller standing at `start` can go the way of the wheel.
pub(crate) fn room(start: &Value, dx: f64, dy: f64) -> bool {
    let of = |key: &str| start[key].as_f64().unwrap_or(0.0);
    if dy > 0.0 {
        of("y") + of("clientHeight") < of("height") - 2.0
    } else if dy < 0.0 {
        of("y") > 0.0
    } else if dx > 0.0 {
        of("x") + of("clientWidth") < of("width") - 2.0
    } else {
        of("x") > 0.0
    }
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
            (json!({ "x": 1, "y": 2 }), "needs deltaX or deltaY"),
            (json!({ "x": 1, "y": 2, "deltaY": 5, "ref": "e1" }), "not both"),
            (json!({ "x": 1, "y": 2, "deltaY": 5, "selector": "#a" }), "not both"),
            (json!({ "x": 1, "y": 2, "to": "top" }), "not both"),
        ] {
            assert!(check(args.clone()).unwrap_err().to_string().contains(says), "{args}");
        }
    }
}
