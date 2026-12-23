//! Execute's Fetch worker. The extension owns the socket-bound debugger lease; this side owns deadlines and keeps
//! the per-tab gate closed until Chrome confirms Fetch was disabled or the attachment was reset.

use std::collections::{BTreeSet, HashMap};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail, ensure};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use browse_cdp::CdpEvent;
use browse_core::{RequestRouting, TabId};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard, broadcast, mpsc, oneshot, watch};
use tokio::time::Instant;
use url::Url;

use crate::link::Link;
use crate::relay::Relay;

mod mendel;
use mendel::Mendel;

const LIMIT: usize = 128;
const BODY_LIMIT: usize = 4 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(6);
const ENDED: &str = "the tab's request interception ended";

type Reply = oneshot::Sender<Result<Value, String>>;
struct Action {
    id: String,
    name: String,
    options: Value,
    reply: Reply,
}

struct Session {
    paused: Mutex<mpsc::Receiver<Value>>,
    actions: mpsc::Sender<Action>,
    controller: Controller,
}

type Slot = Option<Controller>;

#[derive(Clone)]
pub(crate) struct Controller {
    attachment: u64,
    stop: watch::Sender<bool>,
    end: watch::Receiver<Option<End>>,
}

struct End {
    clean: bool,
    error: Option<String>,
}

impl Controller {
    async fn finish(&self, cleanup_only: bool) -> anyhow::Result<()> {
        let mut end = self.end.clone();
        let result = end.wait_for(Option::is_some).await.map_err(|_| anyhow!(ENDED))?;
        let result = result.as_ref().unwrap();
        if (!cleanup_only || !result.clean) && let Some(error) = &result.error {
            bail!(error.clone());
        }
        Ok(())
    }

    async fn close(&self) -> anyhow::Result<()> {
        let _ = self.stop.send(true);
        self.finish(true).await
    }
}

impl Drop for Session {
    fn drop(&mut self) { let _ = self.controller.stop.send(true); }
}

#[async_trait]
impl RequestRouting for Session {
    async fn next(&self) -> anyhow::Result<Option<Value>> {
        let next = self.paused.lock().await.recv().await;
        if next.is_none() {
            self.controller.finish(false).await?;
        }
        Ok(next)
    }

    async fn act(&self, id: &str, name: &str, options: Value) -> anyhow::Result<Value> {
        let (reply, result) = oneshot::channel();
        self.actions.send(Action { id: id.into(), name: name.into(), options, reply }).await.map_err(|_| anyhow!(ENDED))?;
        result.await.map_err(|_| anyhow!(ENDED))?.map_err(anyhow::Error::msg)
    }

    async fn close(&self) -> anyhow::Result<()> {
        self.controller.close().await
    }
}

struct Tab {
    relay: Arc<Relay>,
    id: TabId,
    local: i64,
    link: Arc<Link>,
    attachment: u64,
    lease: String,
    request_timeout: Duration,
}

impl Tab {
    fn current(&self, st: &crate::relay::State) -> Option<()> {
        let entry = st.tabs.get(&self.id)?;
        let (link, local) = st.browser_tab(self.id)?;
        (local == self.local && Arc::ptr_eq(&link, &self.link) && entry.attachment_epoch == self.attachment).then_some(())
    }

    async fn send(&self, method: &str, params: Value, timeout: Duration) -> anyhow::Result<Value> {
        {
            let st = self.relay.st();
            self.current(&st).context(ENDED)?;
            ensure!(!st.tabs[&self.id].closing, "{ENDED}");
        }
        self.rpc(method, params, false, timeout).await
    }

    async fn rpc(&self, method: &str, params: Value, reset: bool, timeout: Duration) -> anyhow::Result<Value> {
        // Never look up a successor link: a cleanup command must name the original activation and socket.
        tokio::time::timeout(timeout, self.link.call("debugger.fetch", json!({
            "tabId": self.local, "lease": self.lease, "method": method, "params": params, "reset": reset,
        }), None)).await.with_context(|| format!("{method} timed out"))?.with_context(|| format!("{method} failed"))
    }

    async fn cleanup(&self, reset: bool) -> anyhow::Result<()> {
        // On socket loss or a detached target, the extension owns cleanup. Its attach barrier also covers reconnects.
        if self.current(&self.relay.st()).is_none() { return Ok(()); }
        let result = self.rpc("Fetch.disable", json!({}), reset, CLEANUP_TIMEOUT).await;
        if self.current(&self.relay.st()).is_none() { return Ok(()); }
        if result?["detached"] == true {
            self.relay.debugger_detached(self.id, &json!({ "reason": "target_closed" })).await;
        }
        Ok(())
    }

    async fn eligible(&self, event: &Value) -> bool {
        let Some(url) = event["request"]["url"].as_str().and_then(http_url) else { return false };
        let allowed = {
            let st = self.relay.st();
            if self.current(&st).is_none() || st.handoff_for_tab(self.id).is_some() {
                return false;
            }
            let entry = &st.tabs[&self.id];
            if entry.closing || entry.crashed || entry.main_frame.as_deref() != event["frameId"].as_str() {
                return false;
            }
            if event["resourceType"] != "Document" {
                return http_url(&entry.url).is_some_and(|page| page.origin() == url.origin());
            }
            entry.options.clone()
        };
        self.relay.navigation_refusal(&allowed, Some(self.id), "page.route()", url.as_str()).await.is_none()
    }
}

async fn slot(relay: &Relay, id: TabId) -> anyhow::Result<Arc<Mutex<Slot>>> {
    let state = relay.st().tabs.get(&id).context("The tab went away")?.state.clone();
    Ok(state.get_or_insert(|| Arc::new(Mutex::new(None))).await)
}

/// Hold the activation gate until the handoff record is installed. No Fetch can start in the gap.
pub(crate) async fn before_handoff(relay: &Relay, id: TabId) -> anyhow::Result<OwnedMutexGuard<Slot>> {
    let mut guard = slot(relay, id).await?.lock_owned().await;
    let attachment = relay.st().tabs.get(&id).context("The tab went away")?.attachment_epoch;
    retire_replaced(&mut guard, attachment);
    if let Some(active) = guard.as_ref() {
        active.close().await.context("could not confirm request interception was stopped before handoff")?;
    }
    Ok(guard)
}

fn retire_replaced(slot: &mut Slot, attachment: u64) {
    if slot.as_ref().is_some_and(|active| active.attachment != attachment) {
        // setup_tab published a clean replacement. The old worker still owns its old socket and lease only.
        if let Some(old) = slot.take() { let _ = old.stop.send(true); }
    }
}

pub(crate) async fn start(relay: Arc<Relay>, id: TabId) -> anyhow::Result<Arc<dyn RequestRouting>> {
    start_with_timeout(relay, id, REQUEST_TIMEOUT).await
}

pub(crate) async fn start_with_timeout(relay: Arc<Relay>, id: TabId, request_timeout: Duration) -> anyhow::Result<Arc<dyn RequestRouting>> {
    let slot = slot(&relay, id).await?;
    let mut slot = slot.lock().await;
    let (tab, events) = {
        let st = relay.st();
        let entry = st.tabs.get(&id).context("The tab went away")?;
        ensure!(!entry.options.read_only, "{}", browse_core::read_only_refusal("page.route()"));
        ensure!(entry.owner == crate::relay::Owner::Relay, "page.route() requires an agent-owned tab; it cannot intercept a lent tab");
        ensure!(st.handoff_for_tab(id).is_none(), "page.route() is not available during handoff");
        let extension = entry.extension().context("page.route() needs a Chrome-family extension tab")?;
        let (link, local) = st.browser_tab(id).context("The tab's browser disconnected")?;
        ensure!(link.supports(crate::protocol::CAPABILITY_FETCH_LEASE), "page.route() requires an updated browse extension with Fetch lease support");
        retire_replaced(&mut slot, entry.attachment_epoch);
        ensure!(slot.as_ref().is_none_or(|active| active.end.borrow().as_ref().is_some_and(|end| end.clean)),
            "request interception is already active or stopping on this tab");
        (Arc::new(Tab { relay: relay.clone(), id, local, link, attachment: entry.attachment_epoch,
            lease: browse_core::rand::random_hex(16), request_timeout }), extension.events.subscribe())
    };
    let (paused, requests) = mpsc::channel(LIMIT);
    let (actions, command) = mpsc::channel(LIMIT);
    let (stop, mut stopping) = watch::channel(false);
    let (ended, end) = watch::channel(None);
    let (ready, enabled) = oneshot::channel();
    let controller = Controller { attachment: tab.attachment, stop, end };
    *slot = Some(controller.clone());
    drop(slot);
    let session = Arc::new(Session { paused: Mutex::new(requests), actions, controller });
    tokio::spawn(async move {
        // A normal continue skips the response pause; fetch asks for one on that same network request.
        let patterns: Vec<_> = ["http://*", "https://*"].into_iter().flat_map(|url| {
            ["Request", "Response"].map(|stage| json!({ "urlPattern": url, "requestStage": stage }))
        }).collect();
        let result = tab.send("Fetch.enable", json!({ "patterns": patterns }), COMMAND_TIMEOUT).await;
        let result = match result {
            Ok(_) if !ready.is_closed() => {
                let _ = ready.send(Ok(()));
                tokio::select! {
                    _ = stopping.wait_for(|stop| *stop) => Ok(()),
                    result = run(&tab, events, &paused, command) => result,
                }
            }
            Ok(_) => Ok(()),
            Err(error) => {
                let _ = ready.send(Err(format!("{error:#}")));
                Err(anyhow!("Fetch enable was not confirmed"))
            }
        };
        let cleanup = tab.cleanup(result.is_err()).await;
        let clean = cleanup.is_ok();
        let error = cleanup.and(result).err().map(|error| format!("{error:#}"));
        let _ = ended.send(Some(End { clean, error }));
    });
    if let Err(error) = enabled.await.map_err(|_| anyhow!(ENDED))? {
        let _ = session.controller.finish(true).await;
        bail!(error);
    }
    Ok(session)
}

struct Paused {
    request: Value,
    phase: Phase,
    deadline: Instant,
}

enum Phase {
    Request,
    Waiting { reply: Reply, mendel_keys: Option<Vec<String>> },
    Reading,
    Response { head: Value, mendel: Option<Mendel> },
}

type BodyRead = Pin<Box<dyn Future<Output = (String, Value, Reply, anyhow::Result<(Value, Option<Mendel>)>)> + Send>>;

async fn run(tab: &Arc<Tab>, mut events: broadcast::Receiver<CdpEvent>, requests: &mpsc::Sender<Value>, mut commands: mpsc::Receiver<Action>) -> anyhow::Result<()> {
    let mut pending = HashMap::<String, Paused>::new();
    let mut deadlines = BTreeSet::<(Instant, String)>::new();
    let mut bodies = FuturesUnordered::<BodyRead>::new();
    loop {
        let deadline = deadlines.first().map(|(at, _)| *at);
        tokio::select! {
            _ = async { tokio::time::sleep_until(deadline.expect("an armed deadline")).await }, if deadline.is_some() => {
                let (_, id) = deadlines.pop_first().unwrap();
                let request = pending.remove(&id).unwrap();
                let (method, params) = match request.phase {
                    Phase::Request => ("Fetch.continueRequest", json!({ "requestId": id, "interceptResponse": false })),
                    Phase::Response { .. } => ("Fetch.continueResponse", json!({ "requestId": id })),
                    Phase::Waiting { reply, .. } => {
                        let _ = reply.send(Err("timed out waiting for the original response; resetting the debugger".into()));
                        bail!("original routed response missed its deadline; resetting the debugger");
                    }
                    Phase::Reading => bail!("original routed body read missed its deadline; resetting the debugger"),
                };
                tab.send(method, params, COMMAND_TIMEOUT).await?;
            }
            event = events.recv() => {
                let CdpEvent { method, mut params, session_id } = match event {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    Err(broadcast::error::RecvError::Lagged(_)) => bail!("missed browser events; interception was stopped"),
                };
                if session_id.is_some() || method != "Fetch.requestPaused" { continue; }
                let Some(id) = params["requestId"].take().as_str().map(str::to_owned) else { continue };
                let observed = Instant::now();
                let response = params.get("responseStatusCode").is_some() || params.get("responseErrorReason").is_some();
                if response {
                    if let Some(paused) = pending.get_mut(&id) {
                        if !matches!(paused.phase, Phase::Waiting { .. }) {
                            // A repeated response event cannot be continued behind a running body read or handler.
                            continue;
                        }
                        let Phase::Waiting { reply, mendel_keys } = std::mem::replace(&mut paused.phase, Phase::Reading) else { unreachable!() };
                        let tab = tab.clone();
                        let request = paused.request.clone();
                        bodies.push(Box::pin(async move {
                            let result = read_body(&tab, &id, request, &params, mendel_keys).await;
                            (id, params, reply, result)
                        }));
                    } else {
                        tab.send("Fetch.continueResponse", json!({ "requestId": id }), COMMAND_TIMEOUT).await?;
                    }
                } else if !pending.contains_key(&id) && tokio::time::timeout(tab.request_timeout, tab.eligible(&params)).await.context("route eligibility timed out")? {
                    ensure!(pending.len() < LIMIT, "too many paused requests; interception was stopped");
                    let request = params["request"].take();
                    let value = json!({ "id": id, "request": request, "resourceType": params["resourceType"] });
                    let deadline = observed + tab.request_timeout;
                    deadlines.insert((deadline, id.clone()));
                    pending.insert(id, Paused { request, phase: Phase::Request, deadline });
                    requests.try_send(value).context("could not deliver the paused request; interception was stopped")?;
                } else if !pending.contains_key(&id) {
                    tab.send("Fetch.continueRequest", json!({ "requestId": id, "interceptResponse": false }), COMMAND_TIMEOUT).await?;
                }
            }
            Some((id, head, reply, result)) = bodies.next(), if !bodies.is_empty() => {
                match result {
                    Ok((value, mendel)) => {
                        pending.get_mut(&id).unwrap().phase = Phase::Response { head, mendel };
                        let _ = reply.send(Ok(value));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(format!("{error:#}")));
                        // An RPC error or local timeout is not a completed body read. Never issue a continue here.
                        bail!("original routed body read was not confirmed; resetting the debugger");
                    }
                }
            }
            command = commands.recv() => {
                let Some(Action { id, name, options, reply }) = command else { return Ok(()) };
                let Some(paused) = pending.get_mut(&id) else {
                    let _ = reply.send(Err("this route is no longer paused".into()));
                    continue;
                };
                let (method, params, mendel_keys) = match action_command(&id, paused, &name, options) {
                    Ok(command) => command,
                    Err(error) => { let _ = reply.send(Err(format!("{error:#}"))); continue; }
                };
                match tab.send(method, params, COMMAND_TIMEOUT).await {
                    Ok(_) if name == "fetch" => paused.phase = Phase::Waiting { reply, mendel_keys },
                    Ok(result) => {
                        let deadline = pending.remove(&id).unwrap().deadline;
                        deadlines.remove(&(deadline, id));
                        let _ = reply.send(Ok(result));
                    }
                    Err(_) => {
                        let _ = reply.send(Err(format!("{method} was not confirmed; resetting the debugger")));
                        bail!("route action was not confirmed; resetting the debugger");
                    }
                }
            }
        }
    }
}

type ActionCommand = (&'static str, Value, Option<Vec<String>>);

fn action_command(id: &str, paused: &Paused, action: &str, options: Value) -> anyhow::Result<ActionCommand> {
    let (response, mendel) = match &paused.phase {
        Phase::Request => (None, None),
        Phase::Response { head, mendel } => (Some(head), mendel.as_ref()),
        _ => bail!("await route.fetch() before handling the route"),
    };
    let mut mendel_keys = None;
    let (method, mut params) = match action {
        "fetch" => {
            ensure!(response.is_none(), "route.fetch() can only be called once per request");
            if !options.is_null() {
                let options = options_object(&options, &["mendelFlags"])?;
                mendel_keys = options.get("mendelFlags").map(Mendel::keys).transpose()?;
            }
            ("Fetch.continueRequest", json!({ "interceptResponse": true }))
        }
        "continue" => match response {
            None => ("Fetch.continueRequest", continue_params(&paused.request, options)?),
            Some(_) => {
                ensure!(options.as_object().is_some_and(serde_json::Map::is_empty), "route.continue() cannot override a request after route.fetch()");
                ("Fetch.continueResponse", json!({}))
            }
        },
        "fulfill" => ("Fetch.fulfillRequest", fulfill_params(&options, response, mendel)?),
        "abort" => ("Fetch.failRequest", json!({ "errorReason": "Aborted" })),
        _ => bail!("unknown route action"),
    };
    params["requestId"] = id.into();
    Ok((method, params, mendel_keys))
}

fn http_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none()).then_some(url)
}

fn wire_headers(headers: &Value) -> anyhow::Result<Vec<Value>> {
    let headers = headers.as_object().context("headers must be an object of strings")?;
    headers.iter().map(|(name, value)| {
        let value = value.as_str().context("header values must be strings")?;
        let name = name.to_ascii_lowercase();
        ensure!(!profile_cookie_header(&name) && !matches!(name.as_str(), "host" | "cookie" | "authorization" | "proxy-authorization" | "location"), "route cannot override the {name} header");
        Ok(json!({ "name": name, "value": value }))
    }).collect()
}

fn profile_cookie_header(name: &str) -> bool {
    ["set-cookie", "set-cookie2", "clear-site-data"].iter().any(|header| name.eq_ignore_ascii_case(header))
}

fn options_object<'a>(options: &'a Value, supported: &[&str]) -> anyhow::Result<&'a serde_json::Map<String, Value>> {
    let map = options.as_object().context("route options must be an object")?;
    ensure!(map.keys().all(|key| supported.contains(&key.as_str())), "unsupported route option (use {})", supported.join(", "));
    Ok(map)
}

fn continue_params(request: &Value, options: Value) -> anyhow::Result<Value> {
    let options = options_object(&options, &["url", "method", "headers", "postData"])?;
    let mut params = json!({ "interceptResponse": false });
    if let Some(url) = options.get("url") {
        let new = url.as_str().and_then(http_url).context("route.continue() needs an absolute HTTP(S) URL")?;
        let old = request["url"].as_str().and_then(http_url).context("invalid original URL")?;
        ensure!(new.origin() == old.origin(), "route.continue() cannot change the request's origin");
        params["url"] = new.as_str().into();
    }
    if let Some(method) = options.get("method") {
        params["method"] = method.as_str().context("method must be a string")?.into();
    }
    if let Some(headers) = options.get("headers") {
        params["headers"] = json!(wire_headers(headers)?);
    }
    if let Some(body) = options.get("postData") {
        let text = body.as_str().context("postData must be a string")?;
        ensure!(text.len() <= BODY_LIMIT, "route postData exceeds the body limit");
        params["postData"] = STANDARD.encode(text).into();
    }
    Ok(params)
}

fn fulfill_params(options: &Value, response: Option<&Value>, mendel: Option<&Mendel>) -> anyhow::Result<Value> {
    let map = options_object(options, &["status", "headers", "body", "json", "contentType", "mendelFlags"])?;
    let status = match map.get("status") {
        Some(value) => value.as_u64().context("status must be an integer")?,
        None => response.and_then(|value| value["responseStatusCode"].as_u64()).unwrap_or(200),
    };
    ensure!((200..=599).contains(&status), "status must be 200–599");
    ensure!(["body", "json", "mendelFlags"].iter().filter(|key| map.contains_key(**key)).count() <= 1, "pass only one of body, json or mendelFlags");
    let body = if let Some(json) = map.get("json") {
        Some(std::borrow::Cow::Owned(json.to_string()))
    } else if let Some(body) = map.get("body") {
        Some(std::borrow::Cow::Borrowed(body.as_str().context("body must be a string")?))
    } else if let Some(overrides) = map.get("mendelFlags") {
        Some(std::borrow::Cow::Owned(mendel.context("route.fetch() did not extract any Mendel flags")?.rewrite(overrides)?))
    } else {
        None
    };
    let content_type = match map.get("contentType") {
        Some(value) => Some(value.as_str().context("contentType must be a string")?),
        None if !map.get("headers").and_then(Value::as_object).is_some_and(|headers| headers.keys().any(|name| name.eq_ignore_ascii_case("content-type"))) => {
            map.contains_key("json").then_some("application/json")
        }
        None => None,
    };
    let mut headers = match map.get("headers") {
        Some(value) => wire_headers(value)?,
        None => response.and_then(|value| value["responseHeaders"].as_array()).cloned().unwrap_or_default(),
    };
    headers.retain(|header| {
        let name = header["name"].as_str().unwrap_or_default();
        !(profile_cookie_header(name)
            || content_type.is_some() && name.eq_ignore_ascii_case("content-type")
            || (response.is_none() || body.is_some()) && ["content-length", "content-encoding", "transfer-encoding"].iter().any(|entry| name.eq_ignore_ascii_case(entry)))
    });
    if let Some(content_type) = content_type {
        headers.push(json!({ "name": "content-type", "value": content_type }));
    }
    let mut result = json!({ "responseCode": status, "responseHeaders": headers });
    if let Some(body) = body {
        ensure!(body.len() <= BODY_LIMIT, "route fulfill body exceeds the body limit");
        result["body"] = STANDARD.encode(body.as_bytes()).into();
    }
    Ok(result)
}

async fn read_body(tab: &Tab, id: &str, request: Value, response: &Value, mendel_keys: Option<Vec<String>>) -> anyhow::Result<(Value, Option<Mendel>)> {
    let status = response["responseStatusCode"].as_u64().unwrap_or_default();
    let headers = response["responseHeaders"].as_array().map(Vec::as_slice).unwrap_or_default();
    let header = |name: &str| headers.iter().find(|entry| entry["name"].as_str().is_some_and(|key| key.eq_ignore_ascii_case(name))).and_then(|entry| entry["value"].as_str());
    let mime = header("content-type").unwrap_or_default().split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let mendel_html = mendel_keys.is_some() && mime == "text/html";
    let structured = mime == "application/json" || mime.ends_with("+json") || matches!(mime.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data");
    let raw = if status >= 200 && status != 204 && status != 205 && !(300..400).contains(&status) && request["method"] != "HEAD"
        && (mendel_html || structured) && header("content-length").and_then(|size| size.parse::<usize>().ok()).is_none_or(|size| size <= BODY_LIMIT)
    {
        let mut result = tab.send("Fetch.getResponseBody", json!({ "requestId": id }), tab.request_timeout).await.map_err(|_| anyhow!("could not confirm the original response body read"))?;
        if result["base64Encoded"] == true {
            result["body"].as_str().filter(|text| text.len() <= 4 * BODY_LIMIT.div_ceil(3)).and_then(|text| STANDARD.decode(text).ok())
                .filter(|bytes| bytes.len() <= BODY_LIMIT).and_then(|bytes| String::from_utf8(bytes).ok()).map(Value::String).unwrap_or_default()
        } else if result["body"].as_str().is_some_and(|text| text.len() <= BODY_LIMIT) {
            result["body"].take()
        } else {
            Value::Null
        }
    } else { Value::Null };
    let (body, mendel_flags, mendel) = if mendel_html {
        let html = match raw {
            Value::String(source) => Mendel::extract(source, mendel_keys.unwrap()),
            _ => None,
        };
        match html {
            Some((mendel, flags)) => (Value::Null, Value::String(flags.to_string()), Some(mendel)),
            None => (Value::Null, Value::Null, None),
        }
    } else { (raw, Value::Null, None) };
    Ok((json!({ "status": status, "statusText": response["responseStatusText"], "headers": headers, "body": body,
        "request": request, "mendelFlags": mendel_flags }), mendel))
}
