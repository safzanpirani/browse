//! `scroll` with x and y: the wheel moves what is at that point, by the distance asked for, once. Against a real
//! headless Chromium (skipped when none is installed; set BROWSE_TEST_CHROME).

mod support;

use serde_json::{Value, json};
use support::Harness;

const ASKED: f64 = 1420.0;

const PAGE: &str = r#"<!doctype html><title>Lists</title>
<style>body{margin:0;height:9000px} .list{position:absolute;top:50px;width:250px;height:300px;overflow:auto} .tall{height:5000px}</style>
<div class="list" id="list" style="left:20px"><div class="tall">Rows</div><p id="item" style="position:absolute;top:100px">Item</p></div>
<x-list></x-list>
<iframe id="frame" style="position:absolute;top:400px;left:20px;width:250px;height:150px;border:0" src="/lists-inner"></iframe>
<div id="map" style="position:absolute;top:400px;left:300px;width:250px;height:150px"></div>
<script>
  document.querySelector('x-list').attachShadow({ mode: 'open' }).innerHTML =
    '<div id="inner" style="position:absolute;top:50px;left:300px;width:250px;height:300px;overflow:auto"><div style="height:5000px">Shadow rows</div></div>'
  // Handles the wheel itself, as a map or an editor does.
  window.turned = 0
  document.querySelector('#map').addEventListener('wheel', (event) => { event.preventDefault(); window.turned += event.deltaY }, { passive: false })
</script>"#;

/// Where everything stands: document, list, shadow list, iframe, and what the map's own handler got.
async fn positions(h: &Harness) -> Vec<f64> {
    let code = "[scrollY, document.querySelector('#list').scrollTop, document.querySelector('x-list').shadowRoot.querySelector('#inner').scrollTop, document.querySelector('#frame').contentWindow.scrollY, window.turned]";
    let text = h.ok("eval", json!({ "expression": code, "world": "main" })).await;
    serde_json::from_str::<Vec<f64>>(&text).unwrap_or_else(|_| panic!("{text}"))
}

async fn each_place_moves_once(human: bool) {
    let Some(h) = Harness::start(human).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    h.server.page("/lists-inner", r#"<!doctype html><body style="margin:0;height:5000px">Framed</body>"#);
    let url = h.server.page("/lists", PAGE);
    // Which of `positions` moves, the call that moves it, and whether the result can say where it stands.
    let places: [(usize, Value, bool); 7] = [
        (1, json!({ "x": 150, "y": 200 }), true),
        (2, json!({ "x": 420, "y": 200 }), true),
        (0, json!({ "x": 700, "y": 300 }), true),
        (3, json!({ "x": 150, "y": 470 }), false),
        (4, json!({ "x": 420, "y": 470 }), false),
        // Without a point the document is watched, and a list still moves once. (Lists in shadow roots don't count as
        // nested when browse picks the point, so the page's wheel lands on that one.)
        (1, json!({ "selector": "#item" }), false),
        (2, json!({}), false),
    ];
    for (moves, mut call, reported) in places {
        h.ok("navigate", json!({ "url": url })).await;
        call["deltaY"] = json!(ASKED);
        let result = h.json("scroll", call.clone()).await;
        let now = positions(&h).await;
        for (index, at) in now.iter().enumerate() {
            let expected = if index == moves { ASKED } else { 0.0 };
            assert!((at - expected).abs() <= 3.0, "human {human}, {call}: {now:?}");
        }
        if reported {
            assert!((result["scrollY"].as_f64().unwrap() - ASKED).abs() <= 3.0, "human {human}, {call}: {result}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wheel_moves_what_is_at_the_point_once() {
    each_place_moves_once(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_human_like_wheel_moves_what_is_at_the_point_once() {
    each_place_moves_once(true).await;
}

/// A list at its end hands the wheel to the page, unless it keeps it to itself; then nothing moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_at_its_end_passes_the_wheel_on() {
    let Some(h) = Harness::start(false).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    let url = h.server.page("/lists-end", PAGE);
    h.ok("navigate", json!({ "url": url })).await;
    h.ok("eval", json!({ "expression": "document.querySelector('#list').scrollTop = 99999; return 1" })).await;
    let end = positions(&h).await[1];
    let passed = h.json("scroll", json!({ "x": 150, "y": 200, "deltaY": 400 })).await;
    let now = positions(&h).await;
    assert!((now[0] - 400.0).abs() <= 3.0 && now[1] == end && passed["scrollHeight"].as_f64().unwrap() > 8_000.0, "{now:?} {passed}");
    h.ok("eval", json!({ "expression": "scrollTo(0, 0); document.querySelector('#list').style.overscrollBehavior = 'contain'; return 1" })).await;
    let kept = h.json("scroll", json!({ "x": 150, "y": 200, "deltaY": 400 })).await;
    let now = positions(&h).await;
    assert!(now[0] == 0.0 && now[1] == end && kept["atBottom"] == json!(true), "{now:?} {kept}");
    let error = h.err("scroll", json!({ "x": 5_000, "y": 200, "deltaY": 400 })).await;
    assert!(error.contains("outside the viewport"), "{error}");
}
