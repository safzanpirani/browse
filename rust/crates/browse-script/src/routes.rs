//! Scope route calls to this execute's page, and scrub network data before it crosses into QuickJS.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use anyhow::{Context, bail};
use browse_capture::redaction::{Header, SecretRedactor};
use browse_core::{RequestRouting, TabId, ToolContext};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

pub(crate) struct Routes {
    tab: AtomicI64,
    next_epoch: AtomicU64,
    session: Mutex<Option<(u64, Arc<dyn RequestRouting>)>>,
}

impl Routes {
    pub fn new(tab: Option<TabId>) -> Self {
        Self { tab: AtomicI64::new(tab.unwrap_or(0)), next_epoch: AtomicU64::new(1), session: Mutex::new(None) }
    }

    pub fn bind_navigation(&self, result: &Value) {
        if self.tab.load(Ordering::Relaxed) == 0
            && let Some(text) = result["text"].as_str()
            && let Ok(result) = serde_json::from_str::<Value>(text)
            && let Some(tab) = result["tab"].as_i64()
        {
            let _ = self.tab.compare_exchange(0, tab, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    pub async fn close(&self) -> anyhow::Result<()> {
        let mut session = self.session.lock().await;
        if let Some((_, routing)) = session.take() {
            routing.close().await?;
        }
        Ok(())
    }

    pub async fn call(&self, ctx: &ToolContext, op: &str, payload: Value) -> Result<Value, String> {
        self.call_inner(ctx, op, payload).await.map_err(|error| format!("{error:#}"))
    }

    async fn call_inner(&self, ctx: &ToolContext, op: &str, mut payload: Value) -> anyhow::Result<Value> {
        let tab = crate::host::tab_argument(ctx, &payload)?;
        if tab == 0 || tab != self.tab.load(Ordering::Relaxed) {
            bail!("page.route() only works on this execute's page; pass its tab to execute");
        }
        let mut session = self.session.lock().await;
        if op == "route-start" {
            if let Some((_, routing)) = session.take() {
                routing.close().await?;
            }
            let routing = ctx.browser.route_requests(tab).await?;
            let epoch = self.next_epoch.fetch_add(1, Ordering::Relaxed);
            *session = Some((epoch, routing));
            return Ok(json!(epoch));
        }
        let epoch = payload["epoch"].as_u64().context("missing route generation")?;
        let routing = session.as_ref().filter(|(current, _)| *current == epoch).map(|(_, routing)| routing.clone());
        let Some(routing) = routing else {
            if matches!(op, "route-next" | "route-stop") { return Ok(Value::Null); }
            bail!("page.route() is no longer active");
        };
        if op == "route-stop" {
            session.take();
            routing.close().await?;
            return Ok(Value::Null);
        }
        drop(session);
        match op {
            "route-next" => Ok(routing.next().await?.map(protect_request).unwrap_or_default()),
            "route-act" => {
                let options = payload["options"].take();
                let id = payload["id"].as_str().context("no routed request id")?;
                let action = payload["action"].as_str().context("no route action")?;
                let result = routing.act(id, action, options).await?;
                Ok(if action == "fetch" { protect_response(result) } else { result })
            }
            _ => bail!("unknown route operation"),
        }
    }
}

fn headers(value: &Value) -> Vec<Header> {
    if let Some(headers) = value.as_object() {
        headers.iter().filter_map(|(name, value)| Some(Header { name: name.to_ascii_lowercase(), value: value.as_str()?.to_owned() })).collect()
    } else {
        value.as_array().into_iter().flatten().filter_map(|entry| Some(Header {
            name: entry["name"].as_str()?.to_ascii_lowercase(), value: entry["value"].as_str()?.to_owned(),
        })).collect()
    }
}

fn header_map(headers: Vec<Header>, redactor: &SecretRedactor) -> Value {
    Value::Object(headers.into_iter().map(|header| (header.name, Value::String(redactor.redact_text(&header.value)))).collect())
}

fn mime_type(headers: &[Header]) -> Option<&str> {
    headers.iter().find(|header| header.name == "content-type").map(|header| header.value.as_str())
}

// Apply the capture policy to structured text only. Documents stay in the relay, which may project selected flags.
fn body(redactor: &mut SecretRedactor, raw: &str, mime: Option<&str>) -> Option<String> {
    let mime = mime?;
    let media = mime.split(';').next()?.trim().to_ascii_lowercase();
    if raw.is_empty() && (media == "application/json" || media.ends_with("+json")) {
        return Some(String::new());
    }
    if media == "application/json" || media.ends_with("+json") || matches!(media.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data") {
        let safe = redactor.protect_body(raw, Some(mime))?;
        if media == "application/json" || media.ends_with("+json") {
            fn scrub(value: &mut Value, redactor: &SecretRedactor) {
                match value {
                    Value::Array(items) => items.iter_mut().for_each(|item| scrub(item, redactor)),
                    Value::Object(items) => items.values_mut().for_each(|item| scrub(item, redactor)),
                    Value::String(text) => *text = redactor.redact_known_body_substrings(text, 16),
                    value => *value = redactor.redact_scalar(value),
                }
            }
            let mut value: Value = serde_json::from_str(&safe).ok()?;
            scrub(&mut value, redactor);
            return serde_json::to_string(&value).ok();
        }
        return Some(redactor.redact_known_body_substrings(&safe, 16));
    }
    None
}

fn protect_request(mut event: Value) -> Value {
    let request = &mut event["request"];
    let mut redactor = SecretRedactor::new();
    let headers = redactor.protect_headers(&headers(&request["headers"]));
    let url = redactor.protect_url(request["url"].as_str().unwrap_or_default());
    let post = request["postData"].as_str().and_then(|data| body(&mut redactor, data, mime_type(&headers)));
    let mut safe = Map::new();
    safe.insert("url".into(), Value::String(redactor.redact_text(&url)));
    safe.insert("method".into(), request["method"].take());
    safe.insert("headers".into(), header_map(headers, &redactor));
    if let Some(post) = post {
        safe.insert("postData".into(), Value::String(post));
    }
    *request = Value::Object(safe);
    event
}

fn protect_response(mut result: Value) -> Value {
    let mut redactor = SecretRedactor::new();
    let request = result["request"].take();
    let request_headers = redactor.protect_headers(&headers(&request["headers"]));
    let headers = redactor.protect_headers(&headers(&result["headers"]));
    let url = redactor.protect_url(request["url"].as_str().unwrap_or_default());
    if let Some(post) = request["postData"].as_str() {
        let _ = body(&mut redactor, post, mime_type(&request_headers));
    }
    let safe = result["body"].as_str().and_then(|raw| body(&mut redactor, raw, mime_type(&headers)));
    let flags = result["mendelFlags"].as_str().and_then(|raw| body(&mut redactor, raw, Some("application/json")));
    result.as_object_mut().expect("a routed response is an object").remove("request");
    result["body"] = safe.map(Value::String).unwrap_or_default();
    result["mendelFlags"] = flags.map(Value::String).unwrap_or_default();
    result["url"] = Value::String(redactor.redact_text(&url));
    result["statusText"] = Value::String(redactor.redact_text(result["statusText"].as_str().unwrap_or_default()));
    result["headers"] = header_map(headers, &redactor);
    result
}
