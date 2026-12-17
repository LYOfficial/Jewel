// SPDX-License-Identifier: GPL-3.0-or-later
//! One bounded, server-generated challenge. Never execute the returned call
//! or relay model text, upstream headers or provider errors to the browser.
use super::*;
use serde_json::Value;
mod stream;

const LIMIT: u32 = 256;

#[derive(Default, Copy, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum Capability {
    #[default]
    Tools,
    Streaming,
    Vision,
    Parallel,
}

#[derive(Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeOptions {
    #[serde(default)]
    capability: Capability,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ProbeUsage {
    input_tokens: u32,
    output_tokens: u32,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ProbeReport {
    capability: Capability,
    result: &'static str,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    usage: Option<ProbeUsage>,
}

fn tool(values: &[&str]) -> Value {
    json!({"type":"function","function":{"name":"jewel_ping","description":"Return a connectivity check.",
        "parameters":{"type":"object","properties":{"value":{"type":"string","enum":values}},
        "required":["value"],"additionalProperties":false}}})
}

// The answer exists only in the pixels, never in the textual instructions.
fn vision(anthropic: bool) -> Result<(Value, String), png::EncodingError> {
    use rand::seq::SliceRandom;
    let mut colors = [
        ("red", [255, 0, 0]),
        ("green", [0, 180, 0]),
        ("blue", [0, 0, 255]),
        ("yellow", [255, 255, 0]),
        ("black", [0, 0, 0]),
        ("white", [255, 255, 255]),
    ];
    colors.shuffle(&mut rand::rng());
    let answer = colors.map(|(name, _)| name).join(" ");
    let mut row = Vec::with_capacity(384 * 3);
    for (_, rgb) in colors {
        row.extend_from_slice(&rgb.repeat(64));
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 384, 128);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&row.repeat(128))?;
    writer.finish()?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    let image = if anthropic {
        json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":data}})
    } else {
        json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{data}")}})
    };
    Ok((
        json!([image,{"type":"text","text":"Name the six vertical color bands from left to right. Use black, blue, green, red, white and yellow once each. Reply only with the six words separated by spaces."}]),
        answer,
    ))
}

fn challenge(
    capability: Capability,
    anthropic: bool,
) -> Result<(ModelChatRequest, String), png::EncodingError> {
    let mut tools = Vec::new();
    let mut answer = String::new();
    let content = match capability {
        Capability::Tools => {
            tools.push(tool(&["ready"]));
            json!("Call jewel_ping once with value ready. Do not reply with text.")
        }
        Capability::Parallel => {
            tools.push(tool(&["left", "right"]));
            json!("Call jewel_ping twice in parallel in one response: once with value left and once with value right. Do not reply with text.")
        }
        Capability::Streaming => json!("Reply with only the word ready."),
        Capability::Vision => {
            let (content, expected) = vision(anthropic)?;
            answer = expected;
            content
        }
    };
    Ok((
        ModelChatRequest {
            run_id: String::new(),
            gateway_token: String::new(),
            stream: matches!(capability, Capability::Streaming),
            max_tokens: Some(LIMIT),
            messages: vec![json!({"role":"user","content":content})],
            tools,
        },
        answer,
    ))
}

fn parallel(reply: &Value, anthropic: bool) -> Option<bool> {
    let calls = if anthropic {
        if reply["stop_reason"] != "tool_use" {
            return None;
        }
        &reply["content"]
    } else {
        if reply["choices"][0]["finish_reason"] != "tool_calls" {
            return None;
        }
        &reply["choices"][0]["message"]["tool_calls"]
    };
    let mut ids = [None, None];
    for call in calls.as_array()? {
        if anthropic && call["type"] != "tool_use" {
            continue;
        }
        let id = call["id"].as_str()?.trim();
        let (name, args) = if anthropic {
            (&call["name"], call["input"].clone())
        } else {
            if call["type"] != "function" {
                return None;
            }
            let f = &call["function"];
            (
                &f["name"],
                serde_json::from_str(f["arguments"].as_str()?).ok()?,
            )
        };
        if name != "jewel_ping" || id.is_empty() {
            return None;
        }
        let index = if args == json!({"value":"left"}) {
            0
        } else if args == json!({"value":"right"}) {
            1
        } else {
            return None;
        };
        if ids[index].replace(id).is_some() {
            return None;
        }
    }
    Some(ids[0]? != ids[1]?)
}

fn image_answer(reply: &Value, anthropic: bool, expected: &str) -> bool {
    let text = if anthropic {
        let Some([block]) = reply["content"].as_array().map(Vec::as_slice) else {
            return false;
        };
        if block["type"] != "text" || reply["stop_reason"] != "end_turn" {
            return false;
        }
        &block["text"]
    } else {
        let choice = &reply["choices"][0];
        if choice["finish_reason"] != "stop" {
            return false;
        }
        &choice["message"]["content"]
    };
    text.as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(expected))
}

fn verdict(reply: &Value, anthropic: bool) -> &'static str {
    let expected = json!({"value":"ready"});
    if anthropic {
        let Some(blocks) = reply["content"].as_array() else {
            return "invalid_response";
        };
        if reply["stop_reason"] == "max_tokens" {
            return "truncated";
        }
        if blocks.iter().any(|b| {
            b["type"] == "tool_use"
                && b["name"] == "jewel_ping"
                && b["input"] == expected
                && b["id"].as_str().is_some_and(|id| !id.is_empty())
        }) {
            return "tool_call";
        }
        if blocks.iter().any(|b| {
            b["type"] == "text" && b["text"].as_str().is_some_and(|s| !s.trim().is_empty())
        }) {
            return "text_only";
        }
    } else {
        let choice = &reply["choices"][0];
        if choice["finish_reason"] == "length" {
            return "truncated";
        }
        let msg = &choice["message"];
        let call = &msg["tool_calls"][0];
        let f = &call["function"];
        if f["name"] == "jewel_ping"
            && call["id"].as_str().is_some_and(|id| !id.is_empty())
            && f["arguments"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                == Some(expected)
        {
            return "tool_call";
        }
        if msg["content"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        {
            return "text_only";
        }
    }
    "invalid_response"
}

async fn check(
    request: reqwest::RequestBuilder,
    anthropic: bool,
    capability: Capability,
    answer: &str,
) -> Result<ProbeReport, reqwest::Error> {
    let mut report = ProbeReport {
        capability,
        result: "invalid_response",
        elapsed_ms: 0,
        status: None,
        usage: None,
    };
    let mut response = request.send().await?;
    if !response.status().is_success() {
        report.result = "rejected";
        report.status = Some(response.status().as_u16());
        return Ok(report);
    }
    let streaming = matches!(capability, Capability::Streaming);
    if streaming
        && !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            })
    {
        return Ok(report);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 128 * 1024 {
            report.result = "oversized";
            return Ok(report);
        }
        bytes.extend_from_slice(&chunk);
    }
    if streaming {
        if let Some((result, usage)) = stream::inspect(&bytes, anthropic) {
            report.result = result;
            report.usage = usage;
        }
    } else {
        let reply = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        report.usage = model_wire::usage(&reply).map(|(input_tokens, output_tokens)| ProbeUsage {
            input_tokens,
            output_tokens,
        });
        report.result = match capability {
            _ if !reply["error"].is_null() => "invalid_response",
            Capability::Tools => verdict(&reply, anthropic),
            _ if reply["stop_reason"] == "max_tokens"
                || reply["choices"][0]["finish_reason"] == "length" =>
            {
                "truncated"
            }
            Capability::Parallel if parallel(&reply, anthropic) == Some(true) => "parallel",
            Capability::Vision if image_answer(&reply, anthropic, answer) => "vision",
            _ => "invalid_response",
        };
    }
    Ok(report)
}

/// Send one server-generated challenge, subject to a shared 30-second cooldown.
#[utoipa::path(post, path = "/api/v1/models/{id}/probe", tag = "Gateway", request_body = ProbeOptions,
    responses((status = 200, body = ProbeReport), (status = 400, description = "Unsupported protocol or malformed JSON"),
        (status = 404, description = "Unknown model"), (status = 413, description = "Body exceeds 4096 bytes"),
        (status = 422, description = "Invalid probe options"), (status = 429, description = "Profile cooldown")))]
pub(super) async fn probe(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<ProbeReport>, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let capability = if body.is_empty() {
        Capability::Tools
    } else {
        Json::<ProbeOptions>::from_bytes(&body)
            .map_err(IntoResponse::into_response)?
            .0
            .capability
    };
    let profile = store.active_model_profile(&id).await.map_err(store_error)?;
    let anthropic = match profile.protocol.as_str() {
        "openai_compatible" => false,
        "anthropic" => true,
        _ => {
            return Err(store_error(StoreError::InvalidValue(
                "unsupported model protocol".into(),
            )))
        }
    };
    let key = model_key(&store, &id).await.map_err(store_error)?;
    let (challenge, answer) = challenge(capability, anthropic)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let body = model_wire::provider_body(&profile.model, &challenge, LIMIT, anthropic)
        .map_err(|s| store_error(StoreError::InvalidValue(s.into())))?;
    let request = model_wire::outbound(&profile, &key, &body)
        .map_err(|_| StatusCode::BAD_GATEWAY.into_response())?;
    let actor = store
        .admit_model_probe(session, &id)
        .await
        .map_err(|error| match error {
            StoreError::Conflict => {
                (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "30")]).into_response()
            }
            other => store_error(other),
        })?;
    let start = std::time::Instant::now();
    let mut report = match timeout(
        Duration::from_secs(30),
        check(request, anthropic, capability, &answer),
    )
    .await
    {
        Ok(Ok(report)) => report,
        failure => ProbeReport {
            capability,
            result: if failure.is_err() {
                "timeout"
            } else {
                "unavailable"
            },
            elapsed_ms: 0,
            status: None,
            usage: None,
        },
    };
    report.elapsed_ms = start.elapsed().as_millis() as u64;
    store
        .append_audit(
            &json!({"event":"model.probed","actor":actor,"model_id":id,"report":report})
                .to_string(),
        )
        .await
        .map_err(store_error)?;
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_requires_completed_function_calls() {
        let calls = ["left", "right"].map(|value| {
            json!({"id":value,"type":"function",
            "function":{"name":"jewel_ping","arguments":json!({"value":value}).to_string()}})
        });
        let mut reply = json!({"choices":[{"message":{"tool_calls":calls}}]});
        assert_ne!(parallel(&reply, false), Some(true));
        reply["choices"][0]["finish_reason"] = json!("tool_calls");
        assert_eq!(parallel(&reply, false), Some(true));
        reply["choices"][0]["message"]["tool_calls"][1]["type"] = json!("custom");
        assert_ne!(parallel(&reply, false), Some(true));
        let blocks = ["left", "right"].map(|value| {
            json!({"id":value,"type":"tool_use",
            "name":"jewel_ping","input":{"value":value}})
        });
        let mut reply = json!({"content":blocks,"stop_reason":"refusal"});
        assert_ne!(parallel(&reply, true), Some(true));
        reply["stop_reason"] = json!("tool_use");
        assert_eq!(parallel(&reply, true), Some(true));
    }

    #[test]
    fn require_structured_non_truncated_arguments() {
        let mut reply = json!({"choices":[{"message":{"tool_calls":[{"id":"1","function":{"name":"jewel_ping","arguments":"{\"value\":\"ready\"}"}}]}}]});
        assert_eq!(verdict(&reply, false), "tool_call");
        reply["choices"][0]["finish_reason"] = json!("length");
        assert_eq!(verdict(&reply, false), "truncated");
        assert_eq!(
            verdict(
                &json!({"content":[{"type":"tool_use","id":"1","name":"jewel_ping","input":{"value":"wrong"}}]}),
                true
            ),
            "invalid_response"
        );
        assert_eq!(
            verdict(&json!({"content":[{"type":"text","text":"ready"}]}), true),
            "text_only"
        );
    }
}
