// SPDX-License-Identifier: GPL-3.0-or-later
//! One bounded, server-generated challenge. Never execute the returned call
//! or relay model text, upstream headers or provider errors to the browser.
use super::*;
use jewel_gateway::ModelProtocol;
use serde_json::Value;
mod responses_stream;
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
    Reasoning,
    Context,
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
    /// Advertised by this exact model. A maximum input is not a total window.
    #[serde(skip_serializing_if = "Option::is_none")]
    limits: Option<ContextLimits>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ContextLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    context_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_tokens: Option<u32>,
}

fn context_limits(reply: &Value, model: &str) -> Option<ContextLimits> {
    if reply["id"] != model || !reply["error"].is_null() {
        return None;
    }
    let mut context_tokens = None;
    for key in ["context_length", "context_window", "max_model_len"] {
        if let Some(value) = reply.get(key) {
            let n = u32::try_from(value.as_u64()?).ok()?;
            if n == 0 || context_tokens.is_some_and(|existing| existing != n) {
                return None;
            }
            context_tokens = Some(n);
        }
    }
    let input_tokens = match reply.get("max_input_tokens") {
        Some(value) => Some(u32::try_from(value.as_u64()?).ok()?),
        None => None,
    };
    if (context_tokens.is_none() && input_tokens.is_none())
        || input_tokens == Some(0)
        || matches!((input_tokens, context_tokens), (Some(input), Some(total)) if input > total)
    {
        return None;
    }
    Some(ContextLimits {
        context_tokens,
        input_tokens,
    })
}

// Only inspect the presence of a separate provider field. Neither the
// intermediate content nor a signature belongs in the report or audit log.
fn reasoning(reply: &Value, anthropic: bool) -> bool {
    let present = |s: &Value| s.as_str().is_some_and(|s| !s.trim().is_empty());
    if anthropic {
        let Some([thinking, text]) = reply["content"].as_array().map(Vec::as_slice) else {
            return false;
        };
        reply["stop_reason"] == "end_turn"
            && thinking["type"] == "thinking"
            && present(&thinking["thinking"])
            && text["type"] == "text"
            && text["text"].as_str().is_some_and(|s| s.trim() == "391")
    } else {
        let Some([choice]) = reply["choices"].as_array().map(Vec::as_slice) else {
            return false;
        };
        let msg = &choice["message"];
        choice["finish_reason"] == "stop"
            && msg["refusal"].is_null()
            && msg["tool_calls"].is_null()
            && present(&msg["reasoning_content"])
            && msg["content"].as_str().is_some_and(|s| s.trim() == "391")
    }
}

fn tool(values: &[&str]) -> Value {
    json!({"type":"function","function":{"name":"jewel_ping","description":"Return a connectivity check.",
        "parameters":{"type":"object","properties":{"value":{"type":"string","enum":values}},
        "required":["value"],"additionalProperties":false}}})
}

// The answer exists only in the pixels, never in the textual instructions.
fn vision(protocol: ModelProtocol) -> Result<(Value, String), png::EncodingError> {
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
    let prompt = "Name the six vertical color bands from left to right. Use black, blue, green, red, white and yellow once each. Reply only with the six words separated by spaces.";
    let image = match protocol {
        ModelProtocol::OpenAiResponses => {
            return Ok((
                json!([{"type":"input_image","image_url":format!("data:image/png;base64,{data}")},
                       {"type":"input_text","text":prompt}]),
                answer,
            ));
        }
        ModelProtocol::AnthropicCompatible => {
            json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":data}})
        }
        ModelProtocol::OpenAiCompatible => {
            json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{data}")}})
        }
    };
    Ok((json!([image,{"type":"text","text":prompt}]), answer))
}

fn challenge(
    capability: Capability,
    protocol: ModelProtocol,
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
        Capability::Reasoning => json!("What is 17 times 23? Reply only with the decimal integer."),
        Capability::Context => unreachable!("metadata probes do not generate messages"),
        Capability::Vision => {
            let (content, expected) = vision(protocol)?;
            answer = expected;
            content
        }
    };
    Ok((
        ModelChatRequest {
            extensions: Default::default(),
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

fn tool_calls<const N: usize>(reply: &Value, anthropic: bool, expected: [&str; N]) -> Option<()> {
    let calls = if anthropic {
        if reply["stop_reason"] != "tool_use" {
            return None;
        }
        &reply["content"]
    } else {
        let [choice] = reply["choices"].as_array()?.as_slice() else {
            return None;
        };
        if choice["finish_reason"] != "tool_calls" || !choice["message"]["refusal"].is_null() {
            return None;
        }
        &choice["message"]["tool_calls"]
    };
    let mut ids = [None; N];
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
        if name != "jewel_ping" || id.is_empty() || ids.contains(&Some(id)) {
            return None;
        }
        let index = expected
            .iter()
            .position(|value| args == json!({"value":value}))?;
        if ids[index].replace(id).is_some() {
            return None;
        }
    }
    ids.iter().all(Option::is_some).then_some(())
}

fn parallel(reply: &Value, anthropic: bool) -> bool {
    tool_calls(reply, anthropic, ["left", "right"]).is_some()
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
        let Some([choice]) = reply["choices"].as_array().map(Vec::as_slice) else {
            return false;
        };
        if choice["finish_reason"] != "stop"
            || !choice["message"]["refusal"].is_null()
            || !choice["message"]["tool_calls"].is_null()
        {
            return false;
        }
        &choice["message"]["content"]
    };
    text.as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(expected))
}

fn verdict(reply: &Value, anthropic: bool) -> &'static str {
    if tool_calls(reply, anthropic, ["ready"]).is_some() {
        return "tool_call";
    }
    if anthropic {
        let Some(blocks) = reply["content"].as_array() else {
            return "invalid_response";
        };
        if reply["stop_reason"] == "max_tokens" {
            return "truncated";
        }
        if reply["stop_reason"] == "end_turn"
            && !blocks.iter().any(|b| b["type"] == "tool_use")
            && blocks.iter().any(|b| {
                b["type"] == "text" && b["text"].as_str().is_some_and(|s| !s.trim().is_empty())
            })
        {
            return "text_only";
        }
    } else {
        let Some([choice]) = reply["choices"].as_array().map(Vec::as_slice) else {
            return "invalid_response";
        };
        if choice["finish_reason"] == "length" {
            return "truncated";
        }
        let msg = &choice["message"];
        if choice["finish_reason"] == "stop"
            && msg["refusal"].is_null()
            && msg["tool_calls"].is_null()
            && msg["content"]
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
    protocol: ModelProtocol,
    challenge: Option<&ModelChatRequest>,
    capability: Capability,
    answer: &str,
    model: &str,
) -> Result<ProbeReport, reqwest::Error> {
    let anthropic = protocol == ModelProtocol::AnthropicCompatible;
    let mut report = ProbeReport {
        capability,
        result: "invalid_response",
        elapsed_ms: 0,
        status: None,
        usage: None,
        limits: None,
    };
    let mut response = request.send().await?;
    if !response.status().is_success() {
        report.result = "rejected";
        report.status = Some(response.status().as_u16());
        return Ok(report);
    }
    let streaming = matches!(capability, Capability::Streaming);
    if streaming && !model_wire::is_event_stream(response.headers()) {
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
        let verdict = match protocol {
            ModelProtocol::OpenAiResponses => responses_stream::inspect(&bytes),
            _ => stream::inspect(&bytes, anthropic),
        };
        if let Some((result, usage)) = verdict {
            report.result = result;
            report.usage = usage;
        }
    } else {
        let Some(reply) = model_wire::parse_object(&bytes, protocol) else {
            return Ok(report);
        };
        if matches!(capability, Capability::Context) {
            report.limits = context_limits(&reply, model);
            if report.limits.is_some() {
                report.result = "context";
            }
            return Ok(report);
        }
        let Some(reply) = challenge.and_then(|input| model_wire::reply(protocol, reply, input))
        else {
            return Ok(report);
        };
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
            Capability::Parallel if parallel(&reply, anthropic) => "parallel",
            Capability::Vision if image_answer(&reply, anthropic, answer) => "vision",
            Capability::Reasoning if reasoning(&reply, anthropic) => "reasoning",
            _ => "invalid_response",
        };
    }
    Ok(report)
}

/// Send one fixed challenge or read the model's advertised limits. Shared 30-second cooldown.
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
    let protocol = model_wire::protocol(&store, &profile)
        .await
        .map_err(store_error)?;
    if protocol == ModelProtocol::OpenAiResponses
        && !matches!(
            capability,
            Capability::Tools | Capability::Streaming | Capability::Vision | Capability::Context
        )
    {
        return Err(store_error(StoreError::InvalidValue(
            "unsupported model probe".into(),
        )));
    }
    let key = model_key(&store, &id).await.map_err(store_error)?;
    let (request, answer, input) = if matches!(capability, Capability::Context) {
        let request = model_wire::model_metadata(&profile, &key)
            .ok_or_else(|| store_error(StoreError::InvalidValue("model metadata URL".into())))?;
        (request, String::new(), None)
    } else {
        let (challenge, answer) = challenge(capability, protocol)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
        // Only fixed, server-generated probes may use Responses SSE or image input.
        // Agent requests still use the non-streaming text/tool validator.
        let body = if protocol == ModelProtocol::OpenAiResponses
            && matches!(capability, Capability::Streaming | Capability::Vision)
        {
            json!({"model":profile.model,"input":challenge.messages,"max_output_tokens":LIMIT,
                "store":false,"stream":challenge.stream,"parallel_tool_calls":false})
        } else {
            model_wire::provider_body(&profile.model, &challenge, LIMIT, protocol)
                .map_err(|s| store_error(StoreError::InvalidValue(s.into())))?
        };
        let request = model_wire::outbound(&profile, protocol, &key, &body)
            .map_err(|_| StatusCode::BAD_GATEWAY.into_response())?;
        (request, answer, Some(challenge))
    };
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
        check(
            request,
            protocol,
            input.as_ref(),
            capability,
            &answer,
            &profile.model,
        ),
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
            limits: None,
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
    fn responses_streaming_challenge_stays_outside_the_agent_gateway() {
        let protocol = ModelProtocol::OpenAiResponses;
        let (request, _) = challenge(Capability::Streaming, protocol).unwrap();
        assert!(request.stream && request.tools.is_empty());
        assert_eq!(request.max_tokens, Some(256));
        assert_eq!(
            request.messages,
            [json!({"role":"user","content":"Reply with only the word ready."})]
        );
        assert!(model_wire::provider_body("m", &request, LIMIT, protocol).is_err());
    }

    #[test]
    fn responses_image_is_exclusive_to_the_generated_probe() {
        let protocol = ModelProtocol::OpenAiResponses;
        let (request, answer) = challenge(Capability::Vision, protocol).unwrap();
        let parts = &request.messages[0]["content"];
        assert_eq!(parts[0]["type"], "input_image");
        assert!(parts[0]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,iVBOR"));
        assert_eq!(parts[1]["type"], "input_text");
        assert!(model_wire::provider_body("m", &request, LIMIT, protocol).is_err());
        let response = json!({"object":"response","status":"completed","output":[{
            "type":"message","role":"assistant","status":"completed",
            "content":[{"type":"output_text","text":answer}]}]});
        let accepted = |raw| {
            model_wire::reply(protocol, raw, &request)
                .is_some_and(|reply| image_answer(&reply, false, &answer))
        };
        assert!(accepted(response.clone()));
        let mut partial = response.clone();
        partial["status"] = json!("incomplete");
        partial["incomplete_details"] = json!({"reason":"max_output_tokens"});
        assert!(!accepted(partial));
        for extra in [
            json!({"type":"refusal","refusal":"no"}),
            json!({"type":"output_text","text":" extra"}),
        ] {
            let mut mixed = response.clone();
            mixed["output"][0]["content"]
                .as_array_mut()
                .unwrap()
                .push(extra);
            assert!(!accepted(mixed));
        }
    }

    #[test]
    fn limits_require_an_exact_model_and_unambiguous_positive_integers() {
        for value in [
            json!({"id":"other","context_length":32000}),
            json!({"id":"m","max_output_tokens":1000}),
            json!({"id":"m","context_window":"8192"}),
            json!({"id":"m","context_length":0}),
            json!({"id":"m","max_input_tokens":4294967296_u64}),
            json!({"id":"m","max_input_tokens":8192,"context_length":4096}),
            json!({"id":"m","context_window":8192,"max_model_len":4096}),
            json!({"id":"m","context_window":8192,"error":"rejected"}),
        ] {
            assert!(context_limits(&value, "m").is_none());
        }
        let limits = context_limits(
            &json!({"id":"m","context_length":8192,"max_model_len":8192,
            "max_input_tokens":8000,"private":"hidden"}),
            "m",
        )
        .unwrap();
        assert_eq!(
            json!(limits),
            json!({"context_tokens":8192,"input_tokens":8000})
        );
    }

    #[test]
    fn reasoning_requires_separate_content_and_a_completed_correct_answer() {
        let mut reply = json!({"choices":[{"finish_reason":"stop","message":{"content":"391"}}]});
        assert!(!reasoning(&reply, false));
        reply["choices"][0]["message"]["reasoning_content"] = json!("field");
        assert!(reasoning(&reply, false));
        reply["choices"][0]["message"]["refusal"] = json!("refused");
        assert!(!reasoning(&reply, false));
        let mut reply = json!({"stop_reason":"end_turn","content":[{"type":"thinking","thinking":"field"},
            {"type":"text","text":"391"}]});
        assert!(reasoning(&reply, true));
        reply["content"][1]["text"] = json!("wrong");
        assert!(!reasoning(&reply, true));
        reply["content"][1]["text"] = json!("391");
        reply["content"][0]["type"] = json!("redacted_thinking");
        assert!(!reasoning(&reply, true));
    }

    #[test]
    fn parallel_requires_completed_function_calls() {
        let calls = ["left", "right"].map(|value| {
            json!({"id":value,"type":"function",
            "function":{"name":"jewel_ping","arguments":json!({"value":value}).to_string()}})
        });
        let mut reply = json!({"choices":[{"message":{"tool_calls":calls}}]});
        assert!(!parallel(&reply, false));
        reply["choices"][0]["finish_reason"] = json!("tool_calls");
        assert!(parallel(&reply, false));
        reply["choices"][0]["message"]["tool_calls"][1]["type"] = json!("custom");
        assert!(!parallel(&reply, false));
        let blocks = ["left", "right"].map(|value| {
            json!({"id":value,"type":"tool_use",
            "name":"jewel_ping","input":{"value":value}})
        });
        let mut reply = json!({"content":blocks,"stop_reason":"refusal"});
        assert!(!parallel(&reply, true));
        reply["stop_reason"] = json!("tool_use");
        assert!(parallel(&reply, true));
    }

    #[test]
    fn require_structured_non_truncated_arguments() {
        let mut reply = json!({"choices":[{"message":{"tool_calls":[{"id":"1","function":{"name":"jewel_ping","arguments":"{\"value\":\"ready\"}"}}]}}]});
        assert_eq!(verdict(&reply, false), "invalid_response");
        reply["choices"][0]["finish_reason"] = json!("tool_calls");
        assert_eq!(verdict(&reply, false), "invalid_response");
        reply["choices"][0]["message"]["tool_calls"][0]["type"] = json!("function");
        assert_eq!(verdict(&reply, false), "tool_call");
        reply["choices"][0]["message"]["tool_calls"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"function","id":"2"}));
        assert_eq!(verdict(&reply, false), "invalid_response");
        reply["choices"][0]["finish_reason"] = json!("length");
        assert_eq!(verdict(&reply, false), "truncated");
        assert_eq!(
            verdict(
                &json!({"stop_reason":"tool_use","content":[{"type":"tool_use","id":"1","name":"jewel_ping","input":{"value":"wrong"}}]}),
                true
            ),
            "invalid_response"
        );
        assert_eq!(
            verdict(
                &json!({"stop_reason":"end_turn","content":[{"type":"text","text":"ready"}]}),
                true
            ),
            "text_only"
        );
    }
}
