//! A snapshot ref means one node of one item, and is refused once it could mean another: against a real headless
//! Chromium (skipped when none is installed; set BROWSE_TEST_CHROME).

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

/// The refs of the lines that hold `needle`, in page order.
fn refs_of(snapshot: &str, needle: &str) -> Vec<String> {
    let id = |line: &str| line.split("[ref=").nth(1)?.split([']', ' ']).next().map(str::to_string);
    snapshot.lines().filter(|line| line.contains(needle)).filter_map(id).collect()
}

async fn eval(h: &Harness, expression: &str) -> Value {
    h.json("eval", json!({ "expression": expression, "world": "main" })).await
}

/// A list whose rows are redrawn three ways: keyed (nodes move with their item), by index (nodes stay, their text
/// changes) and from scratch (every node is new). `clicks` holds the item each press acted on.
const LIST: &str = r#"<!doctype html><title>List</title><main><h1>Files</h1><ul id="list"></ul></main>
<script>
  let items = [], mode = 'keyed', label = 'Delete', next = 0, nodes = new Map(), clicks = [], seed = 1
  const list = document.getElementById('list')
  const random = (n) => { seed = (seed * 48271) % 2147483647; return seed % n }
  const row = (item) => {
    const li = document.createElement('li')
    li.innerHTML = '<span></span> <button></button>'
    li.item = item
    li.lastChild.textContent = label
    li.lastChild.onclick = () => clicks.push(li.item)
    return li
  }
  const write = (li, item) => { li.item = item; li.firstChild.textContent = item }
  const draw = () => {
    if (mode === 'keyed') list.replaceChildren(...items.map((item) => { if (!nodes.has(item)) nodes.set(item, row(item)); write(nodes.get(item), item); return nodes.get(item) }))
    else if (mode === 'index') {
      while (list.children.length > items.length) list.lastChild.remove()
      items.forEach((item, i) => { if (!list.children[i]) list.append(row(item)); write(list.children[i], item) })
    } else list.replaceChildren(...items.map((item) => { const li = row(item); write(li, item); return li }))
  }
  const start = (s, m, l) => {
    seed = s * 7919 + 1; mode = m; label = l; clicks = []; nodes = new Map(); list.replaceChildren()
    items = Array.from({ length: 2 + random(5) }, () => 'file ' + next++)
    draw()
    return items
  }
  window.redraw = (kind, target) => {
    const others = items.filter((item) => item !== target)
    if (kind === 'remove target') items = others
    if (kind === 'remove another') items = items.filter((item) => item !== others[random(others.length)])
    if (kind === 'insert first') items = ['file ' + next++, ...items]
    if (kind === 'sort') items = items.map((item) => [random(1000), item]).sort((a, b) => a[0] - b[0]).map((pair) => pair[1])
    if (kind === 'reverse') items = items.slice().reverse()
    if (kind === 'swap text') items = items.map((item) => item === target ? 'file ' + next++ : item)
    draw()
  }
  const schedule = (kind, target, when, delay) => {
    const round = clicks // a change that comes after its round is over stays out of the next one
    const change = (...args) => { if (clicks === round) window.redraw(...args) }
    if (kind === 'none') return
    if (when === 'now') change(kind, target)
    if (when === 'later') setTimeout(() => change(kind, target), delay)
    if (when === 'pointer') window.addEventListener('pointermove', () => setTimeout(() => change(kind, target), delay % 40), { once: true })
  }
</script>"#;

/// 200 random lists, redraws and moments, from before the click to the middle of the pointer's trip: the press acts on
/// the row the ref was given for, or on none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ref_never_presses_another_row() {
    let h = harness!(true);
    let url = h.server.page("/list", LIST);
    h.json("navigate", json!({ "url": url })).await;
    let (mut pressed, mut refused) = (0, 0);
    for round in 0u64..200 {
        let pick = |n: u64, salt: u64| (round * 2_654_435_761 + salt * 40_503) / 7 % n;
        let mode = ["keyed", "index", "fresh"][pick(3, 1) as usize];
        let label = ["Delete", "Open"][pick(2, 2) as usize];
        let kind = ["remove target", "remove another", "insert first", "sort", "reverse", "swap text", "none"][pick(7, 3) as usize];
        let when = ["now", "later", "pointer"][pick(3, 4) as usize];
        let items: Vec<String> = serde_json::from_value(eval(&h, &format!("start({}, {mode:?}, {label:?})", round + 1)).await.clone()).unwrap();
        let refs = refs_of(&h.ok("snapshot", json!({})).await, &format!("button \"{label}\""));
        assert_eq!(refs.len(), items.len());
        let at = pick(items.len() as u64, 5) as usize;
        let target = &items[at];
        eval(&h, &format!("schedule({kind:?}, {target:?}, {when:?}, {}), 1", pick(700, 6))).await;
        if pick(4, 7) == 0 {
            // Another caller of the same tab looks in between.
            h.ok("snapshot", json!({})).await;
        }
        let output = h.call("click", json!({ "tab": 1, "ref": refs[at], "timeout": 1500 })).await;
        let clicks = eval(&h, "clicks").await.clone();
        let case = format!("round {round}: {mode}, {label}, {kind} {when}, row {at} of {items:?}: {clicks} ({})", support::text_of(&output));
        assert!(clicks == json!([]) || clicks == json!([target]), "another row was pressed: {case}");
        if output.is_error { refused += 1 } else { pressed += 1 }
        if kind == "none" && mode != "fresh" {
            assert_eq!(clicks, json!([target]), "a row that stays the same is pressed: {case}");
        }
        eval(&h, "new Promise((done) => setTimeout(done, 1))").await;
    }
    eprintln!("pressed {pressed}, refused {refused}");
    assert!(pressed > 30 && refused > 60, "pressed {pressed}, refused {refused}");
}

/// Two callers share a tab: a snapshot by one never gives the other's ref a new meaning, whatever changed in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_callers_snapshot_never_moves_a_ref() {
    let h = harness!(false);
    let url = h.server.page("/list", LIST);
    h.json("navigate", json!({ "url": url })).await;
    eval(&h, "start(5, 'index', 'Delete')").await;
    let old = refs_of(&h.ok("snapshot", json!({})).await, "button \"Delete\"");
    eval(&h, "items = items.slice(1), draw(), 1").await;
    let new = refs_of(&h.ok("snapshot", json!({})).await, "button \"Delete\"");
    assert_eq!(new.len(), old.len() - 1);
    assert!(new.iter().all(|id| !old.contains(id)), "{old:?} {new:?}");
    let error = h.err("click", json!({ "ref": old[0] })).await;
    assert!(error.contains("Unknown snapshot ref") && error.contains("The page now"), "{error}");
    assert_eq!(eval(&h, "clicks").await, json!([]));
    // Without a change both see the same refs, and both work.
    let same = refs_of(&h.ok("snapshot", json!({})).await, "button \"Delete\"");
    assert_eq!(same, new);
    h.json("click", json!({ "ref": new[0] })).await;
    assert_eq!(eval(&h, "clicks[0] === items[0]").await, json!(true));
}

/// A detail pane keeps its one Delete button while another record loads into it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_single_delete_is_refused_once_its_pane_shows_another_record() {
    let h = harness!(false);
    let url = h.server.page(
        "/pane",
        r#"<!doctype html><title>none</title><main><h1>Invoice 17</h1><section><p>Paid</p>
<button onclick="document.title = 'deleted ' + document.querySelector('h1').textContent">Delete</button><button>Print</button></section></main>"#,
    );
    let opened = h.json("navigate", json!({ "url": url })).await;
    let page = opened["page"].as_str().unwrap();
    let (delete, print) = (refs_of(page, "button \"Delete\"").remove(0), refs_of(page, "button \"Print\"").remove(0));
    eval(&h, "document.querySelector('h1').textContent = 'Invoice 18'").await;
    h.json("click", json!({ "ref": print })).await;
    let error = h.err("click", json!({ "ref": delete })).await;
    assert!(error.contains("another item now"), "{error}");
    assert_eq!(eval(&h, "document.title").await, "none");
    let fresh = refs_of(error.split_once("The page now").unwrap().1, "button \"Delete\"").remove(0);
    assert_ne!(fresh, delete);
    h.json("click", json!({ "ref": fresh })).await;
    assert_eq!(eval(&h, "document.title").await, "deleted Invoice 18");
}

/// What ticks in a row (an age, a duration) doesn't cost harmless controls their refs, and a label that the press itself
/// changes doesn't stop the press.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ticking_text_and_the_presses_own_effect_are_no_other_item() {
    let h = harness!(true);
    let url = h.server.page(
        "/ticks",
        r#"<!doctype html><title>none</title><main>
<div>build <i>3 min ago</i> <button onclick="document.title='opened'">Open</button></div><div>deploy <i>9 min ago</i> <button>Open</button></div>
<div><button onmousedown="this.nextElementSibling.textContent='working'" onclick="document.title='sent'">Send</button> <b>one</b></div><div>two <button>Send</button></div></main>"#,
    );
    let opened = h.json("navigate", json!({ "url": url })).await;
    let page = opened["page"].as_str().unwrap();
    let (open, send) = (refs_of(page, "button \"Open\""), refs_of(page, "button \"Send\""));
    eval(&h, "document.querySelector('i').textContent = '4 min ago'").await;
    h.json("click", json!({ "ref": open[0] })).await;
    assert_eq!(eval(&h, "document.title").await, "opened");
    h.json("click", json!({ "ref": send[0] })).await;
    assert_eq!(eval(&h, "document.title").await, "sent");
}

/// Refs of the full ARIA tree follow the same rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aria_refs_are_refused_when_their_row_shows_another_item() {
    let h = harness!(false);
    let url = h.server.page("/list", LIST);
    h.json("navigate", json!({ "url": url })).await;
    eval(&h, "start(5, 'index', 'Delete')").await;
    let refs = refs_of(&h.ok("snapshot", json!({ "mode": "aria" })).await, "button \"Delete\"");
    eval(&h, "items = items.slice(1), draw(), 1").await;
    let error = h.err("click", json!({ "ref": refs[0] })).await;
    assert!(error.contains("no longer matches"), "{error}");
    assert_eq!(eval(&h, "clicks").await, json!([]));
}

/// The page in an action's result takes 300 ms at most; a page too busy to read says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_page_doesnt_hold_up_an_actions_result() {
    let h = harness!(false);
    let url = h.server.page(
        "/busy",
        r#"<!doctype html><title>Busy</title><main><h1>Busy</h1><button onclick="setTimeout(() => { const until = performance.now() + 1500; while (performance.now() < until); }, 30)">Work</button></main>"#,
    );
    h.json("navigate", json!({ "url": url })).await;
    let started = std::time::Instant::now();
    let clicked = h.json("click", json!({ "selector": "button" })).await;
    assert!(started.elapsed() < std::time::Duration::from_millis(1_400), "{:?}", started.elapsed());
    assert!(clicked["page"].as_str().is_some_and(|page| page.contains("still changing")), "{clicked}");
}

/// A button without a name that gets one is another button to whoever saw it nameless.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_nameless_button_is_refused_once_it_has_a_name() {
    let h = harness!(false);
    let url = h.server.page("/nameless", r#"<!doctype html><title>none</title><main><h1>Item</h1><button style="width:90px;height:40px" onclick="document.title='pressed'"></button></main>"#);
    h.json("navigate", json!({ "url": url })).await;
    let button = refs_of(&h.ok("snapshot", json!({})).await, "- button").remove(0);
    eval(&h, "document.querySelector('button').setAttribute('aria-label', 'Delete')").await;
    let error = h.err("click", json!({ "ref": button })).await;
    assert!(error.contains("now reads \"Delete\""), "{error}");
    assert_eq!(eval(&h, "document.title").await, "none");
}

/// Scheduling while the pointer moves can be caught by approach alone. Shift only after it has armed the guard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_press_guard_blocks_a_last_instant_swap_and_releases_the_next_call() {
    let h = harness!(false);
    let url = h.server.page("/late", r#"<!doctype html><main><h1>A</h1>
<button onpointerdown="document.title='pressed'" onclick="document.title='clicked'">Delete</button>
<button id="other" style="position:fixed;left:500px;top:250px" onclick="document.title='other'">Donate</button></main>"#);
    h.ok("navigate", json!({ "url": url })).await;
    for (mode, interrupted) in [("compact", false), ("aria", false), ("compact", true), ("aria", true)] {
        eval(&h, "document.title='none', document.querySelector('h1').textContent='A', other.style.left='500px', 1").await;
        let outline = h.ok("snapshot", json!({"mode": mode})).await;
        let delete = refs_of(&outline, "button \"Delete\"").remove(0);
        h.tab.interrupt_hit_test.store(interrupted, std::sync::atomic::Ordering::SeqCst);
        *h.tab.before_press.lock().unwrap() = Some(if mode == "compact" {
            "document.querySelector('h1').textContent='B'".into()
        } else {
            "{ const r=document.querySelector('button').getBoundingClientRect(); Object.assign(other.style,{left:r.left+'px',top:r.top+'px',width:r.width+'px',height:r.height+'px'}) }".into()
        });
        let error = h.err("click", json!({"ref": delete})).await;
        assert!(!h.tab.interrupt_hit_test.load(std::sync::atomic::Ordering::SeqCst));
        assert!(error.contains("during the press"), "{error}");
        assert_eq!(eval(&h, "document.title").await, "none");
        h.ok("click", json!({"selector": "#other"})).await;
        assert_eq!(eval(&h, "document.title").await, "other");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_localized_action_and_a_dialog_confirmation_stay_with_their_item() {
    let h = harness!(false);
    let url = h.server.page("/translated", r#"<!doctype html><title>none</title><main><h1>Invoice 1</h1>
<section><p>Remaining: 10%</p><button aria-label="Eliminar" onclick="document.title='deleted'">×</button></section>
<dialog open>Delete <span>A</span>? <button onclick="document.title='confirmed'">OK</button></dialog></main>"#);
    h.ok("navigate", json!({"url": url})).await;
    let outline = h.ok("snapshot", json!({"within": "body"})).await;
    let delete = refs_of(&outline, "button \"Eliminar\"").remove(0);
    let confirm = refs_of(&outline, "button \"OK\"").remove(0);
    eval(&h, "document.querySelector('p').textContent='Remaining: 20%', document.querySelector('span').textContent='B'").await;
    for id in [delete, confirm] {
        let error = h.err("click", json!({"ref": id})).await;
        assert!(error.contains("stale"), "{error}");
    }
    assert_eq!(eval(&h, "document.title").await, "none");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_registry_does_not_recycle_a_previous_callers_ref() {
    let h = harness!(false);
    let url = h.server.page("/restart", "<!doctype html><title>none</title><button onclick=\"document.title='clicked'\">Pay</button>");
    h.ok("navigate", json!({"url": url})).await;
    let old = refs_of(&h.ok("snapshot", json!({})).await, "button \"Pay\"").remove(0);
    let tab = browse_page::state::tab(&h.ctx, 1).await.unwrap();
    *tab.refs.lock().unwrap() = Default::default();
    let current = refs_of(&h.ok("snapshot", json!({})).await, "button \"Pay\"").remove(0);
    let error = h.err("click", json!({"ref": old})).await;
    assert!(error.contains("Unknown snapshot ref"), "{error}");
    assert_eq!(eval(&h, "document.title").await, "none");
    h.ok("click", json!({"ref": current})).await;
    assert_eq!(eval(&h, "document.title").await, "clicked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_automatic_capture_rechecks_the_approved_url_in_the_document() {
    let h = harness!(false);
    let url = h.server.page("/after-redirect", "<!doctype html><h1>Account details</h1>");
    h.ok("navigate", json!({"url": url})).await;
    let tab = browse_page::state::tab(&h.ctx, 1).await.unwrap();
    let page = tab.page(&h.ctx).await.unwrap();
    let mut options = browse_page::snapshot::Options::from_args(&json!({"frames": false}));
    options.unasked = true;
    options.allowed_url = Some(h.server.other_origin("/after-redirect"));
    let error = browse_page::snapshot::snapshot(&page, &tab, &options).await.unwrap_err();
    assert!(error.to_string().contains("left the allowed page"), "{error}");
    options.allowed_url = Some(url);
    let text = browse_page::snapshot::snapshot(&page, &tab, &options).await.unwrap();
    assert!(text.contains("Account details"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn targeted_text_stops_when_the_field_loses_focus_or_changes_rows() {
    let h = harness!(true);
    let url = h.server.page("/focus", r#"<!doctype html><ul><li><span>Alice</span>
<input aria-label="Code" id="code"></li></ul><input id="other" onkeydown="document.title='wrong key'">"#);
    for (tool, text, action) in [
        ("fill", "1234", "other.focus()"),
        ("type", "aé", "other.focus()"),
        ("fill", "1234", "document.querySelector('span').textContent='Bob'"),
        ("fill", "1", "document.querySelector('span').textContent='Bob'"),
    ] {
        h.ok("navigate", json!({"url": url})).await;
        eval(&h, &format!("code.oninput = () => {{ {action} }}; return 1")).await;
        let id = refs_of(&h.ok("snapshot", json!({})).await, "textbox \"Code\"").remove(0);
        let key = if tool == "fill" { "value" } else { "text" };
        let error = h.err(tool, json!({"ref": id, (key): text, "submit": true})).await;
        assert!(error.contains("lost focus") || error.contains("stale"), "{tool}: {error}");
        assert_eq!(eval(&h, "[code.value, other.value, document.title]").await, json!([&text[..1], "", ""]));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fill_ref_checks_the_row_before_its_focus_click() {
    let h = harness!(true);
    let url = h.server.page("/changing", r#"<!doctype html><ul><li><span>Alice</span>
<input aria-label="Code" id="code" onpointerdown="document.title='pressed'"></li></ul>"#);
    h.ok("navigate", json!({"url": url})).await;
    let id = refs_of(&h.ok("snapshot", json!({})).await, "textbox \"Code\"").remove(0);
    *h.tab.before_press.lock().unwrap() = Some("document.querySelector('span').textContent='Bob'".into());
    let error = h.err("fill", json!({"ref": id, "value": "1234"})).await;
    assert!(error.contains("stale"), "{error}");
    assert_eq!(eval(&h, "[code.value, document.title]").await, json!(["", ""]));
}

/// `force` sends the press to whatever covers the element, which is its purpose.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_press_on_a_covered_element_goes_through() {
    let h = harness!(false);
    let url = h.server.page("/covered", r#"<!doctype html><title>none</title><main><h1>Item</h1><div style="position:relative;width:120px;height:40px" onclick="document.title='pressed'">
<button style="width:120px;height:40px">Next</button><div style="position:absolute;inset:0"></div></div></main>"#);
    h.ok("navigate", json!({ "url": url })).await;
    let next = refs_of(&h.ok("snapshot", json!({})).await, "button \"Next\"").remove(0);
    let error = h.err("click", json!({ "ref": next, "timeout": 500 })).await;
    assert!(error.contains("Can't reach"), "{error}");
    h.ok("click", json!({ "ref": next, "force": true })).await;
    assert_eq!(eval(&h, "document.title").await, "pressed");
}
