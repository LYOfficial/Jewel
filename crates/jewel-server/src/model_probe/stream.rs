// SPDX-License-Identifier: GPL-3.0-or-later
//! Recognize completed text streams, never a JSON fallback or a partial prefix.
use super::{model_wire, ProbeUsage, Value};

#[derive(Default)]
struct Stream {
    text: String,
    input: Option<u32>,
    usage: Option<ProbeUsage>,
    started: bool,
    in_text: bool,
    closed: bool,
    finish: Option<&'static str>,
    done: bool,
}

impl Stream {
    fn openai(&mut self, event: &Value) -> Option<()> {
        if let Some((input_tokens, output_tokens)) = model_wire::usage(event) {
            self.usage = Some(ProbeUsage {
                input_tokens,
                output_tokens,
            });
        }
        let choices = event["choices"].as_array()?;
        if choices.is_empty() && event["usage"].is_object() {
            return Some(());
        }
        let [choice] = choices.as_slice() else {
            return None;
        };
        if self.finish.is_some() || choice["index"] != 0 || !choice["delta"].is_object() {
            return None;
        }
        let delta = &choice["delta"];
        if !delta["tool_calls"].is_null() || !delta["refusal"].is_null() {
            return None;
        }
        if !delta["content"].is_null() {
            self.text.push_str(delta["content"].as_str()?);
        }
        if !choice["finish_reason"].is_null() {
            self.finish = Some(match choice["finish_reason"].as_str()? {
                "stop" => "streaming",
                "length" => "truncated",
                _ => return None,
            });
        }
        Some(())
    }

    fn anthropic(&mut self, event: &Value) -> Option<()> {
        match event["type"].as_str()? {
            "ping" => (),
            "message_start" if !self.started => {
                self.started = true;
                self.input = event["message"]["usage"]["input_tokens"]
                    .as_u64()
                    .and_then(|n| n.try_into().ok());
            }
            "content_block_start"
                if self.started
                    && !self.in_text
                    && !self.closed
                    && event["index"] == 0
                    && event["content_block"]["type"] == "text" =>
            {
                self.in_text = true;
                self.text.push_str(event["content_block"]["text"].as_str()?);
            }
            "content_block_delta"
                if self.in_text
                    && event["index"] == 0
                    && event["delta"]["type"] == "text_delta" =>
            {
                self.text.push_str(event["delta"]["text"].as_str()?);
            }
            "content_block_stop" if self.in_text && event["index"] == 0 => {
                self.closed = true;
                self.in_text = false;
            }
            "message_delta" if self.closed && self.finish.is_none() => {
                self.finish = Some(match event["delta"]["stop_reason"].as_str()? {
                    "end_turn" => "streaming",
                    "max_tokens" => "truncated",
                    _ => return None,
                });
                let output = event["usage"]["output_tokens"]
                    .as_u64()
                    .and_then(|n| n.try_into().ok());
                self.usage =
                    self.input
                        .zip(output)
                        .map(|(input_tokens, output_tokens)| ProbeUsage {
                            input_tokens,
                            output_tokens,
                        });
            }
            "message_stop" if self.finish.is_some() => self.done = true,
            _ => return None,
        }
        Some(())
    }
}

pub(super) fn inspect(bytes: &[u8], anthropic: bool) -> Option<(&'static str, Option<ProbeUsage>)> {
    let mut stream = Stream::default();
    let mut data = String::new();
    let mut kind = "";
    // The caller caps the entire body at 128 KiB. Only blank-line-terminated
    // events count, regardless of TCP chunk boundaries or multiline data.
    for line in std::str::from_utf8(bytes).ok()?.lines() {
        if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value);
            data.push('\n');
        } else if let Some(name) = line.strip_prefix("event:") {
            kind = name.trim();
            if kind == "error" {
                return None;
            }
        } else if line.is_empty() {
            if !data.is_empty() {
                if stream.done {
                    return None;
                }
                if !anthropic && data.trim() == "[DONE]" {
                    stream.finish?;
                    stream.done = true;
                } else {
                    let event: Value = serde_json::from_str(&data).ok()?;
                    if !event["error"].is_null()
                        || (anthropic && !kind.is_empty() && event["type"] != kind)
                    {
                        return None;
                    }
                    if anthropic {
                        stream.anthropic(&event)?;
                    } else {
                        stream.openai(&event)?;
                    }
                }
                data.clear();
            }
            kind = "";
        }
    }
    if !stream.done
        || !data.is_empty()
        || (stream.finish? == "streaming" && stream.text.trim() != "ready")
    {
        return None;
    }
    Some((stream.finish?, stream.usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_matching_content_finish_and_terminal_event() {
        let first = ": ping\r\n\r\ndata: {\"choices\":\r\ndata: [{\"index\":0,\"delta\":{\"content\":\"ready\"},\"finish_reason\":\"stop\"}]}\r\n\r\n";
        let complete = format!("{first}data: [DONE]\n\n");
        assert_eq!(inspect(complete.as_bytes(), false).unwrap().0, "streaming");
        for invalid in [
            first.to_string(),
            complete.replace("ready", "other"),
            complete.replace("stop", "tool_calls"),
            complete.replace("stop", ""),
            format!("{complete}data: {{}}\n\n"),
            format!("{first}event: error\ndata: [DONE]\n\n"),
        ] {
            assert!(inspect(invalid.as_bytes(), false).is_none());
        }
        assert!(inspect(complete.as_bytes(), true).is_none());
    }
}
