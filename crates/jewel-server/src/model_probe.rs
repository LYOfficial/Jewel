// SPDX-License-Identifier: GPL-3.0-or-later
//! A single fixed, bounded tool-call challenge. Never execute the returned call
//! or relay model text, upstream headers or provider errors to the browser.
use super::*;
use serde_json::Value;

const LIMIT: u32 = 256;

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

async fn check(request: reqwest::RequestBuilder, anthropic: bool) -> Result<Value, reqwest::Error> {
    let mut response = request.send().await?;
    if !response.status().is_success() {
        return Ok(json!({"result":"rejected","status":response.status().as_u16()}));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 128 * 1024 {
            return Ok(json!({"result":"oversized"}));
        }
        bytes.extend_from_slice(&chunk);
    }
    let reply = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let usage = model_wire::usage(&reply)
        .map(|(input, output)| json!({"input_tokens":input,"output_tokens":output}));
    Ok(json!({"result":verdict(&reply,anthropic),"usage":usage}))
}

pub(super) async fn probe(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, Response> {
    let actor = superadmin_id(&store, &headers).await?;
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
    let challenge = ModelChatRequest {
        run_id: String::new(),
        gateway_token: String::new(),
        stream: false,
        max_tokens: Some(LIMIT),
        messages: vec![
            json!({"role":"user","content":"Call jewel_ping once with value ready. Do not reply with text."}),
        ],
        tools: vec![
            json!({"type":"function","function":{"name":"jewel_ping","description":"Return a connectivity check.","parameters":{"type":"object","properties":{"value":{"type":"string","enum":["ready"]}},"required":["value"],"additionalProperties":false}}}),
        ],
    };
    let body = model_wire::provider_body(&profile.model, &challenge, LIMIT, anthropic)
        .map_err(|s| store_error(StoreError::InvalidValue(s.into())))?;
    let request = model_wire::outbound(&profile, &key, &body)
        .map_err(|_| StatusCode::BAD_GATEWAY.into_response())?;
    if !store
        .acquire_scheduler_lease(
            &format!("model-probe:{id}"),
            &uuid::Uuid::now_v7().to_string(),
            30,
        )
        .await
        .map_err(store_error)?
    {
        return Err(StatusCode::TOO_MANY_REQUESTS.into_response());
    }
    // Recheck after waiting for the probe lease, immediately before admission.
    if profile.scope.starts_with("personal:") {
        store.active_model_profile(&id).await.map_err(store_error)?;
    }
    let start = std::time::Instant::now();
    let mut report = match timeout(Duration::from_secs(30), check(request, anthropic)).await {
        Ok(Ok(report)) => report,
        Ok(Err(_)) => json!({"result":"unavailable"}),
        Err(_) => json!({"result":"timeout"}),
    };
    report["elapsed_ms"] = json!(start.elapsed().as_millis());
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
