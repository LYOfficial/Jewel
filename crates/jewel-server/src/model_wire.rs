// SPDX-License-Identifier: GPL-3.0-or-later
use super::{api_error, metrics, store_error, ModelChatRequest};
use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use jewel_gateway::ModelProtocol;
use jewel_store::{ModelProfileRecord, Store, StoreError};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_stream::{wrappers::ReceiverStream, StreamExt};

fn client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(std::time::Duration::from_secs(120))
        .build()
}

fn base(profile: &jewel_store::ModelProfileRecord) -> &str {
    profile
        .base_url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/v1")
}

pub(super) fn valid_responses_base(raw: &str) -> bool {
    let raw = raw.trim();
    !raw.contains(['\\', '\r', '\n', '\t'])
        && reqwest::Url::parse(raw).is_ok_and(|url| {
            (url.scheme() == "https"
                || (url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && !url.path().trim_end_matches('/').ends_with("/v1/v1")
        })
}

// Older releases accepted arbitrary protocol labels when registering profiles.
// Only an explicit new registration can opt in to sending data to Responses.
pub(super) async fn protocol(
    store: &Store,
    profile: &ModelProfileRecord,
) -> Result<ModelProtocol, StoreError> {
    let invalid = || StoreError::InvalidValue("unsupported model protocol".into());
    let protocol = ModelProtocol::from_profile(&profile.protocol).ok_or_else(invalid)?;
    if protocol == ModelProtocol::OpenAiResponses
        && (!valid_responses_base(&profile.base_url)
            || !store.responses_enabled(&profile.id).await?)
    {
        return Err(invalid());
    }
    Ok(protocol)
}

fn authenticate(
    mut request: reqwest::RequestBuilder,
    key: &str,
    anthropic: bool,
) -> reqwest::RequestBuilder {
    if anthropic {
        if !key.is_empty() {
            request = request.header("x-api-key", key);
        }
        request = request.header("anthropic-version", "2023-06-01");
    } else if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    request
}

pub(super) fn outbound(
    profile: &jewel_store::ModelProfileRecord,
    protocol: ModelProtocol,
    key: &str,
    body: &Value,
) -> Result<reqwest::RequestBuilder, reqwest::Error> {
    let route = match protocol {
        ModelProtocol::AnthropicCompatible => "messages",
        ModelProtocol::OpenAiCompatible => "chat/completions",
        ModelProtocol::OpenAiResponses => "responses",
    };
    let request = client()?
        .post(format!("{}/v1/{route}", base(profile)))
        .json(body);
    Ok(authenticate(
        request,
        key,
        protocol == ModelProtocol::AnthropicCompatible,
    ))
}

// Resolve just the configured model, never enumerate other models. A model
// such as "org/name" must occupy a single encoded path segment.
pub(super) fn model_metadata(
    profile: &jewel_store::ModelProfileRecord,
    key: &str,
) -> Option<reqwest::RequestBuilder> {
    let mut url = reqwest::Url::parse(base(profile)).ok()?;
    if !matches!(url.scheme(), "https" | "http")
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || matches!(profile.model.as_str(), "" | "." | "..")
        || profile.model.len() > 512
        || profile.model.chars().any(char::is_control)
    {
        return None;
    }
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["v1", "models", &profile.model]);
    Some(authenticate(
        client().ok()?.get(url),
        key,
        profile.protocol == "anthropic",
    ))
}

// Only retry explicit capacity rejections or failures before a connection
// existed. A lost response to a POST is not evidence that it was rejected.
fn retry_delay(attempt: u8, headers: &HeaderMap) -> Option<Duration> {
    let base = match attempt {
        0 => 250,
        1 => 500,
        _ => return None,
    };
    let mut delay = Duration::from_millis(base + u64::from(rand::random::<u8>()) / 2);
    let mut values = headers.get_all(header::RETRY_AFTER).iter();
    if let Some(value) = values.next() {
        let raw = value.to_str().ok()?;
        if values.next().is_some() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let seconds = raw.parse::<u64>().ok()?;
        if seconds > 5 {
            return None;
        }
        delay = delay.max(Duration::from_secs(seconds));
    }
    Some(delay)
}

pub(super) async fn send(
    store: &Store,
    profile: &jewel_store::ModelProfileRecord,
    protocol: ModelProtocol,
    key: &str,
    body: &Value,
    token: &str,
    chat: &ModelChatRequest,
) -> Result<(reqwest::Response, String), Response> {
    let max_tokens = chat.output_limit();
    let deadline = Instant::now() + Duration::from_secs(120);
    let input_bytes = body.to_string().len() as i64;
    let mut attempt = 0;
    loop {
        let request = outbound(profile, protocol, key, body)
            .map_err(|_| StatusCode::BAD_GATEWAY.into_response())?;
        let usage_id = store
            .reserve_gateway_request(
                token,
                &chat.run_id,
                &profile.id,
                input_bytes,
                i64::from(max_tokens),
            )
            .await
            .map_err(|error| {
                let status = match error {
                    StoreError::Conflict | StoreError::GatewayBudgetExceeded => {
                        StatusCode::TOO_MANY_REQUESTS
                    }
                    StoreError::NotFound => StatusCode::UNAUTHORIZED,
                    _ => return store_error(error),
                };
                api_error::response(status, &error.to_string())
            })?;
        let start = Instant::now();
        if start >= deadline {
            store
                .settle_gateway_usage(&usage_id, 0, 0)
                .await
                .map_err(store_error)?;
            return Err(gateway_timeout());
        }
        let result = request.timeout(deadline - start).send().await;
        metrics::observe_gateway(start.elapsed(), attempt > 0);
        let (status, message, delay) = match result {
            Ok(response) if response.status().is_success() => return Ok((response, usage_id)),
            Ok(response) => {
                let status = match response.status() {
                    s if s.is_client_error() || s.is_server_error() => s,
                    _ => StatusCode::BAD_GATEWAY,
                };
                let delay = match status.as_u16() {
                    429 | 503 | 529 => retry_delay(attempt, response.headers()),
                    _ => None,
                };
                (status, "model provider rejected request", delay)
            }
            Err(error) if error.is_timeout() => return Err(gateway_timeout()),
            Err(error) if error.is_connect() => (
                StatusCode::BAD_GATEWAY,
                "model provider unavailable",
                retry_delay(attempt, &HeaderMap::new()),
            ),
            Err(_) => {
                return Err(api_error::response(
                    StatusCode::BAD_GATEWAY,
                    "model provider unavailable",
                ))
            }
        };
        // Retain the attempt for RPM and audit totals. Never hold the write
        // transaction across a backoff, and recheck all limits after it.
        store
            .settle_gateway_usage(&usage_id, 0, 0)
            .await
            .map_err(store_error)?;
        let Some(delay) = delay.filter(|d| Instant::now() + *d < deadline) else {
            return Err(api_error::response(status, message));
        };
        tokio::time::sleep(delay).await;
        attempt += 1;
    }
}

fn gateway_timeout() -> Response {
    api_error::response(StatusCode::GATEWAY_TIMEOUT, "model gateway timeout")
}

pub(super) fn provider_body(
    model: &str,
    request: &ModelChatRequest,
    max_tokens: u32,
    protocol: ModelProtocol,
) -> Result<Value, &'static str> {
    if protocol == ModelProtocol::OpenAiResponses {
        return super::responses::body(model, request, max_tokens);
    }
    let mut body = json!({"model":model, "max_tokens":max_tokens, "stream":request.stream});
    if protocol == ModelProtocol::OpenAiCompatible {
        body["messages"] = json!(request.messages);
        if !request.tools.is_empty() {
            body["tools"] = json!(request.tools);
        }
        if request.stream {
            body["stream_options"] = json!({"include_usage":true});
        }
        return Ok(body);
    }
    let mut messages = Vec::new();
    let mut system = Vec::new();
    for msg in &request.messages {
        match msg["role"].as_str() {
            Some("system") => system.push(msg["content"].as_str().ok_or("invalid system message")?),
            Some("tool") => messages.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":msg["tool_call_id"],"content":msg["content"]}]})),
            Some("assistant") if msg["tool_calls"].is_array() => {
                let mut blocks = Vec::new();
                if let Some(text) = msg["content"].as_str().filter(|text| !text.is_empty()) {
                    blocks.push(json!({"type":"text", "text":text}));
                }
                for call in msg["tool_calls"].as_array().ok_or("invalid calls")? {
                    let function = &call["function"];
                    let input: Value = serde_json::from_str(function["arguments"].as_str().ok_or("invalid arguments")?).map_err(|_| "invalid arguments")?;
                    if !input.is_object() {return Err("expected tool argument object");}
                    blocks.push(json!({"type":"tool_use","id":call["id"],"name":function["name"],"input":input}));
                }
                messages.push(json!({"role":"assistant", "content":blocks}));
            }
            Some("user" | "assistant") => messages.push(msg.clone()),
            _ => return Err("invalid message role"),
        }
    }
    if !system.is_empty() {
        body["system"] = json!(system.join("\n"));
    }
    body["messages"] = Value::Array(messages);
    if !request.tools.is_empty() {
        let mut tools = Vec::new();
        for tool in &request.tools {
            if tool["input_schema"].is_object() {
                tools.push(tool.clone());
                continue;
            }
            let f = &tool["function"];
            if !f["parameters"].is_object() || !f["name"].is_string() {
                return Err("invalid tool schema");
            }
            tools.push(json!({"name":f["name"], "description":f["description"].as_str().unwrap_or_default(), "input_schema":f["parameters"]}));
        }
        body["tools"] = Value::Array(tools);
    }
    Ok(body)
}

pub(super) fn reply(
    protocol: ModelProtocol,
    value: Value,
    request: &ModelChatRequest,
) -> Option<Value> {
    match protocol {
        ModelProtocol::OpenAiResponses => super::responses::normalize(&value, request),
        _ => Some(value),
    }
}

fn count(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
}

pub(super) fn is_event_stream(headers: &HeaderMap) -> bool {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    types.next().and_then(|v| v.to_str().ok()).is_some_and(|s| {
        s.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("text/event-stream")
    }) && types.next().is_none()
}

pub(super) fn parse_object(bytes: &[u8], protocol: ModelProtocol) -> Option<Value> {
    match protocol {
        ModelProtocol::OpenAiResponses => super::responses::unique::object(bytes),
        _ => serde_json::from_slice(bytes).ok().filter(Value::is_object),
    }
}

/// Bound buffered replies even when the provider omits Content-Length.
pub(super) async fn chat_json(
    mut response: reqwest::Response,
    protocol: ModelProtocol,
) -> Option<Value> {
    const LIMIT: usize = 4 * 1024 * 1024;
    if response.content_length().is_some_and(|n| n > LIMIT as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > LIMIT - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    parse_object(&bytes, protocol)
}

pub(super) fn usage(value: &Value) -> Option<(u32, u32)> {
    let u = &value["usage"];
    Some((
        count(&u["prompt_tokens"]).or_else(|| count(&u["input_tokens"]))?,
        count(&u["completion_tokens"]).or_else(|| count(&u["output_tokens"]))?,
    ))
}

#[derive(Default)]
struct StreamUsage {
    line: Vec<u8>,
    input: Option<u32>,
    final_usage: Option<(u32, u32)>,
}

impl StreamUsage {
    fn push(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            // Keep memory bounded even when a provider sends a very long event.
            if self.line.len() < 65536 {
                self.line
                    .extend_from_slice(&part[..part.len().min(65536 - self.line.len())]);
            }
            if !part.ends_with(b"\n") {
                continue;
            }
            if let Some(value) = self
                .line
                .strip_prefix(b"data:")
                .and_then(|data| serde_json::from_slice::<Value>(data).ok())
            {
                match value["type"].as_str() {
                    Some("message_start") => {
                        self.input = count(&value["message"]["usage"]["input_tokens"])
                    }
                    Some("message_delta") => {
                        self.final_usage = self.input.zip(count(&value["usage"]["output_tokens"]))
                    }
                    _ => {
                        if let Some(actual) = usage(&value) {
                            self.final_usage = Some(actual);
                        }
                    }
                }
            }
            self.line.clear();
        }
    }
}

pub(super) fn relay_stream(response: reqwest::Response, store: Store, usage_id: String) -> Body {
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut meter = StreamUsage::default();
        while let Some(chunk) = stream.next().await {
            if let Ok(bytes) = &chunk {
                meter.push(bytes);
            }
            if tx.send(chunk).await.is_err() {
                break;
            }
        }
        meter.push(b"\n");
        if let Some((input, output)) = meter.final_usage {
            if let Err(error) = store.settle_gateway_usage(&usage_id, input, output).await {
                tracing::error!(%usage_id, %error, "gateway stream usage settlement failed");
            }
        }
    });
    Body::from_stream(ReceiverStream::new(rx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_url_requires_tls_outside_loopback_and_a_clean_prefix() {
        for url in [
            "http://localhost:3000",
            "https://example.com/api/v1/",
            "http://127.0.0.1:4000/prefix",
            "http://[::1]:3000",
        ] {
            assert!(valid_responses_base(url));
        }
        for url in [
            "http://example.com",
            "https://key@host/",
            "https://host/v1?test",
            "https://host/#x",
            "file:///tmp",
            "https://host/v1/v1/",
            "https://ho\nst",
        ] {
            assert!(!valid_responses_base(url));
        }
    }

    #[test]
    fn fragmented_sse_usage_supports_both_protocols() {
        for event in ["data: {\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":7}}\r\n\r\ndata: [DONE]\r\n", "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n"] {
            let mut meter = StreamUsage::default();
            for chunk in event.as_bytes().chunks(3) {meter.push(chunk);}
            assert_eq!(meter.final_usage,Some((12,7)));
        }
    }
}
