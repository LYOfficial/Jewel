// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Agent wire format and checkpoint validation. Never include raw input in errors.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const FILES: [&str; 5] = [
    "transcript.ndjson",
    "tools.ndjson",
    "plan.md",
    "usage.json",
    "manifest.json",
];
pub type Bundle = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportRetry {
    Missing,
    Invalid,
}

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
    #[serde(rename = "harness.metrics")]
    Metrics {
        role: String,
        harness: String,
        steps: u32,
        tool_parse_failures: u32,
        edit_failures: u32,
        loops: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report_retry: Option<ReportRetry>,
    },
    #[serde(rename = "group.plan")]
    Plan {
        coder: Assignment,
        tester: Assignment,
    },
    #[serde(rename = "child.started")]
    ChildStarted {
        role: String,
        harness: String,
        base: String,
    },
    #[serde(rename = "child.retry")]
    ChildRetry { role: String, previous_steps: u32 },
    #[serde(rename = "child.finished")]
    ChildFinished {
        role: String,
        summary: String,
        risks: Vec<String>,
        tests: Vec<String>,
        changed_files: Vec<String>,
        patch_ref: String,
        usage: Usage,
    },
    #[serde(rename = "group.conflict")]
    Conflict { paths: Vec<String> },
    #[serde(rename = "run.finished")]
    Finished { steps: u64, usage: Usage },
    #[serde(rename = "error")]
    Error { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub brief: String,
    pub files_hint: Vec<String>,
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
    children: Option<BTreeMap<String, ChildProgress>>,
    measured: BTreeMap<String, u32>,
    pending_edit: Option<(String, String)>,
    conflict: bool,
    pub redactions: usize,
}

#[derive(Default)]
struct ChildProgress {
    paths: BTreeSet<String>,
    finished: bool,
    calls: u32,
    attempted_change: bool,
    previous_steps: u32,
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
                Event::Requested {
                    name,
                    call_id,
                    args,
                } if self.started && self.call.is_none() => {
                    if let Some(children) = &mut self.children {
                        let (role, id) = call_id
                            .as_deref()
                            .and_then(|id| id.split_once(':'))
                            .ok_or("missing child identity")?;
                        let child = children.get_mut(role).ok_or("inactive child")?;
                        if id.is_empty() || self.measured.contains_key(role) || child.finished {
                            return Err("inactive child");
                        }
                        child.calls += 1;
                        child.attempted_change |=
                            !matches!(name.as_str(), "read" | "glob" | "search" | "git" | "report");
                        if matches!(name.as_str(), "write" | "edit") {
                            let path = args
                                .get("path")
                                .and_then(Value::as_str)
                                .ok_or("missing child path")?;
                            self.pending_edit = Some((role.to_owned(), path.to_owned()));
                        }
                    } else if !self.measured.is_empty() {
                        return Err("tool after metrics");
                    }
                    self.call = Some((name.clone(), call_id.clone()))
                }
                Event::Result {
                    name,
                    call_id,
                    result,
                } if self
                    .call
                    .as_ref()
                    .is_some_and(|(n, id)| n == name && id == call_id) =>
                {
                    if let Some((role, path)) = self
                        .pending_edit
                        .take()
                        .filter(|_| result.get("error").is_none())
                    {
                        self.children
                            .as_mut()
                            .and_then(|c| c.get_mut(&role))
                            .ok_or("missing child")?
                            .paths
                            .insert(path);
                    }
                    self.call = None
                }
                Event::Message { .. } if self.started && self.call.is_none() => {}
                Event::Metrics {
                    role,
                    harness,
                    steps,
                    tool_parse_failures,
                    edit_failures,
                    loops,
                    report_retry,
                } if self.started
                    && self.call.is_none()
                    && (1..=16).contains(steps)
                    && !harness.is_empty()
                    && harness.len() <= 128
                    && *loops <= 1
                    && u64::from(*tool_parse_failures)
                        + u64::from(*edit_failures)
                        + u64::from(*loops)
                        <= u64::from(*steps) =>
                {
                    let active = match &self.children {
                        None => matches!(role.as_str(), "planner" | "coder"),
                        Some(children) => children.get(role).is_some_and(|c| !c.finished),
                    };
                    let previous_steps = self
                        .children
                        .as_ref()
                        .and_then(|c| c.get(role))
                        .map_or(0, |c| c.previous_steps);
                    if *steps < previous_steps {
                        return Err("missing child retry usage");
                    }
                    if report_retry.is_some()
                        && (*steps < previous_steps + 3
                            || self
                                .children
                                .as_ref()
                                .and_then(|c| c.get(role))
                                .is_none_or(|c| c.paths.is_empty()))
                    {
                        return Err("invalid report retry");
                    }
                    if !active || self.measured.insert(role.clone(), *steps).is_some() {
                        return Err("invalid metrics role");
                    }
                }
                Event::Plan { coder, tester }
                    if self.started
                        && self.call.is_none()
                        && self.children.is_none()
                        && !self.measured.contains_key("coder")
                        && [coder, tester].iter().all(|v| {
                            !v.brief.trim().is_empty()
                                && v.brief.len() <= 8000
                                && v.files_hint.len() <= 8
                        }) =>
                {
                    self.children = Some(BTreeMap::new());
                }
                Event::ChildStarted { role, .. }
                    if self.call.is_none() && matches!(role.as_str(), "coder" | "tester") =>
                {
                    if self
                        .children
                        .as_mut()
                        .ok_or("missing plan")?
                        .insert(role.clone(), ChildProgress::default())
                        .is_some()
                    {
                        return Err("duplicate child");
                    }
                }
                Event::ChildRetry {
                    role,
                    previous_steps,
                } if self.call.is_none() && !self.conflict && (1..=14).contains(previous_steps) => {
                    let children = self.children.as_mut().ok_or("missing plan")?;
                    if !children.values().any(|child| child.finished) {
                        return Err("missing successful peer");
                    }
                    let child = children.get_mut(role).ok_or("missing child")?;
                    if child.finished
                        || child.previous_steps != 0
                        || child.attempted_change
                        || child.calls > *previous_steps
                        || self.measured.contains_key(role)
                    {
                        return Err("invalid child retry");
                    }
                    child.previous_steps = *previous_steps;
                }
                Event::ChildFinished {
                    role,
                    patch_ref,
                    summary,
                    changed_files,
                    ..
                } if self.call.is_none()
                    && !summary.trim().is_empty()
                    && (1..=16).contains(&changed_files.len())
                    && matches!(patch_ref.len(), 40 | 64)
                    && patch_ref.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    let child = self
                        .children
                        .as_mut()
                        .and_then(|c| c.get_mut(role))
                        .ok_or("missing child")?;
                    if child.finished
                        || (child.previous_steps != 0
                            && self.measured.get(role).is_none_or(|steps| {
                                *steps < child.previous_steps + 2 || *steps < child.calls
                            }))
                        || child.paths.len() != changed_files.len()
                        || child.paths != changed_files.iter().cloned().collect()
                    {
                        return Err("inconsistent child result");
                    }
                    child.finished = true;
                }
                Event::Conflict { .. } if self.children.is_some() && self.call.is_none() => {
                    self.conflict = true
                }
                Event::Finished { steps, .. }
                    if self.started
                        && self.call.is_none()
                        && !self.conflict
                        && self.children.as_ref().is_none_or(|c| {
                            c.len() == 2 && c.values().all(|child| child.finished)
                        }) =>
                {
                    // Old checkpoints contain no metrics. A new stream must cover every role.
                    if !self.measured.is_empty()
                        && (self.measured.len() != if self.children.is_some() { 3 } else { 1 }
                            || !self.measured.contains_key("coder")
                            || self.measured.values().copied().sum::<u32>() as u64 != *steps)
                    {
                        return Err("inconsistent metrics");
                    }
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
    let mut plan = events
        .iter()
        .find_map(|event| match &event.event {
            Event::Plan { coder, tester } => Some(json!(format!(
                "- coder: {}\n- tester: {}",
                coder.brief, tester.brief
            ))),
            _ => None,
        })
        .unwrap_or_else(|| json!(files["plan.md"]));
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
    fn report_retry_needs_a_child_edit_and_an_additional_step() {
        let mut decoder = Decoder::default();
        let mut push = |kind: &str, data: Value| {
            decoder.push(
                "r",
                &(json!({"kind":kind,"run_id":"r","data":data}).to_string() + "\n"),
                &[],
            )
        };
        push("run.started", json!({"prompt":"test"})).unwrap();
        let mut metrics = json!({"role":"coder","harness":"minimal@1","steps":3,
            "tool_parse_failures":0,"edit_failures":0,"loops":0,"report_retry":"missing"});
        assert!(push("harness.metrics", metrics.clone()).is_err());
        let plan = json!({"brief":"task","files_hint":[]});
        push("group.plan", json!({"coder":plan,"tester":plan})).unwrap();
        push(
            "child.started",
            json!({"role":"coder","harness":"minimal@1","base":"base"}),
        )
        .unwrap();
        assert!(push("harness.metrics", metrics.clone()).is_err());
        push(
            "tool.requested",
            json!({"name":"write","call_id":"coder:0","args":{"path":"file"}}),
        )
        .unwrap();
        push(
            "tool.result",
            json!({"name":"write","call_id":"coder:0","result":"done"}),
        )
        .unwrap();
        metrics["steps"] = json!(2);
        assert!(push("harness.metrics", metrics.clone()).is_err());
        metrics["steps"] = json!(3);
        metrics["report_retry"] = json!("unknown");
        assert!(push("harness.metrics", metrics.clone()).is_err());
        metrics["report_retry"] = json!("invalid");
        let events = push("harness.metrics", metrics.clone()).unwrap();
        assert_eq!(json!(events[0])["data"], metrics);
        assert!(push("harness.metrics", metrics).is_err());
    }

    #[test]
    fn child_retry_requires_one_read_only_child_and_a_finished_peer() {
        let mut decoder = Decoder::default();
        let mut push = |kind: &str, data: Value| {
            decoder.push(
                "r",
                &(json!({"kind":kind,"run_id":"r","data":data}).to_string() + "\n"),
                &[],
            )
        };
        let metrics = |role: &str, steps: u32| {
            json!({"role":role,"steps":steps,"harness":"minimal@1",
            "tool_parse_failures":0,"edit_failures":0,"loops":0})
        };
        let usage = json!({"input_tokens":1,"output_tokens":2});
        let finished = |role: &str| {
            json!({"role":role,"summary":"edited","risks":[],"tests":[],
            "changed_files":[role],"patch_ref":"a".repeat(40),"usage":usage})
        };
        let retry = json!({"role":"tester","previous_steps":2});
        push("run.started", json!({"prompt":"test"})).unwrap();
        assert!(push("child.retry", retry.clone()).is_err());
        push("harness.metrics", metrics("planner", 2)).unwrap();
        let assignment = json!({"brief":"task","files_hint":[]});
        push(
            "group.plan",
            json!({"coder":assignment,"tester":assignment}),
        )
        .unwrap();
        for role in ["coder", "tester"] {
            push(
                "child.started",
                json!({"role":role,"harness":"minimal@1","base":"base"}),
            )
            .unwrap();
        }
        for (name, id) in [
            ("read", "tester:1"),
            ("report", "tester:2"),
            ("write", "coder:1"),
        ] {
            push(
                "tool.requested",
                json!({"name":name,"call_id":id,"args":{"path":"coder"}}),
            )
            .unwrap();
            push(
                "tool.result",
                json!({"name":name,"call_id":id,"result":"ok"}),
            )
            .unwrap();
        }
        assert!(push("child.retry", retry.clone()).is_err());
        push("harness.metrics", metrics("coder", 2)).unwrap();
        push("child.finished", finished("coder")).unwrap();
        for (role, steps) in [
            ("planner", 2),
            ("coder", 2),
            ("tester", 0),
            ("tester", 1),
            ("tester", 15),
        ] {
            assert!(push("child.retry", json!({"role":role,"previous_steps":steps})).is_err());
        }
        let event = push("child.retry", retry.clone()).unwrap();
        assert_eq!(json!(event[0])["data"], retry);
        assert!(push("child.retry", retry.clone()).is_err());
        assert!(push("harness.metrics", metrics("tester", 1)).is_err());
        push(
            "tool.requested",
            json!({"name":"write","call_id":"tester:retry:0","args":{"path":"tester"}}),
        )
        .unwrap();
        push(
            "tool.result",
            json!({"name":"write","call_id":"tester:retry:0","result":"tester"}),
        )
        .unwrap();
        assert!(push("child.finished", finished("tester")).is_err());
        let mut too_short = metrics("tester", 4);
        too_short["report_retry"] = json!("missing");
        assert!(push("harness.metrics", too_short).is_err());
        push("harness.metrics", metrics("tester", 4)).unwrap();
        push("child.finished", finished("tester")).unwrap();
        assert!(push("child.retry", retry).is_err());
        assert!(push("run.finished", json!({"usage":usage,"steps":6})).is_err());
        push("run.finished", json!({"usage":usage,"steps":8})).unwrap();
        decoder.finish().unwrap();
    }

    #[test]
    fn child_reports_cannot_claim_sibling_edits_or_publish_early() {
        let mut decoder = Decoder::default();
        let mut push = |kind: &str, data: Value| {
            decoder.push(
                "r",
                &(json!({"kind":kind,"run_id":"r","data":data}).to_string() + "\n"),
                &[],
            )
        };
        push("run.started", json!({"prompt":"test"})).unwrap();
        let assignment = json!({"brief":"task","files_hint":[]});
        push(
            "group.plan",
            json!({"coder":assignment,"tester":assignment}),
        )
        .unwrap();
        for role in ["coder", "tester"] {
            push(
                "child.started",
                json!({"role":role,"harness":"minimal@1","base":"base"}),
            )
            .unwrap();
            let id = format!("{role}:1");
            push(
                "tool.requested",
                json!({"name":"write","call_id":id,"args":{"path":role}}),
            )
            .unwrap();
            push(
                "tool.result",
                json!({"name":"write","call_id":id,"result":role}),
            )
            .unwrap();
        }
        let usage = json!({"input_tokens":1,"output_tokens":1});
        let mut report = json!({"role":"coder","summary":"wrote file","risks":[],"tests":[],"changed_files":["tester"],"patch_ref":"a".repeat(40),"usage":usage});
        assert!(push("child.finished", report.clone()).is_err());
        report["changed_files"] = json!(["coder"]);
        push("child.finished", report).unwrap();
        assert!(push("child.retry", json!({"role":"tester","previous_steps":1})).is_err());
        assert!(push("run.finished", json!({"steps":2,"usage":usage})).is_err());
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
