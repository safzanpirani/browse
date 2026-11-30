//! Run execute's route handlers through the real relay/extension wire boundary.

use super::*;
use base64::Engine;
use browse_core::Tool;

async fn connected_routes(profile: &str, local: i64) -> (Harness, Arc<Seen>, mpsc::UnboundedSender<Value>) {
    let paths = Paths::rooted(std::env::temp_dir().join(format!("browse-route-test-{}", crate::util::random_hex(6))));
    let options = ServeOptions { port: Some(0), paths: paths.clone(), version: "0.0.0-test".into(), ..ServeOptions::default() };
    let mut tools: Vec<Arc<dyn Tool>> = crate::tools();
    tools.extend(browse_page::tools());
    tools.extend(browse_script::tools(&tools));
    let h = Harness { handle: start(options, tools).await.unwrap(), paths };
    let socket = pair_with_token(h.handle.port(), &h.paths, profile).await;
    let (seen, events) = fake_extension(socket, local);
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

fn commands(seen: &Seen, method: &str, id: &str) -> Vec<Value> {
    seen.cdp(method).into_iter().filter(|call| call["params"]["params"]["requestId"] == id).collect()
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
async fn read_only_refuses_routing_and_lent_tab_release_detaches_without_closing() {
    let (h, seen, events) = connected_routes("profile-route-lent", 90).await;
    let relay = h.handle.relay.clone();
    let browser = h.handle.browser();
    let read_only = browser.open_tab(None, &TabOptions { read_only: true, ..TabOptions::default() }).await.unwrap().tab;
    let output = execute(relay.clone(), read_only, "await page.route('**', () => {})", 2_000).await;
    assert!(output.is_error && tool_text(&output).contains("read-only"), "{}", tool_text(&output));
    assert!(seen.cdp("Fetch.enable").is_empty());
    events.send(json!({ "method": "toolbar.clicked", "params": { "tabId": 55 } })).unwrap();
    eventually("the lent tab", || relay.st().tabs.contains_key(&55)).await;
    let output = execute(relay.clone(), 55, "await page.route('**', () => {}); await page.close(); return 'released'", 2_000).await;
    assert!(!output.is_error, "{}", tool_text(&output));
    assert!(!relay.st().tabs.contains_key(&55));
    assert!(seen.commands("debugger.detach").iter().any(|c| c["params"]["tabId"] == 55));
    assert!(seen.commands("tabs.remove").is_empty());
    assert_eq!(seen.cdp("Fetch.enable").len(), 1);
}
