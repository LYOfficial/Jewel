// SPDX-License-Identifier: GPL-3.0-or-later
use super::ModelChatRequest;
use axum::body::Body;
use jewel_store::Store;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_stream::{wrappers::ReceiverStream, StreamExt};

pub(super) fn outbound(
    profile: &jewel_store::ModelProfileRecord,
    key: &str,
    body: &Value,
) -> Result<reqwest::RequestBuilder, reqwest::Error> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let base = profile
        .base_url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/v1");
    let anthropic = profile.protocol == "anthropic";
    let route = if anthropic {
        "messages"
    } else {
        "chat/completions"
    };
    let mut request = client.post(format!("{base}/v1/{route}")).json(body);
    if anthropic {
        if !key.is_empty() {
            request = request.header("x-api-key", key);
        }
        request = request.header("anthropic-version", "2023-06-01");
    } else if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    Ok(request)
}

pub(super) fn provider_body(
    model: &str,
    request: &ModelChatRequest,
    max_tokens: u32,
    anthropic: bool,
) -> Result<Value, &'static str> {
    let mut body = json!({"model":model, "max_tokens":max_tokens, "stream":request.stream});
    if !anthropic {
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

fn count(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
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
    fn fragmented_sse_usage_supports_both_protocols() {
        for event in ["data: {\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":7}}\r\n\r\ndata: [DONE]\r\n", "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n"] {
            let mut meter = StreamUsage::default();
            for chunk in event.as_bytes().chunks(3) {meter.push(chunk);}
            assert_eq!(meter.final_usage,Some((12,7)));
        }
    }
}
