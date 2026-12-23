//! The omp fork's relay tests: cookie scoping, the identity proof, attach timeouts, hung-up clients and chosen ids.

use super::*;

/// S5: context.cookies() (Browser::cookies) reads only hosts of the tab's related pages in its own browser: a group of
/// the same name in another profile adds nothing, a host-only cookie of the parent domain isn't the subdomain's, and a
/// url outside those hosts is refused before Chrome is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tab_cookies_stay_in_the_tabs_browser_and_hosts() {
    let h = harness().await;
    let port = h.handle.port();
    let relay = h.handle.relay.clone();
    let first_socket = pair_with_token(port, &h.paths, "profile-one").await;
    let (first_seen, first_events) = fake_extension(first_socket, 500);
    first_events.send(json!({ "method": "ready" })).unwrap();
    assert!(relay.wait_until(Duration::from_secs(5), |st| st.links.iter().any(|l| l.connected())).await);
    let second_socket = pair_with_token(port, &h.paths, "profile-two").await;
    let (second_seen, second_events) = fake_extension(second_socket, 600);
    second_events.send(json!({ "method": "ready" })).unwrap();
    assert!(relay.wait_until(Duration::from_secs(10), |st| st.links.iter().filter(|l| l.connected()).count() == 2).await);

    let browser = h.handle.browser();
    let shop = |name: &str| TabOptions { group: Some("shop".into()), browser: Some(name.into()), ..TabOptions::default() };
    let mine = browser.open_tab(None, &shop("test-chrome")).await.unwrap().tab;
    let apex = browser.open_tab(None, &shop("test-chrome")).await.unwrap().tab;
    let other = browser.open_tab(None, &shop("test-chrome")).await.unwrap().tab;
    let theirs = browser.open_tab(None, &shop("test-chrome-2")).await.unwrap().tab;
    let navigated = |tab: i64, url: &str| json!({ "method": "debugger.event", "params": { "tabId": tab, "method": "Page.frameNavigated", "params": { "frame": { "id": format!("T{tab}"), "url": url } } } });
    first_events.send(navigated(mine, "https://app.example.com/")).unwrap();
    first_events.send(navigated(apex, "https://example.com/")).unwrap();
    first_events.send(navigated(other, "https://shop.example.net/")).unwrap();
    second_events.send(navigated(theirs, "https://bank.com/")).unwrap();
    eventually("all page URLs", || {
        let st = relay.st();
        st.tabs.get(&mine).is_some_and(|t| t.url == "https://app.example.com/")
            && st.tabs.get(&apex).is_some_and(|t| t.url == "https://example.com/")
            && st.tabs.get(&other).is_some_and(|t| t.url == "https://shop.example.net/")
            && st.tabs.get(&theirs).is_some_and(|t| t.url == "https://bank.com/")
    })
    .await;

    // With no URLs, the same-profile pages count; the other profile's group contributes no host.
    let cookies = browser.cookies(mine, &[]).await.unwrap();
    assert_eq!(cookies, json!([{ "domain": "example.com" }, { "domain": ".example.com" }, { "domain": "shop.example.net" }]));
    let calls = first_seen.cdp("Network.getCookies");
    let mut asked: Vec<&str> = calls.last().unwrap()["params"]["params"]["urls"]
        .as_array().unwrap().iter().map(|url| url.as_str().unwrap()).collect();
    asked.sort_unstable();
    assert_eq!(asked, ["https://app.example.com/", "https://example.com/", "https://shop.example.net/"]);

    // The fake returns the same cookies regardless of the request. Asking only for app.example.com must drop the
    // host-only apex cookie, even though another page in the same profile is on example.com.
    let cookies = browser.cookies(mine, &["https://app.example.com/requested".into()]).await.unwrap();
    assert_eq!(cookies, json!([{ "domain": ".example.com" }]));
    assert_eq!(first_seen.cdp("Network.getCookies").last().unwrap()["params"]["params"]["urls"], json!(["https://app.example.com/requested"]));

    let urls = ["https://app.example.com/requested".into(), "https://shop.example.net/requested".into()];
    let cookies = browser.cookies(mine, &urls).await.unwrap();
    assert_eq!(cookies, json!([{ "domain": ".example.com" }, { "domain": "shop.example.net" }]));
    assert_eq!(first_seen.cdp("Network.getCookies").last().unwrap()["params"]["params"]["urls"], json!(urls));
    let asked = first_seen.cdp("Network.getCookies").len();
    let refused = browser.cookies(mine, &["https://app.example.com/".into(), "https://bank.com/".into()]).await.unwrap_err();
    assert!(refused.to_string().contains("bank.com"), "{refused}");
    assert_eq!(first_seen.cdp("Network.getCookies").len(), asked, "a refused read never reaches the browser");
    assert!(second_seen.cdp("Network.getCookies").is_empty());
}

/// Round 3: `/version?challenge=` answers with a proof of the relay token bound to the port it really listens on (a
/// relay started on port 0 binds a real one) and its instance id; no challenge, or a malformed one, gets no proof.
#[tokio::test]
async fn version_proves_the_token_for_its_port_and_instance() {
    let h = harness().await;
    let port = h.handle.port();
    assert_ne!(port, 0);
    let token = h.handle.token().to_string();
    let nonce = "0123456789abcdef-_ABCDEF";
    let (status, version) = http(port, "GET", &format!("/version?challenge={nonce}"), None, None).await;
    assert_eq!(status, 200);
    let instance = version["instanceId"].as_str().unwrap();
    assert_eq!(version["proof"], json!(pairing::relay_identity_proof(&token, port, instance, nonce)));
    assert_ne!(version["proof"], json!(pairing::relay_identity_proof(&token, port.wrapping_add(1), instance, nonce)));
    assert_ne!(version["proof"], json!(pairing::relay_identity_proof("another-token", port, instance, nonce)));
    for path in ["/version".to_owned(), "/version?challenge=short".to_owned(), format!("/version?challenge={nonce}%21")] {
        let (status, version) = http(port, "GET", &path, None, None).await;
        assert_eq!(status, 200);
        assert!(version.get("proof").is_none(), "{path}: {version}");
    }
}

/// An attach command that never answers gives up at the timeout setup_tab gives it, with a reported error, and the link
/// still answers the next command once the late reply arrives.
#[tokio::test]
async fn an_attach_that_never_answers_times_out_and_the_link_stays_usable() {
    let urls = TargetUrls::default();
    let release = Arc::new(Notify::new());
    urls.lock().unwrap().attach_held.insert(210, release.clone());
    let (h, seen, _events) = connected_with_urls("profile-attach-timeout", 220, urls).await;
    let relay = h.handle.relay.clone();
    let link = relay.st().links[0].clone();
    let tab = { relay.st().relay_tab_id(&link.key, 210) };
    let started = std::time::Instant::now();
    let error = tokio::time::timeout(Duration::from_secs(2), relay.ext_tab_timeout(tab, "debugger.attach", json!({}), Duration::from_millis(150)))
        .await
        .expect("the attach command respects its timeout")
        .unwrap_err()
        .to_string();
    assert!(error.contains("debugger.attach") && error.contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_millis(1000));
    release.notify_one();
    let opened = tokio::time::timeout(Duration::from_secs(2), h.handle.browser().open_tab(None, &TabOptions::default()))
        .await
        .expect("the relay answers the next command")
        .unwrap();
    assert_eq!(opened.tab, 220);
    assert_eq!(seen.commands("tabs.create").len(), 1);
}

/// A client that exits mid-call closes its HTTP connection, so hyper drops the request's future while the call still
/// runs. The call must still be stopped and forgotten once its process is gone, or the relay counts as busy forever
/// (no idle, no update restart) and logs `client.gone` for that process on every sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_whose_client_hung_up_and_exited_is_forgotten() {
    let (h, _seen, _events) = connected("profile-hung-up", 190).await;
    let relay = h.handle.relay.clone();
    let port = h.handle.port();
    let tab = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let dead = exited_pid();

    // Over HTTP: the client sends the call, then its process goes and the connection closes.
    let body = json!({ "name": "handoff", "arguments": { "message": "wait", "tab": tab, "timeoutSeconds": 600 } }).to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let head = format!(
        "POST /tools/call HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nOpenCode-Browser-Client-Pid: {dead}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        h.handle.token(),
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    eventually("the handoff", || relay.st().handoffs.contains_key(&tab)).await;
    drop(stream);
    tokio::time::sleep(Duration::from_millis(200)).await;

    // And a call whose future was dropped some other way.
    let other = h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap().tab;
    let dropped = {
        let relay = relay.clone();
        let call = browse_core::ToolCallRequest { name: "handoff".into(), arguments: json!({ "message": "wait", "tab": other, "timeoutSeconds": 600 }) };
        tokio::spawn(async move { crate::serve::call_tool(&relay, call, Some(dead)).await })
    };
    eventually("the second handoff", || relay.st().handoffs.contains_key(&other)).await;
    dropped.abort();
    let _ = dropped.await;

    crate::serve::sweep_clients(&relay).await;
    eventually("the calls to be forgotten", || relay.st().calls.running.is_empty()).await;
    eventually("the handoffs to come down", || relay.st().handoffs.is_empty()).await;
    {
        let st = relay.st();
        assert!(st.calls.stopped.is_empty() && st.calls.chosen.is_empty(), "nothing is left behind");
    }
    eventually("the watchdog's list to empty too", || relay.inflight.lock().unwrap().is_empty()).await;
    eventually("the tabs to go idle", || !relay.st().tab_busy(tab) && !relay.st().tab_busy(other)).await;
    relay.st().last_activity = std::time::Instant::now() - Duration::from_secs(60);
    assert!(relay.idle(Duration::ZERO), "a dead client's call doesn't hold the relay busy");
    // Nothing of that client is left for the next sweep to find.
    crate::serve::sweep_clients(&relay).await;
    assert!(relay.st().calls.running.is_empty());
}

/// S7: reusing a chosen id resolves `browser` id first, as opening a tab does. When one browser's display name is
/// another browser's id, that string means the browser with the id, so the first browser's tab is refused, not reused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chosen_id_resolves_its_browser_by_id_before_name() {
    let h = harness().await;
    let port = h.handle.port();
    let relay = h.handle.relay.clone();
    // Both fake extensions say "Test Chrome"; the second browser's id is that same string.
    relay.st().known.insert("profile-one".into(), crate::relay::KnownBrowser { id: "one".into(), name: "Test Chrome".into() });
    relay.st().known.insert("profile-two".into(), crate::relay::KnownBrowser { id: "test chrome".into(), name: "Test Chrome".into() });
    let first_socket = pair_with_token(port, &h.paths, "profile-one").await;
    let (first_seen, first_events) = fake_extension(first_socket, 500);
    first_events.send(json!({ "method": "ready" })).unwrap();
    assert!(relay.wait_until(Duration::from_secs(5), |st| st.links.iter().any(|l| l.connected())).await);
    let second_socket = pair_with_token(port, &h.paths, "profile-two").await;
    let (second_seen, second_events) = fake_extension(second_socket, 600);
    second_events.send(json!({ "method": "ready" })).unwrap();
    relay.wait_until(Duration::from_secs(10), |st| st.links.iter().filter(|l| l.connected()).count() == 2).await;
    let browsers: Vec<String> = relay.st().links.iter().map(|l| l.id.clone()).collect();
    assert!(browsers.contains(&"one".to_string()) && browsers.contains(&"test chrome".to_string()), "{browsers:?}");

    let named = text(&serde_json::to_value(tool(&relay, "tabs", json!({ "action": "new", "id": "work-mail", "browser": "one" })).await).unwrap())["tab"].as_i64().unwrap();
    assert_eq!(first_seen.commands("tabs.create").len(), 1);
    let refused = tool(&relay, "tabs", json!({ "action": "new", "id": "work-mail", "browser": "Test Chrome" })).await;
    assert!(refused.is_error && tool_text(&refused).contains("is in browser one"), "{}", tool_text(&refused));
    let same = text(&serde_json::to_value(tool(&relay, "tabs", json!({ "action": "new", "id": "work-mail", "browser": "ONE" })).await).unwrap());
    assert_eq!((same["tab"].as_i64(), same["existed"].as_bool()), (Some(named), Some(true)), "its own id finds the tab");
    assert_eq!(second_seen.commands("tabs.create").len(), 0);
}

/// `POST /extension/reload?browser=<id>` reloads that profile's extension only; an unknown id reloads none.
#[tokio::test]
async fn an_extension_reload_can_name_one_browser() {
    let (h, seen, _events) = connected("profile-reload", 240).await;
    let id = h.handle.relay.st().links[0].id.clone();
    let token = h.handle.token().to_string();
    let reload = |path: String| {
        let token = token.clone();
        let port = h.handle.port();
        async move { http(port, "POST", &path, Some(&token), None).await.1["reloaded"].clone() }
    };
    assert_eq!(reload("/extension/reload?browser=somebody-else".into()).await, 0);
    assert!(seen.commands("runtime.reload").is_empty());
    assert_eq!(reload(format!("/extension/reload?browser={id}")).await, 1);
    eventually("the reload", || seen.commands("runtime.reload").len() == 1).await;
}
