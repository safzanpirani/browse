//! The omp fork's end-to-end checks against a real headless Chromium (skipped when none is installed; set
//! BROWSE_TEST_CHROME).

mod support;

use serde_json::{Value, json};
use support::Harness;

macro_rules! harness {
    ($human:expr) => {
        match Harness::start($human).await {
            Some(h) => h,
            None => {
                eprintln!("no Chromium found; skipping");
                return;
            }
        }
    };
}

fn ref_of(snapshot: &str, needle: &str) -> String {
    let line = snapshot.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("no line with {needle:?} in:\n{snapshot}"));
    let start = line.find("ref=").expect("ref") + 4;
    line[start..].split([']', ' ']).next().unwrap().to_string()
}

/// A direct eval is capped for an agent's context; the same call from an execute script gets the whole JSON value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eval_is_capped_for_agents_and_whole_for_execute() {
    let h = harness!(false);
    let url = h.server.page("/eval-size", "<!doctype html><title>Eval size</title>");
    h.json("navigate", json!({ "url": url })).await;
    let expression = "'x'.repeat(150000)";

    let cut = h.ok("eval", json!({ "expression": expression })).await;
    assert!(cut.ends_with("… [truncated: the result is 150002 characters; return less, or pick the fields you need]"), "{cut}");
    assert!(serde_json::from_str::<Value>(&cut).is_err(), "a cut value is not JSON");

    let eval = h.tools.iter().find(|tool| tool.spec().name == "eval").unwrap().clone();
    let output = browse_core::in_script(eval.call(h.ctx.clone(), json!({ "tab": 1, "expression": expression }))).await.unwrap();
    assert!(!output.is_error, "{}", support::text_of(&output));
    let value: Value = serde_json::from_str(&support::text_of(&output)).expect("the whole value is JSON");
    assert_eq!(value.as_str().map(str::len), Some(150_000));
}

/// A menu item whose popover shifts after the pointer moves toward it still gets the click: the click path
/// re-checks the element's click point after moving the pointer, instead of pressing at the stale point
/// (which lands outside the menu, where mousedown closes it without committing the selection). Also, a visible
/// element is not scrolled into view first, so an overlay's scroll handler cannot move it at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn menu_item_click_follows_a_menu_that_shifts_after_the_pointer_moves() {
    let h = harness!(true);
    let url = h.server.page(
        "/react-menu",
        r#"<!doctype html><title>New repository</title>
<style>
body { height: 2000px; margin: 0; font: 16px sans-serif }
#visibility { position: absolute; left: 40px; top: 40px; }
#menu { position: absolute; left: 40px; top: 90px; width: 220px; border: 1px solid #ccc; background: #fff }
#menu [role=menuitemradio] { height: 40px; line-height: 40px; padding: 0 8px; }
</style>
<button id="visibility" aria-haspopup="menu" aria-expanded="false">Choose visibility: Public</button>
<div id="menu" role="menu" hidden>
  <div role="menuitemradio" aria-checked="true" tabindex="0" data-value="public">Public</div>
  <div role="menuitemradio" aria-checked="false" tabindex="0" data-value="private">Private</div>
</div>
<script>
document.title = 'New repository';
const visibility = document.getElementById('visibility');
const menu = document.getElementById('menu');
let selected = 'Public';
let shifted = false;
window.events = [];
// An outside mousedown closes the popover without committing a selection, as a React popover does.
document.addEventListener('mousedown', (event) => {
  if (menu.hidden || menu.contains(event.target) || visibility.contains(event.target)) return;
  menu.hidden = true;
  visibility.setAttribute('aria-expanded', 'false');
}, true);
visibility.addEventListener('click', () => {
  menu.hidden = !menu.hidden;
  visibility.setAttribute('aria-expanded', String(!menu.hidden));
});
for (const item of menu.querySelectorAll('[role=menuitemradio]')) {
  item.addEventListener('mousedown', () => window.events.push('mousedown:' + item.dataset.value));
  item.addEventListener('mouseup', () => window.events.push('mouseup:' + item.dataset.value));
  item.addEventListener('click', () => {
    window.events.push('click:' + item.dataset.value);
    selected = item.dataset.value === 'private' ? 'Private' : 'Public';
    visibility.textContent = 'Choose visibility: ' + selected;
    menu.hidden = true;
    visibility.setAttribute('aria-expanded', 'false');
  });
}
// A hover/layout change or scroll handler moves the popover while the pointer is travelling to it.
document.addEventListener('mousemove', () => {
  if (menu.hidden || shifted) return;
  shifted = true;
  menu.style.top = '220px';
});
</script>"#,
    );
    h.ok("navigate", json!({ "url": url })).await;
    h.ok("click", json!({ "selector": "#visibility" })).await;
    let snapshot = h.ok("snapshot", json!({})).await;
    let private = ref_of(&snapshot, "menuitemradio \"Private\"");
    let clicked = h.json("click", json!({ "ref": private })).await;
    assert!(clicked["clicked"].as_str().unwrap().contains("menuitemradio \"Private\""), "{clicked}");
    let text = h.ok("eval", json!({ "expression": "document.getElementById('visibility').textContent" })).await;
    assert_eq!(text, "\"Choose visibility: Private\"");
    let events = h.ok("eval", json!({ "expression": "window.events.join(',')", "world": "main" })).await;
    assert_eq!(events, "\"mousedown:private,mouseup:private,click:private\"");
    let hidden = h.ok("eval", json!({ "expression": "document.getElementById('menu').hidden" })).await;
    assert_eq!(hidden, "true");
    let scroll = h.ok("eval", json!({ "expression": "window.scrollY" })).await;
    assert_eq!(scroll, "0", "clicking a visible menu item does not scroll the page");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moving_button_only_needs_another_move_when_the_pointer_misses() {
    let h = harness!(true);
    let url = h.server.page(
        "/moving-button",
        r#"<!doctype html><button style="position:absolute;left:40px;top:30px;width:120px">Save</button>
<script>
const button = document.querySelector('button');
let shift = 10;
let flee = false;
document.onmousemove = (event) => {
  if (flee) { button.style.left = (event.clientX > 300 ? 40 : 500) + 'px'; return; }
  button.style.left = (button.offsetLeft + shift) + 'px';
  shift = -shift;
};
document.onmousedown = () => document.title = 'pressed';
button.onclick = () => { document.title = 'saved'; flee = true; };
</script>"#,
    );
    h.ok("navigate", json!({ "url": url })).await;
    h.ok("click", json!({ "selector": "button" })).await;
    assert_eq!(h.ok("eval", json!({ "expression": "document.title" })).await, "\"saved\"");
    let error = tokio::time::timeout(std::time::Duration::from_secs(20), h.err("click", json!({ "selector": "button" }))).await.unwrap();
    assert!(error.contains("kept moving"), "{error}");
    assert_eq!(h.ok("eval", json!({ "expression": "document.title" })).await, "\"saved\"");
}
