// SPDX-License-Identifier: GPL-3.0-or-later
//! Stateless Responses translation for the native agent's single-action turns.
use super::ModelChatRequest;
use serde_json::{json, Value};
use std::collections::HashSet;
pub(super) mod unique;

fn only(value: &Value, fields: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.keys().all(|key| fields.contains(&key.as_str())))
}

fn declarations(request: &ModelChatRequest) -> Option<HashSet<&str>> {
    let mut names = HashSet::new();
    for tool in &request.tools {
        let f = &tool["function"];
        let name = f["name"].as_str()?;
        if !only(tool, &["type", "function"])
            || tool["type"] != "function"
            || !only(f, &["name", "description", "parameters", "strict"])
            || name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !names.insert(name)
            || f["parameters"]["type"] != "object"
            || f.get("description").is_some_and(|v| !v.is_string())
            || f.get("strict").is_some_and(|v| !v.is_boolean())
        {
            return None;
        }
    }
    Some(names)
}

fn identifier(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || c.is_control()))
}

// Inspect the serialized argument object before a JSON map can silently
// overwrite duplicate parameters. The agent codec checks the declared schema.
fn arguments(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    unique::object(text.as_bytes())?;
    Some(text)
}

fn input(request: &ModelChatRequest, names: &HashSet<&str>) -> Option<Vec<Value>> {
    let mut items = Vec::with_capacity(request.messages.len());
    let mut ids = HashSet::new();
    let mut messages = request.messages.iter();
    while let Some(msg) = messages.next() {
        let role = msg["role"].as_str()?;
        if role == "assistant" && msg.get("tool_calls").is_some() {
            let [call] = msg["tool_calls"].as_array()?.as_slice() else {
                return None;
            };
            let id = identifier(&call["id"])?;
            let f = &call["function"];
            let name = f["name"].as_str()?;
            let args = arguments(&f["arguments"])?;
            let result = messages.next()?;
            if !only(msg, &["role", "content", "tool_calls"])
                || (!msg["content"].is_null() && msg["content"] != "")
                || !only(call, &["type", "id", "function"])
                || call["type"] != "function"
                || !only(f, &["name", "arguments"])
                || !names.contains(name)
                || !ids.insert(id)
                || !only(result, &["role", "tool_call_id", "content"])
                || result["role"] != "tool"
                || result["tool_call_id"] != id
            {
                return None;
            }
            let output = result["content"].as_str()?;
            items.push(json!({"type":"function_call","call_id":id,"name":name,"arguments":args}));
            items.push(json!({"type":"function_call_output","call_id":id,"output":output}));
        } else if matches!(role, "system" | "user" | "assistant")
            && only(msg, &["role", "content"])
            && msg["content"].is_string()
        {
            items.push(msg.clone());
        } else {
            return None;
        }
    }
    (!items.is_empty()).then_some(items)
}

pub(super) fn body(
    model: &str,
    request: &ModelChatRequest,
    max_tokens: u32,
) -> Result<Value, &'static str> {
    if request.stream {
        return Err("Responses streaming is unsupported");
    }
    if request.extensions.keys().any(|key| key != "model") {
        return Err("unsupported Responses request field");
    }
    let names = declarations(request).ok_or("invalid Responses tool declaration")?;
    let items = input(request, &names).ok_or("invalid Responses message history")?;
    let mut body = json!({"model":model,"store":false,"stream":false,
        "parallel_tool_calls":false,"max_output_tokens":max_tokens});
    body["input"] = Value::Array(items);
    if !request.tools.is_empty() {
        let tools = request
            .tools
            .iter()
            .map(|tool| {
                let mut f = tool["function"].clone();
                f["type"] = json!("function");
                f["strict"] = json!(false);
                f
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    Ok(body)
}

fn tool_call(item: &Value, request: &ModelChatRequest) -> Option<Value> {
    // Responses item IDs identify remote resources. Only call_id belongs in
    // the local conversation and in a subsequent function_call_output.
    let id = identifier(&item["call_id"])?;
    let name = item["name"].as_str()?;
    if item["status"] != "completed"
        || !item["namespace"].is_null()
        || !only(
            item,
            &[
                "type",
                "id",
                "status",
                "name",
                "arguments",
                "call_id",
                "namespace",
                "error",
            ],
        )
        || !declarations(request)?.contains(name)
        || request.messages.iter().any(|msg| msg["tool_call_id"] == id)
    {
        return None;
    }
    let args = arguments(&item["arguments"])?;
    Some(json!({"type":"function","id":id,"function":{"name":name,"arguments":args}}))
}

fn completed(output: &[Value], request: &ModelChatRequest) -> Option<(&'static str, Value)> {
    let mut ids = HashSet::new();
    let mut text = String::new();
    let mut message = false;
    let mut call = None;
    let mut refused = false;
    for item in output {
        if let Some(id) = item.get("id") {
            if !ids.insert(identifier(id)?) {
                return None;
            }
        }
        if !item["error"].is_null() || item.get("status").is_some_and(|s| s != "completed") {
            return None;
        }
        match item["type"].as_str()? {
            // Never replay reasoning, summaries, signatures or encrypted content.
            "reasoning" => continue,
            "message"
                if !message && item["role"] == "assistant" && item["status"] == "completed" =>
            {
                if !item["tool_calls"].is_null() || !item["refusal"].is_null() {
                    return None;
                }
                message = true;
                for block in item["content"].as_array()? {
                    if !block["error"].is_null() {
                        return None;
                    }
                    match block["type"].as_str()? {
                        "output_text" if block["refusal"].is_null() => {
                            text.push_str(block["text"].as_str()?)
                        }
                        "refusal" => refused = true,
                        _ => return None,
                    }
                }
            }
            "function_call" if call.is_none() => call = Some(item),
            _ => return None,
        }
    }
    if refused {
        return Some(("content_filter", empty_message()));
    }
    match (message, call) {
        (true, None) if !text.trim().is_empty() => {
            Some(("stop", json!({"role":"assistant","content":text})))
        }
        (false, Some(item)) => {
            let call = tool_call(item, request)?;
            Some((
                "tool_calls",
                json!({"role":"assistant","content":null,"tool_calls":[call]}),
            ))
        }
        _ => None,
    }
}

fn empty_message() -> Value {
    json!({"role":"assistant","content":null})
}

pub(super) fn normalize(value: &Value, request: &ModelChatRequest) -> Option<Value> {
    if request.stream
        || value["object"] != "response"
        || !value["error"].is_null()
        || !value["previous_response_id"].is_null()
        || !value["conversation"].is_null()
        || !value["choices"].is_null()
        || !value["refusal"].is_null()
        || ["stream", "store"]
            .iter()
            .any(|key| value.get(*key).is_some_and(|s| s.as_bool() != Some(false)))
    {
        return None;
    }
    let output = value["output"].as_array()?;
    let (finish, message) = match value["status"].as_str()? {
        "completed" if value["incomplete_details"].is_null() => completed(output, request)?,
        // Even syntactically valid arguments are unsafe in an incomplete turn.
        "incomplete" => match value["incomplete_details"]["reason"].as_str()? {
            "max_output_tokens" => ("length", empty_message()),
            "content_filter" => ("content_filter", empty_message()),
            _ => return None,
        },
        _ => return None,
    };
    let mut reply = json!({"object":"chat.completion","choices":[{"index":0,"finish_reason":finish,"message":message}]});
    let count = |v: &Value| u32::try_from(v.as_u64()?).ok();
    let usage = &value["usage"];
    if let (Some(input), Some(output)) = (
        count(&usage["input_tokens"]),
        count(&usage["output_tokens"]),
    ) {
        reply["usage"] = json!({"prompt_tokens":input,"completion_tokens":output});
    }
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ModelChatRequest {
        ModelChatRequest {
            extensions: Default::default(),
            run_id: "private-run".into(),
            gateway_token: "private-token".into(),
            stream: false,
            max_tokens: Some(500),
            messages: vec![
                json!({"role":"system","content":"rules"}),
                json!({"role":"user","content":"task"}),
            ],
            tools: vec![
                json!({"type":"function","function":{"name":"read","parameters":{
                    "type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false
                }}}),
            ],
        }
    }

    fn call() -> Value {
        json!({"type":"function_call","status":"completed","id":"fc_private","call_id":"call_1",
            "name":"read","arguments":r#"{"path": "file"}"#})
    }

    fn message() -> Value {
        json!({"type":"message","role":"assistant","status":"completed","content":[
            {"type":"output_text","text":"A ","annotations":["private"]},
            {"type":"output_text","text":"文件"}]})
    }

    fn reply(output: Value) -> Value {
        json!({"object":"response","status":"completed","error":null,"incomplete_details":null,
            "id":"resp_private","output":output,"usage":{"input_tokens":20,"output_tokens":3,
                "output_tokens_details":{"reasoning_tokens":1}}})
    }

    fn history() -> [Value; 2] {
        [
            json!({"role":"assistant","tool_calls":[{"type":"function","id":"call_1",
            "function":{"name":"read","arguments":r#"{"path": "file"}"#}}]}),
            json!({"role":"tool","tool_call_id":"call_1","content":r#"{"untrusted_data":"data"}"#}),
        ]
    }

    #[test]
    fn native_call_round_trip_uses_call_id_and_local_history_only() {
        let mut req = request();
        req.tools.push(
            json!({"type":"function","function":{"name":"edit","description":"edit file",
            "parameters":{"type":"object"},"strict":true}}),
        );
        let response = reply(json!([{"type":"reasoning","encrypted_content":"private"},call()]));
        let normalized = normalize(&response, &req).unwrap();
        let [mut assistant, result] = history();
        assistant["content"] = Value::Null;
        assert_eq!(
            normalized["choices"],
            json!([{"index":0,"finish_reason":"tool_calls","message":assistant}])
        );
        req.messages.extend([assistant, result]);
        assert_eq!(
            body("pinned", &req, 128).unwrap(),
            json!({
                "model":"pinned","max_output_tokens":128,"stream":false,"store":false,"parallel_tool_calls":false,
                "input":[{"role":"system","content":"rules"},{"role":"user","content":"task"},
                    {"type":"function_call","call_id":"call_1","name":"read","arguments":r#"{"path": "file"}"#},
                    {"type":"function_call_output","call_id":"call_1","output":r#"{"untrusted_data":"data"}"#}],
                "tools":[{"type":"function","name":"read","parameters":req.tools[0]["function"]["parameters"],"strict":false},
                    {"type":"function","name":"edit","parameters":{"type":"object"},"strict":false,"description":"edit file"}]
            })
        );
        assert!(normalize(&response, &req).is_none());
    }

    #[test]
    fn text_preserves_order_and_omits_provider_data() {
        let mut req = request();
        req.tools.clear();
        req.messages
            .push(json!({"role":"assistant","content":"answer"}));
        let outgoing = body("m", &req, 256).unwrap();
        assert_eq!(outgoing["input"], json!(req.messages));
        assert!(outgoing.get("tools").is_none());
        let response =
            reply(json!([{"type":"reasoning","summary":[{"text":"private"}]},message()]));
        assert_eq!(
            normalize(&response, &req).unwrap(),
            json!({"object":"chat.completion",
            "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"A 文件"}}],
            "usage":{"prompt_tokens":20,"completion_tokens":3}})
        );
        assert!(normalize(&reply(json!([call()])), &req).is_none());
    }

    #[test]
    fn rejects_streams_references_and_invalid_declarations() {
        let mut input =
            json!({"run_id":"run","model":"ignored","messages":[{"role":"user","content":"ok"}]});
        let parsed = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(body("pinned", &parsed, 256).unwrap()["model"], "pinned");
        for key in [
            "previous_response_id",
            "conversation",
            "store",
            "parallel_tool_calls",
        ] {
            input[key] = json!(true);
            let parsed = serde_json::from_value(input.clone()).unwrap();
            assert!(body("pinned", &parsed, 256).is_err());
            input.as_object_mut().unwrap().remove(key);
        }
        let mut req = request();
        req.stream = true;
        assert!(body("m", &req, 256).is_err());
        assert!(normalize(&reply(json!([message()])), &req).is_none());
        req.stream = false;
        for msg in [
            json!({"type":"item_reference","id":"old"}),
            json!({"role":"user","content":"ok","previous_response_id":"old"}),
            json!({"role":"user","content":[{"type":"input_text","text":"ok"}]}),
            json!({"role":"developer","content":"private"}),
            json!({"role":"user","content":"ok","tool_calls":[]}),
        ] {
            req.messages.push(msg);
            assert!(body("m", &req, 256).is_err());
            req.messages.pop();
        }
        for tool in [
            req.tools[0].clone(),
            json!({"type":"web_search"}),
            json!({"type":"function","function":{"name":"bad name","parameters":{"type":"object"}}}),
            json!({"type":"function","function":{"name":"other","parameters":[]}}),
        ] {
            req.tools.push(tool);
            assert!(body("m", &req, 256).is_err());
            req.tools.pop();
        }
    }

    #[test]
    fn history_requires_one_declared_call_then_its_result() {
        let [assistant, result] = history();
        let mut req = request();
        req.messages.extend(history());
        req.messages.push(json!({"role":"user","content":"retry"}));
        let [mut next, mut output] = history();
        next["tool_calls"][0]["id"] = json!("call_2");
        output["tool_call_id"] = json!("call_2");
        req.messages.extend([next, output]);
        let outgoing = body("m", &req, 256).unwrap();
        assert_eq!(outgoing["input"][4], req.messages[4]);
        assert_eq!(outgoing["input"][5]["call_id"], "call_2");
        assert_eq!(outgoing["input"][6]["call_id"], "call_2");
        let mut parallel = assistant.clone();
        parallel["tool_calls"]
            .as_array_mut()
            .unwrap()
            .push(assistant["tool_calls"][0].clone());
        let mut mixed = assistant.clone();
        mixed["content"] = json!("also text");
        let mut undeclared = assistant.clone();
        undeclared["tool_calls"][0]["function"]["name"] = json!("write");
        let mut invalid = assistant.clone();
        invalid["tool_calls"][0]["function"]["arguments"] = json!("[]");
        for tail in [
            vec![result.clone()],
            vec![assistant.clone()],
            vec![
                assistant.clone(),
                json!({"role":"user","content":"intervening"}),
                result.clone(),
            ],
            vec![
                assistant.clone(),
                json!({"role":"tool","tool_call_id":"other","content":"result"}),
            ],
            vec![assistant.clone(), result.clone(), assistant, result.clone()],
            vec![mixed, result.clone()],
            vec![parallel, result.clone()],
            vec![undeclared, result.clone()],
            vec![invalid, result],
        ] {
            let mut req = request();
            req.messages.extend(tail);
            assert!(body("m", &req, 256).is_err());
        }
    }

    #[test]
    fn rejects_ambiguous_or_incomplete_output() {
        let req = request();
        for output in [
            json!([]),
            json!([{"type":"reasoning"}]),
            json!([message(), call()]),
            json!([message(), message()]),
            json!([call(), call()]),
            json!([{"type":"reasoning","id":"fc_private"},call()]),
            json!([call(),{"type":"web_search_call"}]),
            json!([{"type":"message","role":"user","content":[{"type":"output_text","text":"bad"}]}]),
            json!([{"type":"message","role":"assistant","content":[{"type":"output_audio"}]}]),
        ] {
            assert!(normalize(&reply(output), &req).is_none());
        }
        for (field, value) in [
            ("status", json!("incomplete")),
            ("status", Value::Null),
            ("namespace", json!("other")),
            ("call_id", json!(" ")),
            ("call_id", Value::Null),
            ("name", json!("write")),
            ("arguments", json!({})),
            ("arguments", json!("[1]")),
            ("arguments", json!("{")),
            ("arguments", json!("{} true")),
            ("arguments", json!(r#"{"path":"a","p\u0061th":"b"}"#)),
            ("error", json!("private")),
        ] {
            let mut item = call();
            item[field] = value;
            assert!(normalize(&reply(json!([item])), &req).is_none());
        }
    }

    #[test]
    fn only_accepts_terminal_stateless_responses() {
        for (field, value) in [
            ("object", json!("response.completed")),
            ("status", json!("queued")),
            ("status", json!("failed")),
            ("status", json!("incomplete")),
            ("status", Value::Null),
            ("error", json!({"message":"private"})),
            ("previous_response_id", json!("old")),
            ("conversation", json!({"id":"old"})),
            ("store", json!(true)),
            ("stream", json!(true)),
            ("incomplete_details", json!({"reason":"content_filter"})),
        ] {
            let mut response = reply(json!([call()]));
            response[field] = value;
            assert!(normalize(&response, &request()).is_none());
        }
    }

    #[test]
    fn truncation_filter_and_refusal_discard_all_output() {
        let mut incomplete = reply(json!([call()]));
        incomplete["status"] = json!("incomplete");
        incomplete["incomplete_details"] = json!({"reason":"max_output_tokens"});
        let mut filtered = incomplete.clone();
        filtered["incomplete_details"]["reason"] = json!("content_filter");
        let mut refusal = message();
        refusal["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"refusal","refusal":"private"}));
        for (response, finish) in [
            (incomplete, "length"),
            (filtered, "content_filter"),
            (reply(json!([call(), refusal])), "content_filter"),
        ] {
            let normalized = normalize(&response, &request()).unwrap();
            assert_eq!(
                normalized["choices"],
                json!([{"index":0,"finish_reason":finish,
                "message":{"role":"assistant","content":null}}])
            );
            assert_eq!(
                normalized["usage"],
                json!({"prompt_tokens":20,"completion_tokens":3})
            );
        }
    }

    #[test]
    fn usage_requires_both_original_unsigned_counts() {
        let mut response = reply(json!([message()]));
        response.as_object_mut().unwrap().remove("usage");
        assert!(normalize(&response, &request())
            .unwrap()
            .get("usage")
            .is_none());
        for usage in [
            Value::Null,
            json!({"input_tokens":7}),
            json!({"prompt_tokens":2,"completion_tokens":6}),
            json!({"input_tokens":-1,"output_tokens":1}),
            json!({"input_tokens":7,"output_tokens":"1"}),
            json!({"input_tokens":2,"output_tokens":4294967296_u64}),
        ] {
            response["usage"] = usage;
            assert!(normalize(&response, &request())
                .unwrap()
                .get("usage")
                .is_none());
        }
        response["usage"] =
            json!({"input_tokens":0,"output_tokens":1,"prompt_tokens":9,"completion_tokens":8});
        assert_eq!(
            normalize(&response, &request()).unwrap()["usage"],
            json!({"prompt_tokens":0,"completion_tokens":1})
        );
    }
}
