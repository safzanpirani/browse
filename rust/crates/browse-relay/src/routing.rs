//! Execute's Fetch interception, tied to one attachment of one extension tab. The worker owns Fetch from
//! enable through disable even if the caller drops the execute or a CDP command is still in flight.

use std::collections::HashMap;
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
use tokio::sync::{Mutex, broadcast, mpsc, oneshot, watch};
use url::Url;

use crate::link::Link;
use crate::relay::Relay;

const LIMIT: usize = 128;
const BODY_LIMIT: usize = 4 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_TIMEOUT: Duration = Duration::from_secs(20);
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
    stop: watch::Sender<bool>,
    end: watch::Receiver<Option<Result<(), String>>>,
}

impl Session {
    async fn ended(&self) -> anyhow::Result<()> {
        let mut end = self.end.clone();
        let result = end.wait_for(Option::is_some).await.map_err(|_| anyhow!(ENDED))?;
        result.as_ref().unwrap().clone().map_err(anyhow::Error::msg)
    }
}

#[async_trait]
impl RequestRouting for Session {
    async fn next(&self) -> anyhow::Result<Option<Value>> {
        let next = self.paused.lock().await.recv().await;
        if next.is_none() {
            self.ended().await?;
        }
        Ok(next)
    }

    async fn act(&self, id: &str, name: &str, options: Value) -> anyhow::Result<Value> {
        let (reply, result) = oneshot::channel();
        self.actions.send(Action { id: id.into(), name: name.into(), options, reply }).await.map_err(|_| anyhow!(ENDED))?;
        result.await.map_err(|_| anyhow!(ENDED))?.map_err(anyhow::Error::msg)
    }

    async fn close(&self) -> anyhow::Result<()> {
        let _ = self.stop.send(true);
        self.ended().await
    }
}

struct Tab {
    relay: Arc<Relay>,
    id: TabId,
    local: i64,
    link: Arc<Link>,
    events: broadcast::WeakSender<CdpEvent>,
}

impl Tab {
    fn current(&self, st: &crate::relay::State) -> Option<()> {
        let entry = st.tabs.get(&self.id)?;
        let (link, local) = st.browser_tab(self.id)?;
        (local == self.local && Arc::ptr_eq(&link, &self.link) && entry.events.same_channel(&self.events.upgrade()?)).then_some(())
    }

    async fn send(&self, method: &str, params: Value, timeout: Duration) -> anyhow::Result<Value> {
        {
            let st = self.relay.st();
            self.current(&st).context(ENDED)?;
            ensure!(method == "Fetch.disable" || !st.tabs[&self.id].closing, "{ENDED}");
        }
        // Use the original link and browser-local tab ID, never a fresh lookup by profile or relay tab ID.
        tokio::time::timeout(timeout, self.link.call("debugger.sendCommand", json!({ "tabId": self.local, "method": method, "params": params }), None))
            .await.with_context(|| format!("{method} timed out"))?
            .with_context(|| format!("{method} failed"))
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

pub(crate) async fn start(relay: Arc<Relay>, id: TabId) -> anyhow::Result<Arc<dyn RequestRouting>> {
    let (tab, events, state) = {
        let st = relay.st();
        let entry = st.tabs.get(&id).context("The tab went away")?;
        ensure!(!entry.options.read_only, "{}", browse_core::read_only_refusal("page.route()"));
        ensure!(st.handoff_for_tab(id).is_none(), "page.route() is not available during handoff");
        ensure!(!entry.backend.is_direct(), "page.route() needs a Chrome-family extension tab");
        let (link, local) = st.browser_tab(id).context("The tab's browser disconnected")?;
        (Arc::new(Tab { relay: relay.clone(), id, local, link, events: entry.events.downgrade() }), entry.events.subscribe(), entry.state.clone())
    };
    let lease = state.get_or_insert("browse-relay/fetch", || Arc::new(Mutex::new(()))).await;
    let lease = lease.try_lock_owned().map_err(|_| anyhow!("request interception is already active or stopping on this tab"))?;
    let (paused, requests) = mpsc::channel(LIMIT);
    let (actions, command) = mpsc::channel(LIMIT);
    let (stop, mut stopping) = watch::channel(false);
    let (ended, end) = watch::channel(None);
    let (ready, enabled) = oneshot::channel();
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
                Ok(())
            }
        };
        // Detaching the debugger already removes Fetch. Never disable a replacement attachment.
        let cleanup = if tab.current(&tab.relay.st()).is_some() {
            tab.send("Fetch.disable", json!({}), COMMAND_TIMEOUT).await.map(|_| ())
        } else {
            Ok(())
        };
        drop(lease);
        let _ = ended.send(Some(result.and(cleanup).map_err(|error| format!("{error:#}"))));
    });
    let session = Arc::new(Session { paused: Mutex::new(requests), actions, stop, end });
    if let Err(error) = enabled.await.map_err(|_| anyhow!(ENDED))? {
        let _ = session.ended().await;
        bail!(error);
    }
    Ok(session)
}

struct Paused {
    request: Value,
    phase: Phase,
}

enum Phase {
    Request,
    Waiting(Reply),
    Reading,
    Response(Value),
}

type BodyRead = Pin<Box<dyn Future<Output = (String, Value, Reply, anyhow::Result<Value>)> + Send>>;

async fn run(tab: &Arc<Tab>, mut events: broadcast::Receiver<CdpEvent>, requests: &mpsc::Sender<Value>, mut commands: mpsc::Receiver<Action>) -> anyhow::Result<()> {
    let mut pending = HashMap::<String, Paused>::new();
    let mut bodies = FuturesUnordered::<BodyRead>::new();
    loop {
        tokio::select! {
            event = events.recv() => {
                let CdpEvent { method, mut params, session_id } = match event {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    Err(broadcast::error::RecvError::Lagged(_)) => bail!("missed browser events; interception was stopped"),
                };
                if session_id.is_some() || method != "Fetch.requestPaused" { continue; }
                let Some(id) = params["requestId"].take().as_str().map(str::to_owned) else { continue };
                let response = params.get("responseStatusCode").is_some() || params.get("responseErrorReason").is_some();
                if response {
                    if let Some(paused) = pending.get_mut(&id) && matches!(paused.phase, Phase::Waiting(_)) {
                        let Phase::Waiting(reply) = std::mem::replace(&mut paused.phase, Phase::Reading) else { unreachable!() };
                        let tab = tab.clone();
                        let request = paused.request.clone();
                        bodies.push(Box::pin(async move {
                            let result = read_body(&tab, &id, request, &params).await;
                            (id, params, reply, result)
                        }));
                    } else {
                        tab.send("Fetch.continueResponse", json!({ "requestId": id }), COMMAND_TIMEOUT).await?;
                    }
                } else if tab.eligible(&params).await {
                    ensure!(pending.len() < LIMIT, "too many paused requests; interception was stopped");
                    let request = params["request"].take();
                    let value = json!({ "id": id, "request": request, "resourceType": params["resourceType"] });
                    pending.insert(id, Paused { request, phase: Phase::Request });
                    requests.try_send(value).context("could not deliver the paused request; interception was stopped")?;
                } else {
                    tab.send("Fetch.continueRequest", json!({ "requestId": id, "interceptResponse": false }), COMMAND_TIMEOUT).await?;
                }
            }
            Some((id, response, reply, result)) = bodies.next(), if !bodies.is_empty() => {
                if let Some(paused) = pending.get_mut(&id) {
                    paused.phase = Phase::Response(response);
                }
                let _ = reply.send(result.map_err(|error| format!("{error:#}")));
            }
            command = commands.recv() => {
                let Some(Action { id, name, options, reply }) = command else { return Ok(()) };
                let Some(paused) = pending.get_mut(&id) else {
                    let _ = reply.send(Err("this route is no longer paused".into()));
                    continue;
                };
                let result = act(tab, &id, paused, &name, options).await;
                if result.is_ok() {
                    if name == "fetch" {
                        paused.phase = Phase::Waiting(reply);
                        continue;
                    }
                    pending.remove(&id);
                }
                let _ = reply.send(result.map_err(|error| format!("{error:#}")));
            }
        }
    }
}

async fn act(tab: &Tab, id: &str, paused: &Paused, action: &str, options: Value) -> anyhow::Result<Value> {
    let response = match &paused.phase {
        Phase::Request => None,
        Phase::Response(response) => Some(response),
        _ => bail!("await route.fetch() before handling the route"),
    };
    let (method, mut params) = match action {
        "fetch" => {
            ensure!(response.is_none(), "route.fetch() can only be called once per request");
            ensure!(options.is_null(), "route.fetch() does not take options");
            ("Fetch.continueRequest", json!({ "interceptResponse": true }))
        }
        "continue" => match response {
            None => ("Fetch.continueRequest", continue_params(&paused.request, options)?),
            Some(_) => {
                ensure!(options.as_object().is_some_and(serde_json::Map::is_empty), "route.continue() cannot override a request after route.fetch()");
                ("Fetch.continueResponse", json!({}))
            }
        },
        "fulfill" => ("Fetch.fulfillRequest", fulfill_params(&options, response)?),
        "abort" => ("Fetch.failRequest", json!({ "errorReason": "Aborted" })),
        _ => bail!("unknown route action"),
    };
    params["requestId"] = id.into();
    // Do not surface arbitrary CDP error text here: it can contain the request URL or server headers.
    tab.send(method, params, COMMAND_TIMEOUT).await.map_err(|_| anyhow!("{method} could not handle the paused request"))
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
        ensure!(!matches!(name.as_str(), "host" | "cookie" | "set-cookie" | "set-cookie2" | "authorization" | "proxy-authorization" | "location"), "route cannot override the {name} header");
        Ok(json!({ "name": name, "value": value }))
    }).collect()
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

fn fulfill_params(options: &Value, response: Option<&Value>) -> anyhow::Result<Value> {
    let map = options_object(options, &["status", "headers", "body", "json", "contentType"])?;
    let status = match map.get("status") {
        Some(value) => value.as_u64().context("status must be an integer")?,
        None => response.and_then(|value| value["responseStatusCode"].as_u64()).unwrap_or(200),
    };
    ensure!((200..=599).contains(&status), "status must be 200–599");
    ensure!(!map.contains_key("body") || !map.contains_key("json"), "pass body or json, not both");
    let body = if let Some(json) = map.get("json") {
        Some(std::borrow::Cow::Owned(json.to_string()))
    } else if let Some(body) = map.get("body") {
        Some(std::borrow::Cow::Borrowed(body.as_str().context("body must be a string")?))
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
        !(content_type.is_some() && name.eq_ignore_ascii_case("content-type")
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

async fn read_body(tab: &Tab, id: &str, request: Value, response: &Value) -> anyhow::Result<Value> {
    let status = response["responseStatusCode"].as_u64().context("the routed request did not receive a response")?;
    let headers = response["responseHeaders"].as_array().map(Vec::as_slice).unwrap_or_default();
    let header = |name: &str| headers.iter().find(|entry| entry["name"].as_str().is_some_and(|key| key.eq_ignore_ascii_case(name))).and_then(|entry| entry["value"].as_str());
    let mime = header("content-type").unwrap_or_default().to_ascii_lowercase();
    let body = if matches!(status, 204 | 205) || request["method"] == "HEAD" {
        Value::String(String::new())
    } else if (300..400).contains(&status) || header("content-length").and_then(|size| size.parse::<usize>().ok()).is_some_and(|size| size > BODY_LIMIT)
        || !(mime.starts_with("text/") || mime.contains("json") || mime.contains("application/x-www-form-urlencoded") || mime.contains("multipart/form-data"))
    {
        Value::Null
    } else {
        let mut result = tab.send("Fetch.getResponseBody", json!({ "requestId": id }), BODY_TIMEOUT).await.map_err(|_| anyhow!("could not read the original response body"))?;
        if result["base64Encoded"] == true {
            result["body"].as_str().filter(|text| text.len() <= 4 * BODY_LIMIT.div_ceil(3)).and_then(|text| STANDARD.decode(text).ok())
                .filter(|bytes| bytes.len() <= BODY_LIMIT).and_then(|bytes| String::from_utf8(bytes).ok()).map(Value::String).unwrap_or_default()
        } else if result["body"].as_str().is_some_and(|text| text.len() <= BODY_LIMIT) {
            result["body"].take()
        } else {
            Value::Null
        }
    };
    Ok(json!({ "status": status, "statusText": response["responseStatusText"], "headers": headers, "body": body, "request": request }))
}
