//! The omp fork's tests of directly driven browsers: calls that hang, browsers named by id, and handoff cards.

use super::*;

/// A driver whose attach never answers fails the open with a reported timeout, closes the target it opened, and
/// the relay keeps accepting work.
#[tokio::test]
async fn a_direct_attach_that_hangs_times_out_and_the_relay_keeps_working() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    register(&relay, &fake).await;
    fake.hang_attach.store(true, Ordering::SeqCst);
    let browser = h.handle.browser();
    let options = TabOptions { browser: Some("firefox".into()), ..TabOptions::default() };
    let started = Instant::now();
    let error = browser.open_tab(Some("https://example.com/"), &options).await.unwrap_err().to_string();
    assert!(error.contains("attach") && error.contains("didn't answer"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(relay.st().tabs.is_empty());
    assert_eq!(fake.closed(), fake.opened(), "the target whose attach timed out is closed");

    fake.hang_attach.store(false, Ordering::SeqCst);
    let opened = browser.open_tab(Some("https://example.com/"), &options).await.unwrap();
    assert!(relay.st().tabs.contains_key(&opened.tab));
}

#[tokio::test]
async fn a_popup_is_closed_when_its_attach_hangs() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    register(&relay, &fake).await;
    let info = h.handle.browser().open_tab(Some("https://example.com/"), &allowed(&["example.com"])).await.unwrap();
    fake.hang_attach.store(true, Ordering::SeqCst);
    let popup = fake.popup(&fake.opened()[0]);
    eventually("the unattached popup to close", || fake.closed().contains(&popup)).await;
    assert!(relay.st().tabs.contains_key(&info.tab));
}

#[tokio::test]
async fn a_hung_quit_still_ends_the_session() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    let entry = register(&relay, &fake).await;
    fake.hang_quit.store(true, Ordering::SeqCst);
    relay.disconnect_driver(&entry, true).await;
    assert_eq!(fake.shutdowns.load(Ordering::SeqCst), 1);
    assert!(relay.st().drivers.is_empty());
}

/// A chosen id in a directly driven browser is reused when `browser` names that browser, as opening it did, and
/// refused when it names the extension's browser; the extension's own chosen tab is refused for the direct one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chosen_id_in_a_direct_browser_is_reused_only_from_that_browser() {
    let (h, _seen, _events) = connected("profile-direct-reuse", 700).await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    register(&relay, &fake).await;
    let chrome = relay.st().links[0].id.clone();
    let new = |id: &str, browser: &str| tool(&relay, "tabs", json!({ "action": "new", "id": id, "browser": browser }));

    let opened = text(&serde_json::to_value(new("ff-mail", "firefox").await).unwrap());
    let tab = opened["tab"].as_i64().unwrap();
    assert!(tab >= DIRECT_TAB_BASE, "{opened}");
    let again = text(&serde_json::to_value(new("ff-mail", "Firefox").await).unwrap());
    assert_eq!((again["tab"].as_i64(), again["existed"].as_bool()), (Some(tab), Some(true)), "{again}");
    assert_eq!(fake.opened().len(), 1, "reuse opens nothing");

    let refused = new("ff-mail", &chrome).await;
    assert!(refused.is_error && super::super::tool_text(&refused).contains("is in browser firefox"), "{}", super::super::tool_text(&refused));
    let mine = text(&serde_json::to_value(new("chrome-mail", &chrome).await).unwrap())["tab"].as_i64().unwrap();
    assert!(mine < DIRECT_TAB_BASE);
    let refused = new("chrome-mail", "firefox").await;
    assert!(refused.is_error && super::super::tool_text(&refused).contains(&format!("is in browser {chrome}")), "{}", super::super::tool_text(&refused));
    assert_eq!(fake.opened().len(), 1);
}

/// A direct driver's endpoint matches exactly, so a mixed-case endpoint that opened a chosen tab reuses it too.
#[tokio::test]
async fn a_chosen_id_opened_by_a_mixed_case_endpoint_is_reused_by_it() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    let driver: Arc<dyn BrowserDriver> = fake.clone();
    let endpoint = "ws://127.0.0.1:1/Session/AbC";
    relay.register_driver(driver, "driver:fake:mixed".into(), "Firefox".into(), None, Some(endpoint.into()), true).await.unwrap();
    let new = || tool(&relay, "tabs", json!({ "action": "new", "id": "mixed", "browser": endpoint }));
    let opened = text(&serde_json::to_value(new().await).unwrap());
    let tab = opened["tab"].as_i64().unwrap();
    assert!(tab >= DIRECT_TAB_BASE, "{opened}");
    let again = new().await;
    assert!(!again.is_error, "{}", super::super::tool_text(&again));
    let again = text(&serde_json::to_value(again).unwrap());
    assert_eq!((again["tab"].as_i64(), again["existed"].as_bool()), (Some(tab), Some(true)), "{again}");
    assert_eq!(fake.opened().len(), 1);
}

/// `settings` names a browser as opening a tab does: a Chrome extension whose id is `firefox` wins over a direct
/// driver named Firefox, and only the direct driver itself is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_resolve_a_named_browser_as_opening_a_tab_does() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    relay.st().known.insert("profile-settings".into(), crate::relay::KnownBrowser { id: "firefox".into(), name: "Test Chrome".into() });
    let socket = pair_with_token(h.handle.port(), &h.paths, "profile-settings").await;
    let (_seen, events) = fake_extension(socket, 800);
    events.send(json!({ "method": "ready" })).unwrap();
    eventually("the extension", || relay.st().links.iter().any(|l| l.connected())).await;
    let fake = FakeBrowser::new();
    let entry = register(&relay, &fake).await;
    assert_eq!((entry.id.as_str(), entry.name.as_str()), ("firefox-2", "Firefox"));

    let tab = text(&serde_json::to_value(tool(&relay, "tabs", json!({ "action": "new", "browser": "firefox" })).await).unwrap())["tab"].as_i64().unwrap();
    assert!(tab < DIRECT_TAB_BASE, "tabs new picks the extension");
    let settings = tool(&relay, "settings", json!({ "browser": "firefox" })).await;
    assert!(!settings.is_error, "{}", super::super::tool_text(&settings));
    let refused = tool(&relay, "settings", json!({ "browser": "firefox-2" })).await;
    assert!(refused.is_error && super::super::tool_text(&refused).contains("is driven directly"), "{}", super::super::tool_text(&refused));
    assert!(fake.opened().is_empty());
}

/// A restart whose driver session never ends still finishes: the shutdown's per-step timeout drops the wait.
#[tokio::test]
async fn relay_shutdown_does_not_wait_for_a_hanging_driver_session() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    register(&relay, &fake).await;
    h.handle.browser().open_tab(None, &TabOptions::default()).await.unwrap();
    fake.hang_shutdown.store(true, Ordering::SeqCst);
    let started = Instant::now();
    h.handle.stop();
    let finished = relay.clone();
    eventually_within("the relay to finish", Duration::from_secs(3), || finished.finished.load(Ordering::SeqCst)).await;
    assert!(started.elapsed() < Duration::from_secs(2), "shutdown took {:?}", started.elapsed());
    assert_eq!(fake.shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(fake.closed(), fake.opened());
    assert!(relay.st().drivers.is_empty());
    assert!(relay.st().tabs.is_empty());
}

/// A browser that accepts the socket but never answers session.new times the connect out, frees its key, and can be
/// connected again once it answers.
#[tokio::test]
async fn a_connect_whose_bidi_session_hangs_times_out_and_frees_the_key() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let hold = Arc::new(Notify::new());
    let (hung, seen) = fake_bidi(Some(hold.clone())).await;
    let token = h.handle.token().to_string();
    let body = json!({ "protocol": "webdriver-bidi", "url": format!("ws://127.0.0.1:{hung}"), "key": "driver:bidi:hang-test" });
    let started = Instant::now();
    let (status, timed_out) = http(h.handle.port(), "POST", "/drivers/connect", Some(&token), Some(body)).await;
    assert_eq!(status, 502, "{timed_out}");
    assert_eq!(timed_out["code"], "driver-connect-failed");
    assert!(timed_out["error"].as_str().unwrap().contains("didn't answer"), "{timed_out}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(seen.lock().unwrap().iter().any(|m| m == "session.new"));
    assert!(relay.st().drivers.is_empty());
    assert!(relay.st().connecting.is_empty(), "the connecting key is freed");
    hold.notify_one();

    eventually("the late session to end", || seen.lock().unwrap().iter().any(|m| m == "session.end")).await;
    hold.notify_one();
    let retried = json!({ "protocol": "webdriver-bidi", "url": format!("ws://127.0.0.1:{hung}"), "key": "driver:bidi:hang-test" });
    let (status, connected) = http(h.handle.port(), "POST", "/drivers/connect", Some(&token), Some(retried)).await;
    assert_eq!(status, 200, "{connected}");
    assert_eq!(connected["browser"]["key"], "driver:bidi:hang-test");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_handoff_takes_its_card_down_when_killed_cancelled_or_timed_out() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    register(&relay, &fake).await;
    let browser = h.handle.browser();
    let info = browser.open_tab(Some("https://example.com/"), &TabOptions::default()).await.unwrap();
    let page = fake.tab(&fake.opened()[0]);

    // Killed while waiting (the call's task is aborted): the guard still takes the card down.
    let waiting = relay.clone();
    let handoff = tokio::spawn(async move { waiting.run_handoff(info.tab, "Finish in the page", Duration::from_secs(30)).await });
    let watched = page.clone();
    eventually("the card to be drawn", || watched.evaluated("browse-handoff:install") >= 1).await;
    handoff.abort();
    let _ = handoff.await;
    eventually("the killed call's card to come down", || watched.evaluated("browse-handoff:remove") >= 1).await;
    assert!(relay.st().handoff_for_tab(info.tab).is_none());

    // Cancelled by the relay: same teardown.
    let waiting = relay.clone();
    let handoff = tokio::spawn(async move { waiting.run_handoff(info.tab, "Finish in the page", Duration::from_secs(30)).await });
    let watched = page.clone();
    eventually("the second card to be drawn", || watched.evaluated("browse-handoff:install") >= 2).await;
    let before = page.evaluated("browse-handoff:remove");
    relay.finish_handoff(info.tab, "cancelled");
    let result = tokio::time::timeout(Duration::from_secs(5), handoff).await.unwrap().unwrap().unwrap();
    assert_eq!(result.outcome, "cancelled");
    eventually("the cancelled card to come down", || page.evaluated("browse-handoff:remove") > before).await;

    // Timed out: the card comes down the same way.
    let before = page.evaluated("browse-handoff:remove");
    let result = tokio::time::timeout(Duration::from_secs(5), relay.run_handoff(info.tab, "Finish in the page", Duration::from_millis(80))).await.unwrap().unwrap();
    assert_eq!(result.outcome, "timeout");
    eventually("the timed-out card to come down", || page.evaluated("browse-handoff:remove") > before).await;
    assert!(relay.st().handoff_for_tab(info.tab).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_direct_handoff_clears_the_stale_card_before_drawing_its_own() {
    let h = harness().await;
    let relay = h.handle.relay.clone();
    let fake = FakeBrowser::new();
    register(&relay, &fake).await;
    let browser = h.handle.browser();
    let info = browser.open_tab(Some("https://example.com/"), &TabOptions::default()).await.unwrap();
    let page = fake.tab(&fake.opened()[0]);

    let first = {
        let relay = relay.clone();
        tokio::spawn(async move { relay.run_handoff(info.tab, "First message", Duration::from_secs(30)).await })
    };
    let watched = page.clone();
    eventually("the first card", || watched.evaluated("browse-handoff:install") >= 1).await;
    let second = {
        let relay = relay.clone();
        tokio::spawn(async move { relay.run_handoff(info.tab, "Second message", Duration::from_secs(30)).await })
    };
    eventually("the second card", || watched.evaluated("browse-handoff:install") >= 2).await;
    let first = tokio::time::timeout(Duration::from_secs(5), first).await.unwrap().unwrap().unwrap();
    assert_eq!(first.outcome, "cancelled", "a new handoff cancels the old one");

    assert!(relay.st().handoff_for_tab(info.tab).is_some_and(|h| h.message == "Second message"));
    *page.default_wait.lock().unwrap() = "continue";
    let second = tokio::time::timeout(Duration::from_secs(5), second).await.unwrap().unwrap().unwrap();
    assert_eq!(second.outcome, "continued", "only the replacement gets the user's answer");
    assert!(relay.st().handoff_for_tab(info.tab).is_none());
}
