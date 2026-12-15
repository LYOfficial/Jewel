// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Agent wire format and checkpoint validation. Never include raw input in errors.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const FILES: [&str; 5] = [
    "transcript.ndjson",
    "tools.ndjson",
    "plan.md",
    "usage.json",
    "manifest.json",
];
pub type Bundle = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", deny_unknown_fields)]
pub enum Event {
    #[serde(rename = "run.started")]
    Started { prompt: String },
    #[serde(rename = "tool.requested")]
    Requested {
        name: String,
        args: serde_json::Map<String, Value>,
        call_id: Option<String>,
    },
    #[serde(rename = "tool.result")]
    Result {
        name: String,
        result: Value,
        call_id: Option<String>,
    },
    #[serde(rename = "message")]
    Message { text: String },
    #[serde(rename = "run.finished")]
    Finished { steps: u64, usage: Usage },
    #[serde(rename = "error")]
    Error { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub run_id: String,
    #[serde(flatten)]
    pub event: Event,
}

pub fn sensitive(text: &str, secrets: &[String]) -> bool {
    if secrets
        .iter()
        .any(|secret| !secret.is_empty() && text.contains(secret))
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if [
        "sk-",
        "ghp_",
        "github_pat_",
        "glpat-",
        "bearer ",
        "-----begin ",
        "authorization:",
        "password=",
        "secret=",
        "token=",
        "api_key=",
    ]
    .iter()
    .any(|prefix| lower.contains(prefix))
    {
        return true;
    }
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '/' | '_' | '-'))
        .any(|word| {
            if word.len() < 32 {
                return false;
            }
            let mut counts = [0usize; 128];
            for byte in word.bytes() {
                counts[byte as usize] += 1;
            }
            counts
                .into_iter()
                .filter(|&n| n > 0)
                .map(|n| {
                    let p = n as f64 / word.len() as f64;
                    -p * p.log2()
                })
                .sum::<f64>()
                >= 4.0
        })
}

fn mask(value: &mut Value, secrets: &[String], hits: &mut usize) {
    match value {
        Value::String(s) if sensitive(s, secrets) => {
            *value = json!("[REDACTED]");
            *hits += 1;
        }
        Value::Array(items) => {
            for item in items {
                mask(item, secrets, hits)
            }
        }
        Value::Object(map) => {
            if map.keys().any(|k| sensitive(k, secrets)) {
                map.clear();
                *hits += 1;
                return;
            }
            for (key, item) in map {
                let k = key.to_ascii_lowercase();
                if ["key", "secret", "password", "authorization", "token"]
                    .iter()
                    .any(|s| k.contains(s))
                    && !(matches!(k.as_str(), "input_tokens" | "output_tokens") && item.is_u64())
                {
                    *item = json!("[REDACTED]");
                    *hits += 1;
                } else {
                    mask(item, secrets, hits)
                }
            }
        }
        _ => {}
    }
}

/// Feed the stdout fragments of a single exec session. Only emit whole, typed,
/// run-bound events; a process exit without a final newline is not a success.
#[derive(Default)]
pub struct Decoder {
    pending: String,
    started: bool,
    call: Option<(String, Option<String>)>,
    terminal: bool,
    pub redactions: usize,
}

impl Decoder {
    pub fn push(
        &mut self,
        run: &str,
        chunk: &str,
        secrets: &[String],
    ) -> Result<Vec<AgentEvent>, &'static str> {
        let mut events = Vec::new();
        for part in chunk.split_inclusive('\n') {
            if self.pending.len() + part.len() > 1024 * 1024 {
                return Err("agent event too large");
            }
            self.pending.push_str(part);
            if !part.ends_with('\n') {
                continue;
            }
            let mut value: Value =
                serde_json::from_str(&self.pending).map_err(|_| "invalid agent JSON")?;
            self.pending.clear();
            if self.terminal || value["run_id"] != run {
                return Err("invalid agent session");
            }
            mask(&mut value["data"], secrets, &mut self.redactions);
            let event: AgentEvent =
                serde_json::from_value(value).map_err(|_| "invalid agent event")?;
            match &event.event {
                Event::Started { .. } if !self.started => self.started = true,
                Event::Error { .. } => self.terminal = true,
                Event::Requested { name, call_id, .. } if self.started && self.call.is_none() => {
                    self.call = Some((name.clone(), call_id.clone()))
                }
                Event::Result { name, call_id, .. }
                    if self
                        .call
                        .as_ref()
                        .is_some_and(|(n, id)| n == name && id == call_id) =>
                {
                    self.call = None
                }
                Event::Message { .. } if self.started && self.call.is_none() => {}
                Event::Finished { .. } if self.started && self.call.is_none() => {
                    self.terminal = true
                }
                _ => return Err("invalid agent event order"),
            }
            events.push(event);
        }
        Ok(events)
    }

    pub fn finish(&self) -> Result<(), &'static str> {
        if !self.terminal || !self.pending.is_empty() {
            return Err("incomplete agent stream");
        }
        Ok(())
    }
}

/// Rebuild all derived data from the same validated transcript so an alternate
/// tools or usage file cannot introduce unreviewed output into the private ref.
pub fn canonical_bundle(
    run: &str,
    revision: &str,
    files: &Bundle,
    secrets: &[String],
) -> Result<Bundle, &'static str> {
    if files.len() != FILES.len() || FILES.iter().any(|&name| !files.contains_key(name)) {
        return Err("expected five checkpoint files");
    }
    let manifest: Value =
        serde_json::from_str(&files["manifest.json"]).map_err(|_| "invalid manifest")?;
    if manifest["run_id"] != run
        || manifest
            .get("business_commit")
            .is_some_and(|sha| sha != revision)
    {
        return Err("checkpoint identity mismatch");
    }
    let role = manifest["role"]
        .as_str()
        .filter(|r| matches!(*r, "coder" | "tester" | "committer"))
        .ok_or("invalid checkpoint role")?;
    let mut decoder = Decoder::default();
    let events = decoder.push(run, &files["transcript.ndjson"], secrets)?;
    decoder.finish()?;
    let Some(Event::Finished { usage, .. }) = events.last().map(|e| &e.event) else {
        return Err("agent did not finish");
    };
    if serde_json::from_str::<Usage>(&files["usage.json"])
        .as_ref()
        .ok()
        != Some(usage)
    {
        return Err("inconsistent checkpoint usage");
    }
    let mut tools = String::new();
    let mut transcript = String::new();
    for event in events.iter() {
        let line = serde_json::to_string(event).map_err(|_| "invalid event")? + "\n";
        if matches!(event.event, Event::Requested { .. } | Event::Result { .. }) {
            tools.push_str(&line);
        }
        transcript.push_str(&line);
    }
    let mut plan = json!(files["plan.md"]);
    mask(&mut plan, secrets, &mut decoder.redactions);
    let manifest = json!({"run_id":run,"role":role,"business_commit":revision,"redactions":decoder.redactions});
    Ok(BTreeMap::from([
        ("manifest.json".into(), manifest.to_string()),
        (
            "plan.md".into(),
            plan.as_str().unwrap_or_default().to_owned(),
        ),
        ("tools.ndjson".into(), tools),
        ("transcript.ndjson".into(), transcript),
        ("usage.json".into(), json!(usage).to_string()),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    const STREAM:&str=concat!(
        "{\"kind\":\"run.started\",\"run_id\":\"r\",\"data\":{\"prompt\":\"你好\"}}\n",
        "{\"kind\":\"message\",\"run_id\":\"r\",\"data\":{\"text\":\"hide-me\"}}\n",
        "{\"kind\":\"run.finished\",\"run_id\":\"r\",\"data\":{\"steps\":1,\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}}\n");
    #[test]
    fn fragmented_agent_stream_masks_before_delivery() {
        for (cut, _) in STREAM.char_indices() {
            let mut decoder = Decoder::default();
            let secrets = ["hide-me".to_owned()];
            let mut events = decoder.push("r", &STREAM[..cut], &secrets).unwrap();
            events.extend(decoder.push("r", &STREAM[cut..], &secrets).unwrap());
            decoder.finish().unwrap();
            assert_eq!(events.len(), 3);
            assert!(!json!(events).to_string().contains("hide-me"));
            assert_eq!(decoder.redactions, 1);
        }
    }
    #[test]
    fn rejects_foreign_truncated_or_duplicate_terminal_events() {
        assert!(Decoder::default().push("other", STREAM, &[]).is_err());
        let mut decoder = Decoder::default();
        decoder.push("r", STREAM.trim_end(), &[]).unwrap();
        assert!(decoder.finish().is_err());
        assert!(decoder.push("r", &format!("\n{STREAM}"), &[]).is_err());
    }
}
