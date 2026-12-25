//! Keys that may leave the field they were sent to: a code split over one-letter boxes, `press` with several keys, and a
//! field that the page swaps for another one. Against a real headless Chromium (skipped when none is installed; set
//! BROWSE_TEST_CHROME).

mod support;

use serde_json::{Value, json};
use support::Harness;

/// Boxes that pass the focus on by themselves once they hold a digit.
const PASS_ON: &str = r#"<script>
  window.boxes = [...document.querySelectorAll('.box')]
  boxes.forEach((box, i) => box.addEventListener('input', () => { if (box.value) boxes[i + 1]?.focus() }))
</script>"#;

async fn values(h: &Harness) -> Value {
    serde_json::from_str(&h.ok("eval", json!({ "expression": "boxes.map((box) => box.value).join('')", "world": "main" })).await).unwrap()
}

fn ref_of(text: &str, needle: &str) -> String {
    let line = text.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("no line with {needle:?} in:\n{text}"));
    line[line.find("ref=").expect("ref") + 4..].split([']', ' ']).next().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_code_follows_the_focus_through_its_one_letter_boxes() {
    let Some(h) = Harness::start(true).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    let boxes = |attributes: &str| (1..=6).map(|i| format!("<div><input class=\"box\" aria-label=\"Digit {i}\" {attributes}></div>")).collect::<String>();
    let labelled = format!("<div><input class=\"box\" aria-label=\"Digit 1\" maxlength=\"6\" autocomplete=\"one-time-code\"></div>{}", boxes("maxlength=\"1\"").split_once("</div>").unwrap().1);
    for (name, body) in [
        ("form", format!("<form><input type=\"hidden\" name=\"csrf\">{}<button>Verify</button></form>", boxes("maxlength=\"1\" inputmode=\"numeric\""))),
        ("loose", format!("<input aria-label=\"Email\"><section>{}</section>", boxes("maxlength=\"1\" type=\"tel\""))),
        ("autocomplete", format!("<ul><li>{labelled}</li></ul>")),
    ] {
        let url = h.server.page(&format!("/{name}"), &format!("<!doctype html><title>Code</title><h1>Enter the code</h1>{body}{PASS_ON}"));
        for (tool, by_ref) in [("fill", true), ("fill", false), ("type", true)] {
            h.ok("navigate", json!({ "url": url })).await;
            let key = if tool == "fill" { "value" } else { "text" };
            let mut args = json!({ (key): "123456" });
            if by_ref {
                args["ref"] = json!(ref_of(&h.ok("snapshot", json!({})).await, "\"Digit 1\""));
            } else {
                args["selector"] = json!(".box >> nth=0");
            }
            h.ok(tool, args).await;
            assert_eq!(values(&h).await, "123456", "{name}, {tool}, by ref: {by_ref}");
        }
    }
}

/// Only the next box of the same code may take over: not another field, a box further on, or another code's box.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_code_goes_nowhere_but_the_next_box() {
    let Some(h) = Harness::start(true).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    let url = h.server.page("/strays", r#"<!doctype html><title>Code</title>
<form><input class="box" aria-label="Digit 1" maxlength="1"><input class="box" aria-label="Digit 2" maxlength="1"><input class="box" aria-label="Digit 3" maxlength="1">
<input class="box" id="plain" aria-label="Note"></form><form><input class="box" id="other" maxlength="1"></form>
<script>window.boxes = [...document.querySelectorAll('.box')]</script>"#);
    for stray in ["boxes[2]", "boxes[3]", "boxes[4]"] {
        for by_ref in [true, false] {
            h.ok("navigate", json!({ "url": url })).await;
            h.ok("eval", json!({ "expression": format!("boxes[0].oninput = () => {stray}.focus(); return 1"), "world": "main" })).await;
            let mut args = json!({ "value": "123" });
            if by_ref {
                args["ref"] = json!(ref_of(&h.ok("snapshot", json!({})).await, "\"Digit 1\""));
            } else {
                args["selector"] = json!(".box >> nth=0");
            }
            let error = h.err("fill", args).await;
            assert!(error.contains("lost focus") || error.contains("stale"), "{stray}: {error}");
            assert_eq!(values(&h).await, "1", "{stray}, by ref: {by_ref}");
        }
    }
}

/// `press` with several keys drives a menu: the first key goes to the target, the others to what it focused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn later_keys_of_a_press_go_where_the_first_one_led() {
    for human in [false, true] {
        let Some(h) = Harness::start(human).await else {
            eprintln!("no Chromium found; skipping");
            return;
        };
        let url = h.server.page("/menu", r#"<!doctype html><title>Menu</title><button id="open">Actions</button>
<div role="menu"><div role="menuitem" tabindex="-1">Copy</div><div role="menuitem" tabindex="-1">Move</div></div>
<script>
  const items = [...document.querySelectorAll('[role=menuitem]')]
  document.addEventListener('keydown', (event) => {
    if (event.key === 'ArrowDown') items[items.indexOf(document.activeElement) + 1]?.focus()
    if (event.key === 'Enter') document.title = 'chose ' + document.activeElement.textContent
  })
</script>"#);
        for by_ref in [true, false] {
            h.ok("navigate", json!({ "url": url })).await;
            let mut args = json!({ "key": ["ArrowDown", "ArrowDown", "Enter"] });
            if by_ref {
                args["ref"] = json!(ref_of(&h.ok("snapshot", json!({})).await, "\"Actions\""));
            } else {
                args["selector"] = json!("#open");
            }
            h.ok("press", args).await;
            assert_eq!(h.ok("eval", json!({ "expression": "document.title" })).await, "\"chose Move\"", "human {human}, by ref: {by_ref}");
        }
    }
}

/// The page's own answer to the typing, in the field's list item or table row, is no other item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hint_beside_the_field_does_not_stop_the_typing() {
    let Some(h) = Harness::start(true).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    let url = h.server.page("/hint", r#"<!doctype html><title>Sign up</title><h1>Sign up</h1><form><ul>
<li><label>Nickname <input id="name"></label> <span id="hint"></span></li></ul></form>
<script>document.querySelector('#name').oninput = () => { document.querySelector('#hint').textContent = 'Too short' }</script>"#);
    h.ok("navigate", json!({ "url": url })).await;
    let id = ref_of(&h.ok("snapshot", json!({})).await, "textbox \"Nickname\"");
    h.ok("fill", json!({ "ref": id, "value": "Ada" })).await;
    assert_eq!(h.ok("eval", json!({ "expression": "document.querySelector('#name').value" })).await, "\"Ada\"");
}

/// A search box that the page swaps for another one when it gets the focus, as Wikipedia does: `limit` times, `how` puts
/// `next` in the place of `field`. `sent` is all text that reached any field, and Other must stay empty.
fn swapping(limit: u32, how: &str) -> String {
    format!(
        r#"<!doctype html><title>Search</title><form><input name="search" aria-label="Search"></form><input id="other" aria-label="Other">
<script>
  window.made = 0
  window.sent = ''
  const watch = (field) => field.addEventListener('focus', () => {{
    if (made >= {limit}) return
    made++
    const next = field.cloneNode()
    watch(next)
    {how}
  }})
  watch(document.querySelector('[name=search]'))
  document.addEventListener('input', (event) => {{ sent += event.data }})
</script>"#
    )
}

/// How often the box was swapped, what it holds now, what any field got, and what the other field holds.
async fn swapped(h: &Harness) -> Value {
    h.json("eval", json!({ "expression": "[made, document.querySelector('[name=search]').value, sent, document.querySelector('#other').value]", "world": "main" })).await
}

const SWAPS: [(&str, &str); 3] = [
    ("focused", "field.replaceWith(next); next.focus()"),
    ("left alone", "field.replaceWith(next)"),
    ("after the event", "queueMicrotask(() => { field.replaceWith(next); next.focus() })"),
];

fn keys_for(tool: &str) -> Value {
    match tool {
        "press" => json!({ "key": ["a", "d", "a"] }),
        "type" => json!({ "text": "ada" }),
        _ => json!({ "value": "ada" }),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_selector_finds_the_field_that_took_the_place_of_the_first() {
    for human in [true, false] {
        let Some(h) = Harness::start(human).await else {
            eprintln!("no Chromium found; skipping");
            return;
        };
        for (name, how) in SWAPS {
            let url = h.server.page("/swap", &swapping(1, how));
            for tool in ["fill", "type", "press"] {
                h.ok("navigate", json!({ "url": url })).await;
                let mut args = keys_for(tool);
                args["selector"] = json!("input[name=search]");
                h.ok(tool, args).await;
                assert_eq!(swapped(&h).await, json!([1, "ada", "ada", ""]), "{tool}, {name}, human {human}");
            }
        }
    }
}

/// A ref means the one element it was given for, and a page that never stops swapping gets an error instead of a loop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ref_and_an_endless_swap_are_refused_before_a_key() {
    for human in [true, false] {
        let Some(h) = Harness::start(human).await else {
            eprintln!("no Chromium found; skipping");
            return;
        };
        for tool in ["fill", "type", "press"] {
            for (name, how) in SWAPS {
                h.ok("navigate", json!({ "url": h.server.page("/once", &swapping(1, how)) })).await;
                let mut args = keys_for(tool);
                args["ref"] = json!(ref_of(&h.ok("snapshot", json!({})).await, "\"Search\""));
                let error = h.err(tool, args).await;
                assert!(error.contains("stale") || error.contains("did not take focus"), "{tool}, {name}, human {human}: {error}");
                assert_eq!(swapped(&h).await, json!([1, "", "", ""]), "{tool}, {name}, human {human}");
            }
            h.ok("navigate", json!({ "url": h.server.page("/always", &swapping(1000, "field.replaceWith(next)")) })).await;
            let mut args = keys_for(tool);
            args["selector"] = json!("input[name=search]");
            let error = h.err(tool, args).await;
            assert!(error.contains("so was the element that took its place; nothing was typed"), "{tool}, human {human}: {error}");
            assert_eq!(swapped(&h).await, json!([2, "", "", ""]), "{tool}, human {human}");
        }
    }
}

/// The swap can come at any moment of the typing: the text is whole and there once, or the call says that it isn't.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_swap_never_types_twice() {
    let Some(h) = Harness::start(true).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    let text = "ada lovelace";
    let mut whole = 0;
    for delay in [0, 10, 30, 80] {
        let url = h.server.page("/late", &swapping(1, &format!("setTimeout(() => {{ field.replaceWith(next); next.focus() }}, {delay})")));
        for (tool, key) in [("fill", "value"), ("type", "text")] {
            h.ok("navigate", json!({ "url": url })).await;
            let output = h.call(tool, json!({ "selector": "input[name=search]", (key): text })).await;
            let now = swapped(&h).await;
            let sent = now[2].as_str().unwrap();
            assert!(text.starts_with(sent), "{tool} after {delay} ms: {now}");
            if output.is_error {
                assert!(sent.len() < text.len() && now[3] == "", "{tool} after {delay} ms: {now} {}", support::text_of(&output));
            } else {
                whole += 1;
                assert_eq!(now, json!([1, text, text, ""]), "{tool} after {delay} ms");
            }
        }
    }
    eprintln!("{whole} of 8 went through");
}

/// A search box that the page swaps for a new one after the second letter, and that one after the next. `carry` makes the
/// swap, with `box`, `next` and the page's `other` field.
fn swapping_midway(markup: &str, carry: &str) -> String {
    format!(
        r#"<!doctype html><title>Search</title><form>{markup}</form><input id="other" aria-label="Other">
<script>
  window.made = 0
  window.sent = ''
  const other = document.querySelector('#other')
  const watch = (box) => box.addEventListener('input', () => {{
    if (box.value.length < 2 || made >= 2) return
    made++
    const next = document.createElement('input')
    next.name = 'search'
    next.type = box.type
    watch(next)
    {carry}
  }})
  document.addEventListener('input', (event) => {{ sent += event.data }}, true)
  watch(document.querySelector('[name=search]'))
</script>"#
    )
}

const SEARCH: &str = r#"<input name="search" type="search" aria-label="Search">"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn typing_goes_on_in_the_field_that_took_over_the_letters() {
    let Some(h) = Harness::start(true).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    let once = |carry: &str| format!("if (made > 1) return; {carry}");
    let label = format!("<label id=\"label\">Search {SEARCH}</label>");
    for (name, markup, selector, carry) in [
        ("carried", SEARCH, "input[name=search]", "next.value = box.value; box.replaceWith(next); next.focus()"),
        // An attribute sets the value too, but leaves the caret before it.
        ("caret at the start", SEARCH, "input[name=search]", "next.setAttribute('value', box.value); box.replaceWith(next); next.focus(); next.setSelectionRange(0, 0)"),
        ("in a label", label.as_str(), "#label", "next.value = box.value; box.replaceWith(next); next.focus()"),
    ] {
        let url = h.server.page("/midway", &swapping_midway(markup, &once(carry)));
        for (tool, key) in [("fill", "value"), ("type", "text")] {
            h.ok("navigate", json!({ "url": url })).await;
            h.ok(tool, json!({ "selector": selector, (key): "Ada Lovelace" })).await;
            let now = swapped(&h).await;
            assert_eq!((&now[1], &now[2], &now[3]), (&json!("Ada Lovelace"), &json!("Ada Lovelace"), &json!("")), "{tool}, {name}: {now}");
        }
    }
}

/// Every doubt ends the typing: no letter goes to a field that lacks the ones before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn typing_ends_where_the_new_field_is_not_the_old_one_for_sure() {
    let Some(h) = Harness::start(true).await else {
        eprintln!("no Chromium found; skipping");
        return;
    };
    let label = format!("<label id=\"label\">Search {SEARCH}</label>");
    let swap = "next.value = box.value; box.replaceWith(next); next.focus()";
    for (name, markup, selector, carry, value) in [
        ("not carried", SEARCH, "input[name=search]", "box.replaceWith(next); next.focus()".to_string(), ""),
        ("not carried, in a label", label.as_str(), "#label", "box.replaceWith(next); next.focus()".into(), ""),
        ("changed", SEARCH, "input[name=search]", format!("{swap}; next.value = 'xx'"), "xx"),
        ("more than was typed", SEARCH, "input[name=search]", format!("{swap}; next.value += '!'"), "Ad!"),
        ("another field focused", SEARCH, "input[name=search]", "next.value = box.value; box.replaceWith(next); other.focus()".into(), "Ad"),
        ("no field focused", SEARCH, "input[name=search]", "next.value = box.value; box.replaceWith(next)".into(), "Ad"),
        ("another kind", SEARCH, "input[name=search]", format!("next.type = 'password'; {swap}"), "Ad"),
        ("two fields match", SEARCH, "input[name=search]", format!("{swap}; next.after(next.cloneNode())"), "Ad"),
        ("the old field stays", SEARCH, "input[name=search]", "next.name = 'new'; next.value = box.value; box.after(next); next.focus()".into(), "Ad"),
    ] {
        let url = h.server.page("/doubt", &swapping_midway(markup, &carry));
        for (tool, key) in [("fill", "value"), ("type", "text")] {
            h.ok("navigate", json!({ "url": url })).await;
            let error = h.err(tool, json!({ "selector": selector, (key): "Ada Lovelace" })).await;
            assert!(error.contains("lost focus or changed during input"), "{tool}, {name}: {error}");
            assert_eq!(swapped(&h).await, json!([1, value, "Ad", ""]), "{tool}, {name}");
        }
    }
    // A ref means the first field only, and a second swap is one too many.
    let url = h.server.page("/midway", &swapping_midway(SEARCH, swap));
    for by_ref in [true, false] {
        for (tool, key) in [("fill", "value"), ("type", "text")] {
            h.ok("navigate", json!({ "url": url })).await;
            let mut args = json!({ (key): "Ada Lovelace" });
            if by_ref {
                args["ref"] = json!(ref_of(&h.ok("snapshot", json!({})).await, "\"Search\""));
            } else {
                args["selector"] = json!("input[name=search]");
            }
            let error = h.err(tool, args).await;
            assert!(error.contains("lost focus") || error.contains("stale"), "{tool}, by ref {by_ref}: {error}");
            let typed = if by_ref { "Ad" } else { "Ada" };
            assert_eq!(swapped(&h).await, json!([typed.len() - 1, typed, typed, ""]), "{tool}, by ref {by_ref}");
        }
    }
}
