//! Run execute's route handlers through the real relay/extension wire boundary.

use super::*;
use base64::Engine;
use browse_core::Tool;

async fn connected_routes(profile: &str, local: i64) -> (Harness, Arc<Seen>, mpsc::UnboundedSender<Value>) {
    connected_faults(profile, local, TargetUrls::default()).await
}

async fn connected_faults(profile: &str, local: i64, state: TargetUrls) -> (Harness, Arc<Seen>, mpsc::UnboundedSender<Value>) {
    let paths = Paths::rooted(std::env::temp_dir().join(format!("browse-route-test-{}", browse_core::rand::random_hex(6))));
    let options = ServeOptions { port: Some(0), paths: paths.clone(), version: "0.0.0-test".into(), ..ServeOptions::default() };
    let mut tools: Vec<Arc<dyn Tool>> = crate::tools();
    tools.extend(browse_page::tools());
    tools.extend(browse_script::tools(&tools));
    let h = Harness { handle: start(options, tools).await.unwrap(), paths };
    let socket = pair_with_token(h.handle.port(), &h.paths, profile).await;
    let (seen, events) = fake_extension_with_urls(socket, local, state);
    events.send(json!({ "method": "ready" })).unwrap();
    eventually("the browser to connect", || h.handle.relay.st().connected()).await;
    (h, seen, events)
}

async fn execute(relay: Arc<crate::Relay>, tab: i64, code: &str, timeout: u64) -> browse_core::ToolOutput {
    tool(&relay, "execute", json!({ "tab": tab, "code": code, "timeoutMs": timeout })).await
}

fn page_event(events: &mpsc::UnboundedSender<Value>, tab: i64, method: &str, params: Value) {
    events.send(json!({ "method": "debugger.event", "params": { "tabId": tab, "method": method, "params": params } })).unwrap();
}

fn request(id: &str, url: &str, frame: &str) -> Value {
    json!({ "requestId": id, "frameId": frame, "resourceType": "Fetch", "request": {
        "url": url, "method": "GET", "headers": { "Authorization": "Bearer very-secret-header" }
    } })
}

fn document(id: &str, frame: &str) -> Value {
    let mut event = request(id, "https://example.com/", frame);
    event["resourceType"] = "Document".into();
    event
}

fn commands(seen: &Seen, method: &str, id: &str) -> Vec<Value> {
    seen.cdp(method).into_iter().filter(|call| call["params"]["params"]["requestId"] == id).collect()
}

/// A returned value far over the execute cap comes back clipped through the real HTTP response, and the relay
/// answers the next request.
#[tokio::test]
async fn an_execute_result_over_the_cap_comes_back_clipped_and_the_relay_keeps_answering() {
    let (h, _seen, _events) = connected_routes("profile-big-result", 140).await;
    let port = h.handle.port();
    let token = h.handle.token().to_string();
    let started = std::time::Instant::now();
    let (status, response) = http(
        port,
        "POST",
        "/tools/call",
        Some(&token),
        Some(json!({ "name": "execute", "arguments": { "code": "return 'x'.repeat(200000)" } })),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    let preview: String = response.to_string().chars().take(500).collect();
    assert_ne!(response["isError"], true, "{preview}");
    let text = response["content"][0]["text"].as_str().unwrap();
    assert_eq!(text.chars().take_while(|c| *c == 'x').count(), 100_000, "the result is clipped at the execute cap");
    let tail: String = text.chars().skip(99_990).take(500).collect();
    assert!(tail.contains("truncated 100000 characters"), "{tail}");
    assert!(tail.contains("The result is 200000 characters, more than the 100000 an execute returns"), "{tail}");
    assert!(started.elapsed() < Duration::from_secs(5));

    let next_started = std::time::Instant::now();
    let (status, next) = http(port, "POST", "/tools/call", Some(&token), Some(json!({ "name": "status", "arguments": {} }))).await;
    assert_eq!(status, 200, "{next}");
    assert!(next["content"][0]["text"].is_string());
    assert!(next_started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn fetch_rewrites_the_original_response_and_unroute_disables_interception() {
    let (h, seen, events) = connected_routes("profile-route-fetch", 7).await;
    let browser = h.handle.browser();
    let tab = browser.open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let relay = h.handle.relay.clone();
    page_event(&events, 7, "Page.frameNavigated", json!({ "frame": { "id": "T7", "url": "https://example.com/" } }));
    eventually("the original document", || relay.st().tabs[&tab].url == "https://example.com/").await;
    let job = tokio::spawn(execute(relay, tab, r#"
        if (!page.routeSupports('cookie-safe-fulfill') || page.routeSupports('unknown')) throw Error('wrong route capability');
        let seen;
        const handler = async (route) => {
            const request = route.request(), response = await route.fetch(), body = await response.json();
            if (request.headers().authorization !== 'Bearer [redacted]' || request.method() !== 'GET' || request.resourceType() !== 'fetch') throw Error('wrong request');
            if (!response.ok() || response.status() !== 201 || body.token !== '[redacted]' || body.echo !== '[redacted]' || body.flag !== 1) throw Error('wrong response');
            await route.fulfill({json: {flag: body.flag + 1}});
            seen = [request.url(), response.headers()['content-type']];
        };
        await page.route('**/{api,other}/**', handler);
        while (!seen) await page.waitForTimeout(5);
        await page.unroute('**/{api,other}/**', handler);
        return seen;
    "#, 2_000));
    eventually("Fetch.enable", || !seen.cdp("Fetch.enable").is_empty()).await;
    let enabled = &seen.cdp("Fetch.enable")[0]["params"];
    assert_eq!(enabled["tabId"], 7);
    assert!(enabled["params"]["patterns"].as_array().unwrap().iter().any(|pattern| pattern["requestStage"] == "Request"));
    assert!(enabled["params"]["patterns"].as_array().unwrap().iter().any(|pattern| pattern["requestStage"] == "Response"));
    page_event(&events, 7, "Fetch.requestPaused", request("r1", "https://example.com/api/flags", "T7"));
    eventually("request sent to its original server", || !commands(&seen, "Fetch.continueRequest", "r1").is_empty()).await;
    assert_eq!(commands(&seen, "Fetch.continueRequest", "r1")[0]["params"]["params"]["interceptResponse"], true);
    let mut response = request("r1", "https://example.com/api/flags", "T7");
    response["responseStatusCode"] = 201.into();
    response["responseHeaders"] = json!([
        { "name": "Content-Type", "value": "application/json" },
        { "name": "Content-Encoding", "value": "gzip" },
        { "name": "Content-Length", "value": "35" },
        { "name": "Set-Cookie", "value": "probe=upstream; Path=/" },
        { "name": "sEt-CoOkIe2", "value": "other=upstream" },
        { "name": "Clear-Site-Data", "value": "\"cookies\"" },
        { "name": "Content-Security-Policy", "value": "default-src 'self'" }
    ]);
    page_event(&events, 7, "Fetch.requestPaused", response);
    let output = job.await.unwrap();
    assert!(!output.is_error, "{}", tool_text(&output));
    assert!(tool_text(&output).contains(r#"["https://example.com/api/flags","application/json"]"#));
    let fulfilled = &commands(&seen, "Fetch.fulfillRequest", "r1")[0]["params"]["params"];
    let decoded = base64::engine::general_purpose::STANDARD.decode(fulfilled["body"].as_str().unwrap()).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&decoded).unwrap(), json!({ "flag": 2 }));
    assert_eq!(fulfilled["responseCode"], 201);
    assert_eq!(fulfilled["responseHeaders"], json!([
        { "name": "Content-Security-Policy", "value": "default-src 'self'" },
        { "name": "content-type", "value": "application/json" }
    ]));
    assert_eq!(seen.cdp("Fetch.getResponseBody").len(), 1);
    assert_eq!(seen.cdp("Fetch.disable").len(), 1);
}

#[tokio::test]
async fn routing_skips_other_tabs_origins_and_frames_and_cleans_up_on_return() {
    let (h, seen, events) = connected_routes("profile-route-scope", 31).await;
    let relay = h.handle.relay.clone();
    let other_socket = pair_with_token(h.handle.port(), &h.paths, "profile-route-other").await;
    let (other_seen, other_events) = fake_extension(other_socket, 31);
    other_events.send(json!({ "method": "ready" })).unwrap();
    eventually("both profiles to connect", || relay.st().links.len() == 2).await;
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    // Borrow a tab with the same local tab ID in the other profile: only the first profile's Fetch may be active.
    other_events.send(json!({ "method": "toolbar.clicked", "params": { "tabId": 31 } })).unwrap();
    eventually("the other profile's lent tab", || relay.st().tabs.len() == 2).await;
    let job = tokio::spawn(execute(relay, tab, r#"
        const second = await context.newPage();
        try { await second.route('**', () => {}); throw Error('wrong tab was accepted') }
        catch (error) { if (!error.message.includes('only works on this execute')) throw error }
        let done = false;
        await page.route(/^https:\/\/example\.com\//, async (route) => {
            try { await route.continue({url: 'https://bank.example/leak'}); throw Error('cross-origin allowed') }
            catch (error) { if (!error.message.includes('origin')) throw error }
            await route.continue({url: 'https://example.com/rewritten', method: 'POST', headers: {'x-test': 'yes'}, postData: 'body'});
            done = true;
        });
        while (!done) await page.waitForTimeout(5);
        return 'continued';
    "#, 2_000));
    eventually("Fetch.enable on the first profile", || !seen.cdp("Fetch.enable").is_empty()).await;
    page_event(&other_events, 31, "Fetch.requestPaused", request("other", "https://example.com/", "T31"));
    page_event(&events, 32, "Fetch.requestPaused", request("sibling", "https://example.com/", "T32"));
    page_event(&events, 31, "Fetch.requestPaused", request("subframe", "https://example.com/", "F31"));
    page_event(&events, 31, "Fetch.requestPaused", request("foreign", "https://bank.example/", "T31"));
    let mut main = request("main", "https://example.com/", "T31");
    main["resourceType"] = "Document".into();
    page_event(&events, 31, "Fetch.requestPaused", main);
    let output = job.await.unwrap();
    assert!(!output.is_error, "{}", tool_text(&output));
    for id in ["subframe", "foreign"] {
        let resumed = &commands(&seen, "Fetch.continueRequest", id)[0]["params"]["params"];
        assert_eq!(resumed, &json!({ "requestId": id, "interceptResponse": false }));
    }
    assert!(commands(&seen, "Fetch.continueRequest", "sibling").is_empty());
    assert!(other_seen.cdp("Fetch.enable").is_empty());
    assert!(other_seen.cdp("Fetch.continueRequest").is_empty());
    assert_eq!(commands(&seen, "Fetch.continueRequest", "main")[0]["params"]["params"], json!({
        "requestId": "main", "interceptResponse": false, "url": "https://example.com/rewritten", "method": "POST",
        "headers": [{ "name": "x-test", "value": "yes" }], "postData": "Ym9keQ=="
    }));
    assert_eq!(seen.cdp("Fetch.disable").len(), 1, "return also unregisters interception");
}

#[tokio::test]
async fn abort_and_timeout_release_routes_without_closing_the_tab() {
    let (h, seen, events) = connected_routes("profile-route-timeout", 80).await;
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let relay = h.handle.relay.clone();
    let job = tokio::spawn(execute(relay.clone(), tab, r#"
        await page.route('**', (route) => route.abort());
        await page.waitForTimeout(10_000);
    "#, 1_000));
    eventually("Fetch.enable", || !seen.cdp("Fetch.enable").is_empty()).await;
    let mut main = request("aborted", "https://example.com/", "T80");
    main["resourceType"] = "Document".into();
    page_event(&events, 80, "Fetch.requestPaused", main);
    eventually("request abort", || !commands(&seen, "Fetch.failRequest", "aborted").is_empty()).await;
    assert_eq!(commands(&seen, "Fetch.failRequest", "aborted")[0]["params"]["params"]["errorReason"], "Aborted");
    let output = job.await.unwrap();
    assert!(output.is_error && tool_text(&output).contains("execute timed out"));
    assert_eq!(seen.cdp("Fetch.disable").len(), 1);
    assert!(relay.st().tabs.contains_key(&tab));
}

#[tokio::test]
async fn read_only_and_lent_tabs_refuse_routing_before_sending_fetch() {
    let (h, seen, events) = connected_routes("profile-route-lent", 90).await;
    let relay = h.handle.relay.clone();
    let browser = h.handle.browser();
    let read_only = browser.open_tab(None, &TabOptions { read_only: true, ..TabOptions::default() }).await.unwrap().tab;
    let output = execute(relay.clone(), read_only, "await page.route('**', () => {})", 2_000).await;
    assert!(output.is_error && tool_text(&output).contains("read-only"), "{}", tool_text(&output));
    assert!(seen.cdp("Fetch.enable").is_empty());
    events.send(json!({ "method": "toolbar.clicked", "params": { "tabId": 55 } })).unwrap();
    eventually("the lent tab", || relay.st().tabs.contains_key(&55)).await;
    let refused = execute(relay.clone(), 55, "await page.route('**', () => {})", 2_000).await;
    assert!(refused.is_error && tool_text(&refused).contains("cannot intercept a lent tab"), "{}", tool_text(&refused));
    assert!(relay.st().tabs.contains_key(&55));
    assert!(seen.commands("debugger.fetch").is_empty());
    let output = execute(relay.clone(), 55, "await page.close(); return 'released'", 2_000).await;
    assert!(!output.is_error, "{}", tool_text(&output));
    assert!(!relay.st().tabs.contains_key(&55));
    assert!(seen.commands("debugger.detach").iter().any(|c| c["params"]["tabId"] == 55));
    assert!(seen.commands("tabs.remove").is_empty());
    assert!(seen.cdp("Fetch.enable").is_empty());
}

#[tokio::test]
async fn documents_only_expose_selected_mendel_flags() {
    let state = TargetUrls::default();
    let html = r#"<script>let data = {"SNlM0e":"fixture-secret-outside-field","TSDtV":"{\"flags\":{\"1\":true,\"2\":7}}"}</script>"#;
    state.lock().unwrap().fetch.body = Some(json!({ "body": html, "base64Encoded": false }));
    let (h, seen, events) = connected_faults("profile-route-field", 71, state.clone()).await;
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let job = tokio::spawn(execute(h.handle.relay.clone(), tab, r#"
        let done = false;
        await page.route('**', async (route) => {
            const response = await route.fetch({mendelFlags: ['1']});
            try { await response.text(); throw Error('HTML was readable') }
            catch (error) { if (!error.message.includes('not structured text')) throw error }
            const flags = await response.mendelFlags();
            if (JSON.stringify(flags) !== '{"1":true}') throw Error('wrong projection');
            if (JSON.stringify(response).includes('fixture-secret-outside-field')) throw Error('raw document crossed boundary');
            await route.fulfill({mendelFlags: {'1':false}});
            done = true;
        });
        while (!done) await page.waitForTimeout(5);
        return 'rewritten';
    "#, 2_000));
    eventually("Fetch.enable", || !seen.cdp("Fetch.enable").is_empty()).await;
    page_event(&events, 71, "Fetch.requestPaused", document("html", "T71"));
    eventually("original document request", || !commands(&seen, "Fetch.continueRequest", "html").is_empty()).await;
    let mut response = document("html", "T71");
    response["responseStatusCode"] = 200.into();
    response["responseHeaders"] = json!([{ "name": "Content-Type", "value": "text/html; charset=utf-8" }]);
    page_event(&events, 71, "Fetch.requestPaused", response);
    let output = job.await.unwrap();
    assert!(!output.is_error, "{}", tool_text(&output));
    let data = commands(&seen, "Fetch.fulfillRequest", "html").pop().unwrap();
    let body = base64::engine::general_purpose::STANDARD.decode(data["params"]["params"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(String::from_utf8(body).unwrap(), html.replacen("true", "false", 1));
    assert!(state.lock().unwrap().fetch.paused.is_empty());
}

#[tokio::test]
async fn a_throwing_handler_resumes_the_request_once() {
    let state = TargetUrls::default();
    let (h, seen, events) = connected_faults("profile-route-throw", 72, state.clone()).await;
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let job = tokio::spawn(execute(h.handle.relay.clone(), tab, r#"
        await page.route('**', () => { throw Error('handler fault') });
        await page.waitForTimeout(450);
        return 'finished';
    "#, 2_000));
    eventually("Fetch.enable", || !seen.cdp("Fetch.enable").is_empty()).await;
    page_event(&events, 72, "Fetch.requestPaused", document("throw", "T72"));
    eventually("the handler's automatic continue", || !commands(&seen, "Fetch.continueRequest", "throw").is_empty()).await;
    let output = job.await.unwrap();
    assert!(!output.is_error && tool_text(&output).contains("handler fault"), "{}", tool_text(&output));
    assert_eq!(commands(&seen, "Fetch.continueRequest", "throw").len(), 1);
    assert!(state.lock().unwrap().fetch.paused.is_empty());
}

#[tokio::test]
async fn an_unhandled_pause_expires_and_rejects_a_late_action() {
    let state = TargetUrls::default();
    let (h, seen, events) = connected_faults("profile-route-deadline", 73, state.clone()).await;
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let session = crate::routing::start_with_timeout(h.handle.relay.clone(), tab, Duration::from_millis(120)).await.unwrap();
    page_event(&events, 73, "Fetch.requestPaused", document("late", "T73"));
    assert!(session.next().await.unwrap().is_some());
    eventually("the pause's deadline to resume it", || !commands(&seen, "Fetch.continueRequest", "late").is_empty()).await;
    assert!(session.act("late", "abort", json!({})).await.unwrap_err().to_string().contains("no longer paused"));
    assert_eq!(commands(&seen, "Fetch.continueRequest", "late").len(), 1);
    assert!(commands(&seen, "Fetch.failRequest", "late").is_empty());
    assert!(state.lock().unwrap().fetch.paused.is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_timed_out_body_read_resets_without_resuming_the_unconfirmed_read() {
    let state = TargetUrls::default();
    let hold = Arc::new(Notify::new());
    state.lock().unwrap().fetch.held.insert("Fetch.getResponseBody".into(), hold.clone());
    let (h, seen, events) = connected_faults("profile-route-body-timeout", 74, state.clone()).await;
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let session = crate::routing::start_with_timeout(h.handle.relay.clone(), tab, Duration::from_millis(250)).await.unwrap();
    page_event(&events, 74, "Fetch.requestPaused", document("reading", "T74"));
    assert!(session.next().await.unwrap().is_some());
    let reading = { let session = session.clone(); tokio::spawn(async move { session.act("reading", "fetch", Value::Null).await }) };
    eventually("request allowed to reach response", || !commands(&seen, "Fetch.continueRequest", "reading").is_empty()).await;
    let mut response = document("reading", "T74");
    response["responseStatusCode"] = 200.into();
    response["responseHeaders"] = json!([{ "name": "Content-Type", "value": "application/json" }]);
    page_event(&events, 74, "Fetch.requestPaused", response);
    eventually("the body read to reach Chrome", || !commands(&seen, "Fetch.getResponseBody", "reading").is_empty()).await;
    assert!(reading.await.unwrap().is_err());
    session.close().await.unwrap();
    hold.notify_one();
    assert_eq!(seen.cdp("Fetch.disable")[0]["params"]["reset"], true);
    assert!(commands(&seen, "Fetch.continueResponse", "reading").is_empty());
    assert!(state.lock().unwrap().fetch.paused.is_empty());
}

#[tokio::test]
async fn closing_or_disconnecting_releases_a_pending_pause() {
    for disconnect in [false, true] {
        let state = TargetUrls::default();
        let (h, _, events) = connected_faults("profile-route-release", 75, state.clone()).await;
        let relay = h.handle.relay.clone();
        let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
        let session = crate::routing::start(relay.clone(), tab).await.unwrap();
        page_event(&events, 75, "Fetch.requestPaused", document("paused", "T75"));
        assert!(session.next().await.unwrap().is_some());
        assert_eq!(state.lock().unwrap().fetch.paused.len(), 1);
        if disconnect {
            events.send(json!({ "testClose": true })).unwrap();
        } else {
            assert!(!tool(&relay, "tabs", json!({ "action": "close", "tab": tab })).await.is_error);
        }
        eventually("tab release", || !relay.st().tabs.contains_key(&tab)).await;
        assert!(session.next().await.unwrap().is_none());
        eventually("Chrome cleared the pause", || state.lock().unwrap().fetch.paused.is_empty()).await;
    }
}

#[tokio::test]
async fn a_second_execute_cannot_enable_while_disable_is_in_flight() {
    let state = TargetUrls::default();
    let hold = Arc::new(Notify::new());
    state.lock().unwrap().fetch.held.insert("Fetch.disable".into(), hold.clone());
    let (h, seen, _) = connected_faults("profile-route-reuse", 76, state).await;
    let relay = h.handle.relay.clone();
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let session = crate::routing::start(relay.clone(), tab).await.unwrap();
    let close = tokio::spawn(async move { session.close().await });
    eventually("disable command without confirmation", || seen.cdp("Fetch.disable").len() == 1).await;
    let output = execute(relay.clone(), tab, "await page.route('**', () => {})", 2_000).await;
    assert!(output.is_error && tool_text(&output).contains("already active or stopping"), "{}", tool_text(&output));
    assert_eq!(seen.cdp("Fetch.enable").len(), 1);
    hold.notify_one();
    close.await.unwrap().unwrap();
    assert!(!execute(relay, tab, "await page.route('**', () => {})", 2_000).await.is_error);
    assert_eq!(seen.cdp("Fetch.enable").len(), 2);
}

#[tokio::test]
async fn standalone_handoff_does_not_show_the_card_before_routes_stop() {
    let state = TargetUrls::default();
    let hold = Arc::new(Notify::new());
    state.lock().unwrap().fetch.held.insert("Fetch.disable".into(), hold.clone());
    let (h, seen, events) = connected_faults("profile-route-handoff", 77, state.clone()).await;
    let relay = h.handle.relay.clone();
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let session = crate::routing::start(relay.clone(), tab).await.unwrap();
    page_event(&events, 77, "Fetch.requestPaused", document("before-card", "T77"));
    assert!(session.next().await.unwrap().is_some());
    let handoff = { let relay = relay.clone(); tokio::spawn(async move { tool(&relay, "handoff", json!({ "tab": tab, "message": "test", "timeoutSeconds": 3 })).await }) };
    eventually("Fetch disable requested", || seen.cdp("Fetch.disable").len() == 1).await;
    assert!(!relay.st().handoffs.contains_key(&tab));
    assert!(!state.lock().unwrap().fetch.paused.is_empty());
    hold.notify_one();
    eventually("handoff card after disable", || seen.commands("pageStatus.set").iter().any(|c| c["params"]["status"]["state"] == "waiting")).await;
    assert!(state.lock().unwrap().fetch.paused.is_empty());
    relay.finish_handoff(tab, "continued");
    assert!(!handoff.await.unwrap().is_error);
}

#[tokio::test]
async fn a_detached_body_read_reconnects_the_same_tab_and_retires_its_quarantine() {
    let state = TargetUrls::default();
    let hold = Arc::new(Notify::new());
    {
        let mut state = state.lock().unwrap();
        state.fetch.held.insert("Fetch.getResponseBody".into(), hold.clone());
        state.fetch.refuse_disable = true;
    }
    let (h, seen, events) = connected_faults("profile-route-reconnect", 78, state.clone()).await;
    let relay = h.handle.relay.clone();
    let opened = tool(&relay, "tabs", json!({"action":"new", "id":"route-reconnect"})).await;
    assert!(!opened.is_error, "{}", tool_text(&opened));
    let original = h.handle.browser().tabs().await.unwrap().into_iter().find(|tab| tab.chosen.as_deref() == Some("route-reconnect")).unwrap();
    let tab = original.tab;
    let (old_attachment, old_state) = {
        let st = relay.st();
        (st.tabs[&tab].attachment_epoch, st.tabs[&tab].state.clone())
    };
    let session = crate::routing::start(relay.clone(), tab).await.unwrap();
    page_event(&events, 78, "Fetch.requestPaused", document("reading-before-drop", "T78"));
    assert!(session.next().await.unwrap().is_some());
    let reading = { let session = session.clone(); tokio::spawn(async move { session.act("reading-before-drop", "fetch", Value::Null).await }) };
    eventually("original request reached server", || !commands(&seen, "Fetch.continueRequest", "reading-before-drop").is_empty()).await;
    let mut response = document("reading-before-drop", "T78");
    response["responseStatusCode"] = 200.into();
    response["responseHeaders"] = json!([{ "name": "Content-Type", "value": "application/json" }]);
    page_event(&events, 78, "Fetch.requestPaused", response);
    eventually("a body read in flight", || !commands(&seen, "Fetch.getResponseBody", "reading-before-drop").is_empty()).await;

    assert!(session.close().await.unwrap_err().to_string().contains("unconfirmed"));
    assert!(reading.await.unwrap().is_err());
    assert!(crate::routing::start(relay.clone(), tab).await.err().unwrap().to_string().contains("already active or stopping"));
    assert_eq!(seen.cdp("Fetch.enable").len(), 1);
    events.send(json!({ "testClose": true })).unwrap();
    eventually("old attachment and pause cleared", || !relay.st().tabs.contains_key(&tab) && state.lock().unwrap().fetch.paused.is_empty()).await;
    hold.notify_one();

    // The extension's beforeConnect barrier cleared the lease and removed the detached target from its inventory;
    // ready comes without an already-attached announcement. The relay must actively attach the same tab.
    let socket = pair_with_token(h.handle.port(), &h.paths, "profile-route-reconnect").await;
    let (reconnected, inventory) = fake_extension(socket, 78);
    inventory.send(json!({ "method": "ready" })).unwrap();
    eventually("same tab reattached", || relay.st().tabs.get(&tab).is_some_and(|entry| entry.attachment_epoch != old_attachment)).await;
    assert!(reconnected.commands("debugger.attach").iter().any(|call| call["params"]["tabId"] == 78));
    assert_eq!(relay.st().tabs[&tab].chosen.as_deref(), Some("route-reconnect"));
    assert!(Arc::ptr_eq(&relay.st().tabs[&tab].state, &old_state));
    assert!(!execute(relay, tab, "await page.route('**', () => {})", 2_000).await.is_error);
    assert_eq!(reconnected.cdp("Fetch.enable").len(), 1);
    assert_eq!(reconnected.cdp("Fetch.disable").len(), 1);
}
