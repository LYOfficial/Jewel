// SPDX-License-Identifier: GPL-3.0-or-later
//! Only the single-message, single-text-part Responses probe can pass here.
use super::{model_wire, ModelProtocol, ProbeUsage};
use serde_json::Value;

struct Events<'a> {
    lines: std::str::Lines<'a>,
    sequence: u64,
    response_id: Option<String>,
}

fn identifier(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || c.is_control()))
}

fn fields(value: &Value, allowed: &[&str]) -> bool {
    value.as_object().is_some_and(|map| {
        map.iter().all(|(key, value)| {
            allowed.contains(&key.as_str())
                || (matches!(key.as_str(), "error" | "refusal" | "tool_calls") && value.is_null())
        })
    })
}

impl Events<'_> {
    // A blank line dispatches an event. EOF never dispatches a partial frame.
    fn next(&mut self) -> Option<Value> {
        let mut name: Option<&str> = None;
        let mut data = String::new();
        for line in self.lines.by_ref() {
            if line.contains('\r') {
                return None;
            }
            if line.starts_with(':') {
                continue;
            }
            if line.is_empty() {
                if data.is_empty() && name.is_none() {
                    continue;
                }
                let event =
                    model_wire::parse_object(data.as_bytes(), ModelProtocol::OpenAiResponses)?;
                let kind = event["type"].as_str()?;
                if self.sequence == 0 {
                    self.response_id = Some(identifier(&event["response"]["id"])?.to_owned());
                }
                let response_id = self.response_id.as_deref()?;
                if name.is_some_and(|s| s != kind)
                    || event["sequence_number"].as_u64()? != self.sequence
                    || event.get("response_id").is_some_and(|id| id != response_id)
                    || event
                        .get("response")
                        .is_some_and(|r| r["id"] != response_id)
                {
                    return None;
                }
                self.sequence += 1;
                return Some(event);
            }
            let (field, value) = line.split_once(':')?;
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" if name.is_none() => name = Some(value),
                "data" => {
                    data.push_str(value);
                    data.push('\n');
                }
                _ => return None,
            }
        }
        None
    }

    fn text_event(&mut self, id: &str) -> Option<Value> {
        let event = self.next()?;
        let payload = match event["type"].as_str()? {
            "response.content_part.added" | "response.content_part.done" => "part",
            "response.output_text.delta" => "delta",
            "response.output_text.done" => "text",
            _ => return None,
        };
        (event["item_id"] == id
            && event["output_index"] == 0
            && event["content_index"] == 0
            && fields(
                &event,
                &[
                    "type",
                    "sequence_number",
                    "response_id",
                    "item_id",
                    "output_index",
                    "content_index",
                    "logprobs",
                    "obfuscation",
                    payload,
                ],
            ))
        .then_some(event)
    }
}

fn response<'a>(event: &'a Value, status: &str) -> Option<&'a Value> {
    let r = &event["response"];
    if !fields(
        event,
        &["type", "sequence_number", "response_id", "response"],
    ) || r["object"] != "response"
        || r["status"] != status
        || [
            "error",
            "refusal",
            "choices",
            "tool_calls",
            "function_call",
            "previous_response_id",
            "conversation",
            "output_text",
            "delta",
            "message",
            "content",
        ]
        .iter()
        .any(|key| !r[*key].is_null())
        || r.get("store").is_some_and(|v| v.as_bool() != Some(false))
        || r.get("stream").is_some_and(|v| v.as_bool() != Some(true))
        || r.get("tools")
            .is_some_and(|tools| !tools.as_array().is_some_and(Vec::is_empty))
        || r.get("tool_choice")
            .is_some_and(|v| v != "auto" && v != "none")
        || (status != "incomplete" && !r["incomplete_details"].is_null())
        || (status == "in_progress" && !r["output"].as_array()?.is_empty())
    {
        return None;
    }
    Some(r)
}

fn part(value: &Value) -> Option<&str> {
    if value["type"] != "output_text"
        || !fields(value, &["type", "text", "annotations", "logprobs"])
    {
        return None;
    }
    value["text"].as_str()
}

// Compare the protocol identity, status and exact text across snapshots.
// Providers may include different optional metadata in the final response.
fn message(item: &Value) -> Option<(&str, &str, &str)> {
    if item["type"] != "message"
        || item["role"] != "assistant"
        || !fields(item, &["type", "id", "role", "status", "content", "phase"])
    {
        return None;
    }
    let id = identifier(&item["id"])?;
    let status = item["status"].as_str()?;
    let text = match (status, item["content"].as_array()?.as_slice()) {
        ("in_progress", []) => "",
        ("completed" | "incomplete", [block]) => part(block)?,
        _ => return None,
    };
    Some((id, status, text))
}

fn item_event(event: &Value, kind: &str) -> Option<()> {
    (event["type"] == kind
        && event["output_index"] == 0
        && event
            .get("item_id")
            .is_none_or(|id| id == &event["item"]["id"])
        && fields(
            event,
            &[
                "type",
                "sequence_number",
                "response_id",
                "output_index",
                "item_id",
                "item",
            ],
        ))
    .then_some(())
}

fn finish(
    mut events: Events<'_>,
    event: &Value,
    closed: Option<(&str, &str, &str)>,
) -> Option<(&'static str, Option<ProbeUsage>)> {
    if !events
        .lines
        .all(|line| line.is_empty() || (line.starts_with(':') && !line.contains('\r')))
    {
        return None;
    }
    let (result, r) = match event["type"].as_str()? {
        "response.completed" => {
            let (_, status, text) = closed?;
            if status != "completed" || text.trim() != "ready" {
                return None;
            }
            ("streaming", response(event, "completed")?)
        }
        "response.incomplete" => {
            let r = response(event, "incomplete")?;
            if r["incomplete_details"]["reason"] != "max_output_tokens" {
                return None;
            }
            ("truncated", r)
        }
        _ => return None,
    };
    match (closed, r["output"].as_array()?.as_slice()) {
        (None, []) => (),
        (Some(expected), [item]) if message(item)? == expected => (),
        _ => return None,
    }
    let usage = &r["usage"];
    let count = |v: &Value| u32::try_from(v.as_u64()?).ok();
    let usage = count(&usage["input_tokens"])
        .zip(count(&usage["output_tokens"]))
        .map(|(input_tokens, output_tokens)| ProbeUsage {
            input_tokens,
            output_tokens,
        });
    Some((result, usage))
}

pub(super) fn inspect(bytes: &[u8]) -> Option<(&'static str, Option<ProbeUsage>)> {
    // The caller caps the whole body at 128 KiB. Consume the deltas one at
    // a time and retain their exact concatenation for the four closing checks.
    let mut events = Events {
        lines: std::str::from_utf8(bytes).ok()?.lines(),
        sequence: 0,
        response_id: None,
    };
    let created = events.next()?;
    if created["type"] != "response.created" {
        return None;
    }
    response(&created, "in_progress")?;
    let mut added = events.next()?;
    if added["type"] == "response.in_progress" {
        response(&added, "in_progress")?;
        added = events.next()?;
    }
    if added["type"] == "response.incomplete" {
        return finish(events, &added, None);
    }
    item_event(&added, "response.output_item.added")?;
    let (id, "in_progress", _) = message(&added["item"])? else {
        return None;
    };
    let start = events.text_event(id)?;
    if start["type"] != "response.content_part.added" || !part(&start["part"])?.is_empty() {
        return None;
    }
    let mut text = String::new();
    loop {
        let event = events.text_event(id)?;
        match event["type"].as_str()? {
            "response.output_text.delta" => text.push_str(event["delta"].as_str()?),
            "response.output_text.done" if !text.is_empty() && event["text"] == text => break,
            _ => return None,
        }
    }
    let end = events.text_event(id)?;
    if end["type"] != "response.content_part.done" || part(&end["part"])? != text {
        return None;
    }
    let done = events.next()?;
    item_event(&done, "response.output_item.done")?;
    let closed = message(&done["item"])?;
    if closed.0 != id || closed.2 != text {
        return None;
    }
    let terminal = events.next()?;
    finish(events, &terminal, Some(closed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn example() -> Vec<Value> {
        let part = json!({"type":"output_text","text":" ready\n","annotations":[],"logprobs":[]});
        let item = json!({"type":"message","id":"m","role":"assistant","status":"completed",
            "phase":"final_answer","content":[part]});
        let response = json!({"object":"response","id":"r","status":"in_progress","output":[],
            "model":"example","store":false,"tools":[],"tool_choice":"auto","usage":null});
        vec![
            json!({"type":"response.created","response":response}),
            json!({"type":"response.in_progress","response":response}),
            json!({"type":"response.output_item.added","output_index":0,"item":{
                "type":"message","id":"m","role":"assistant","status":"in_progress","content":[]}}),
            json!({"type":"response.content_part.added","item_id":"m","output_index":0,"content_index":0,
                "part":{"type":"output_text","text":"","annotations":[]}}),
            json!({"type":"response.output_text.delta","item_id":"m","output_index":0,"content_index":0,
                "delta":" re","obfuscation":"abc","logprobs":[]}),
            json!({"type":"response.output_text.delta","item_id":"m","output_index":0,"content_index":0,"delta":"ady\n"}),
            json!({"type":"response.output_text.done","item_id":"m","output_index":0,"content_index":0,"text":" ready\n"}),
            json!({"type":"response.content_part.done","item_id":"m","output_index":0,"content_index":0,"part":part}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.completed","response":{"object":"response","id":"r","status":"completed",
                "stream":true,"store":false,"error":null,"incomplete_details":null,"output":[item],
                "usage":{"input_tokens":9,"output_tokens":2,"total_tokens":11}}}),
        ]
    }

    fn encode(events: &[Value]) -> String {
        let mut stream = String::new();
        for (i, mut event) in events.iter().cloned().enumerate() {
            event["sequence_number"] = json!(i);
            stream.push_str(&format!("data: {event}\n\n"));
        }
        stream
    }

    #[test]
    fn accepts_optional_event_names_progress_and_multiline_data() {
        let mut events = example();
        let stream = encode(&events)
            .replace("data: {", ": ping\n\ndata: {\n: split\ndata:")
            .replacen("data: {", "event: response.created\ndata: {", 1)
            .replace('\n', "\r\n");
        let (result, usage) = inspect(stream.as_bytes()).unwrap();
        assert_eq!(result, "streaming");
        let usage = usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (9, 2));
        events[0]["response"]["usage"] = json!({"input_tokens":2,"output_tokens":0});
        events[9]["response"]["usage"] = Value::Null;
        events[4]["delta"] = json!(" ready\n");
        events.remove(5);
        events.remove(1);
        assert!(matches!(
            inspect(encode(&events).as_bytes()),
            Some(("streaming", None))
        ));
    }

    #[test]
    fn rejects_ambiguous_or_unterminated_frames_and_non_sse_bodies() {
        let stream = encode(&example());
        for invalid in [
            example()[9]["response"].to_string(),
            stream[..stream.len() - 1].to_owned(),
            format!("event: error\n{stream}"),
            format!("event: response.created\nevent: response.created\n{stream}"),
            format!("event: response.completed\n\n{stream}"),
            format!("{stream}data: [DONE]\n\n"),
            format!("{stream}event: error"),
            format!("{stream}{stream}"),
            stream.replace("\"sequence_number\":0", "\"sequence_number\":1"),
            stream.replace("\"sequence_number\":5", "\"sequence_number\":4"),
            stream.replace("\"sequence_number\":6", "\"sequence_number\":null"),
            stream.replacen("\"type\":", "\"type\":\"error\",\"type\":", 1),
            stream.replace("\"store\":false", r#""st\u006fre":true,"store":false"#),
        ] {
            assert!(inspect(invalid.as_bytes()).is_none(), "{invalid}");
        }
        assert!(inspect(&[0xff]).is_none());
    }

    #[test]
    fn requires_order_even_when_sequence_numbers_are_rewritten() {
        for index in [0, 2, 3, 4, 5, 6, 7, 8, 9] {
            let mut events = example();
            events.remove(index);
            assert!(
                inspect(encode(&events).as_bytes()).is_none(),
                "removed {index}"
            );
        }
        for index in 0..9 {
            let mut events = example();
            events.swap(index, index + 1);
            assert!(
                inspect(encode(&events).as_bytes()).is_none(),
                "swapped {index}"
            );
        }
        let mut events = example();
        events.insert(1, events[1].clone());
        assert!(inspect(encode(&events).as_bytes()).is_none());
    }

    #[test]
    fn rejects_mixed_streams_refusals_tools_and_text_mismatches() {
        for (index, path, value) in [
            (0usize, "/response/id", json!("")),
            (1, "/response/id", json!("other")),
            (1, "/response/output", json!([{"type":"function_call"}])),
            (2, "/item/role", json!("user")),
            (2, "/item/id", json!("other")),
            (3, "/part/text", json!("ready")),
            (4, "/item_id", json!("other")),
            (4, "/content_index", json!(1)),
            (5, "/output_index", json!(1)),
            (5, "/type", json!("response.refusal.delta")),
            (6, "/text", json!("ready")),
            (7, "/part/text", json!("ready")),
            (8, "/item/content/0/text", json!("ready")),
            (8, "/item/type", json!("function_call")),
            (9, "/response/id", json!("other")),
            (9, "/response/output/0/content/0/text", json!("ready")),
            (9, "/response/output/0/id", json!("other")),
            (9, "/response/output/0/status", json!("incomplete")),
            (9, "/response/store", json!(true)),
            (9, "/response/error", json!({"code":"failed"})),
            (
                9,
                "/response/incomplete_details",
                json!({"reason":"content_filter"}),
            ),
        ] {
            let mut events = example();
            *events[index].pointer_mut(path).unwrap() = value;
            assert!(
                inspect(encode(&events).as_bytes()).is_none(),
                "{index} {path}"
            );
        }
        for (index, path, field, value) in [
            (4usize, "", "choices", json!([])),
            (4, "", "response_id", json!("other")),
            (5, "", "error", json!({})),
            (7, "/part", "refusal", json!("denied")),
            (8, "/item", "tool_calls", json!([{}])),
            (9, "/response", "tools", json!([{"type":"web_search"}])),
            (9, "/response", "previous_response_id", json!("previous")),
        ] {
            let mut events = example();
            events[index].pointer_mut(path).unwrap()[field] = value;
            assert!(inspect(encode(&events).as_bytes()).is_none(), "{field}");
        }
        let mut events = example();
        events[4]["delta"] = json!(" wrong");
        events[5]["delta"] = json!("\n");
        assert!(inspect(encode(&events).replace("ready", "wrong").as_bytes()).is_none());
        let mut events = example();
        let item = events[8]["item"].clone();
        events[9]["response"]["output"] = json!([item, item]);
        assert!(inspect(encode(&events).as_bytes()).is_none());
    }

    #[test]
    fn only_reports_token_limit_with_empty_or_fully_closed_output() {
        let mut events = example();
        events[9]["type"] = json!("response.incomplete");
        events[9]["response"]["status"] = json!("incomplete");
        events[9]["response"]["incomplete_details"] = json!({"reason":"max_output_tokens"});
        events[8]["item"]["status"] = json!("incomplete");
        events[9]["response"]["output"][0]["status"] = json!("incomplete");
        let stream = encode(&events).replace("ady", "a");
        assert!(matches!(
            inspect(stream.as_bytes()),
            Some(("truncated", Some(_)))
        ));
        events[9]["response"]["output"] = json!([]);
        assert!(inspect(encode(&events).as_bytes()).is_none());
        events.drain(6..9);
        assert!(inspect(encode(&events).as_bytes()).is_none());
        events.drain(1..6);
        assert!(matches!(
            inspect(encode(&events).as_bytes()),
            Some(("truncated", Some(_)))
        ));
        events[1]["response"]["incomplete_details"]["reason"] = json!("content_filter");
        assert!(inspect(encode(&events).as_bytes()).is_none());
    }
}
