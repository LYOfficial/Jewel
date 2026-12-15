// SPDX-License-Identifier: GPL-3.0-or-later
//! Reconstruct edits from the pinned tree and this attempt's validated call pairs.
//! Never fetch a moving worktree after the fact: it may already contain later edits.
use super::*;
use sha2::{Digest, Sha256};

const LIMIT: usize = 128 * 1024;

#[derive(Default)]
pub(super) struct Playback {
    pending: Option<(String, String, serde_json::Map<String, Value>)>,
    // None means an earlier mutation cannot be reproduced. Do not fall back to HEAD.
    files: HashMap<(String, String), Option<String>>,
    used: usize,
}

pub(super) struct Change {
    pub path: String,
    pub snapshot: Option<Value>,
}

fn normalized(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn safe(text: &str, secrets: &[String]) -> bool {
    text.len() <= LIMIT
        && !text.contains(['\0'])
        && !text.contains("[REDACTED]")
        && !jewel_agent_bridge::sensitive(text, secrets)
}

impl Playback {
    pub(super) async fn observe(
        &mut self,
        event: &WireEvent,
        endpoint: &Endpoint,
        base: &str,
        secrets: &[String],
    ) -> Result<Option<Change>> {
        match event {
            WireEvent::Requested {
                name,
                args,
                call_id,
            } if matches!(name.as_str(), "write" | "edit") => {
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .context("missing edit path")?;
                ensure!(allowed_path(path), "invalid edit path");
                let role = if endpoint.tester_harness.is_some() {
                    call_id
                        .as_deref()
                        .and_then(|id| id.split_once(':'))
                        .context("missing child role")?
                        .0
                } else {
                    "coder"
                };
                self.pending = Some((role.into(), path.into(), args.clone()));
            }
            WireEvent::Result { result, name, .. } => {
                let Some((role, path, args)) = self
                    .pending
                    .take()
                    .filter(|_| result.get("error").is_none())
                else {
                    return Ok(None);
                };
                let key = (role.clone(), path.clone());
                let mut change = Change {
                    path: path.clone(),
                    snapshot: None,
                };
                let previous = self.files.insert(key.clone(), None);
                if name == "write" {
                    if let Some(content) = args
                        .get("content")
                        .and_then(Value::as_str)
                        .filter(|s| result == &path && safe(s, secrets))
                    {
                        self.files.insert(key, Some(normalized(content)));
                    }
                } else if result["sha256"].is_string()
                    && result["path"] == path
                    && self.used < 4 * 1024 * 1024
                {
                    let before = match previous {
                        Some(text) => text,
                        None => {
                            let (repo, oid, file) =
                                (endpoint.repo.clone(), base.to_owned(), path.clone());
                            tokio::task::spawn_blocking(move || {
                                read_edit_snapshot(&repo, &oid, &file, LIMIT)
                                    .ok()
                                    .map(|(_, text)| normalized(&text))
                            })
                            .await
                            .ok()
                            .flatten()
                        }
                    };
                    if let Some((content, ranges)) =
                        before.and_then(|text| replay(&text, &args, result, secrets))
                    {
                        let snapshot = json!({"attempt":endpoint.attempt, "base":base, "role":role, "path":path, "content":content, "ranges":ranges, "sha256":result["sha256"]});
                        self.used += snapshot.to_string().len();
                        if self.used <= 4 * 1024 * 1024 {
                            self.files.insert(key, Some(content));
                            change.snapshot = Some(snapshot);
                        }
                    }
                }
                return Ok(Some(change));
            }
            _ => (),
        }
        Ok(None)
    }
}

// One-based inclusive ranges in the resulting file. An empty replacement
// anchors the deletion to the nearest remaining line, including at EOF.
fn replay(
    before: &str,
    args: &serde_json::Map<String, Value>,
    result: &Value,
    secrets: &[String],
) -> Option<(String, Vec<[usize; 2]>)> {
    let old = args.get("old")?.as_str()?;
    let new = args.get("new")?.as_str()?;
    let count = result["replacements"].as_u64()?;
    if old.is_empty()
        || !(1..=1024).contains(&count)
        || args.get("count").map_or(Some(1), Value::as_u64) != Some(count)
        || ![before, old, new].iter().all(|text| safe(text, secrets))
        || new.contains('\r')
    {
        return None;
    }
    let mut text = String::new();
    let mut rest = before;
    let mut line = 1;
    let mut ranges = Vec::new();
    for _ in 0..count {
        let (prefix, remaining) = rest.split_once(old)?;
        if text.len() + prefix.len() + new.len() > LIMIT {
            return None;
        }
        text.push_str(prefix);
        text.push_str(new);
        line += prefix.matches('\n').count();
        if old != new {
            let mut left = old.split_inclusive('\n').collect::<Vec<_>>();
            let mut right = new.split_inclusive('\n').collect::<Vec<_>>();
            while !left.is_empty() && left.last() == right.last() {
                left.pop();
                right.pop();
            }
            let common = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
            ranges.push([
                line + common,
                line + right.len().saturating_sub(1).max(common),
            ]);
        }
        line += new.matches('\n').count();
        rest = remaining;
    }
    text.push_str(rest);
    if !safe(&text, secrets) || result["sha256"] != hex::encode(Sha256::digest(text.as_bytes())) {
        return None;
    }
    let last = text.lines().count();
    if last == 0 {
        ranges.clear();
    }
    for range in &mut ranges {
        *range = range.map(|n| n.min(last));
    }
    Some((text, ranges))
}

#[test]
fn edits_require_exact_readback_and_safe_complete_text() {
    let check = |before: &str, old: &str, new: &str, count: usize, after: &str| {
        let args = json!({"old":old,"new":new,"count":count});
        let result =
            json!({"replacements":count,"sha256":hex::encode(Sha256::digest(after.as_bytes()))});
        replay(
            before,
            args.as_object().unwrap(),
            &result,
            &["private-marker".into()],
        )
    };
    let before = normalized("标题\r\nx\r\nx\ry\n");
    assert_eq!(
        check(&before, "x", "a\nb", 2, "标题\na\nb\na\nb\ny\n")
            .unwrap()
            .1,
        [[2, 3], [4, 5]]
    );
    assert_eq!(
        check(&before, "x\nx\ny", "x\nz\ny", 1, "标题\nx\nz\ny\n")
            .unwrap()
            .1,
        [[3, 3]]
    );
    assert_eq!(
        check(&before, "y\n", "", 1, "标题\nx\nx\n").unwrap().1,
        [[3, 3]]
    );
    assert!(check(&before, "x", "a", 1, "wrong").is_none());
    assert!(check(&before, "x", "a", 3, "标题\na\na\ny\n").is_none());
    assert!(check("password=test", "test", "x", 1, "password=x").is_none());
    assert!(check("private-", "-", "-marker", 1, "private-marker").is_none());
    assert!(check("abc", "abc", "[REDACTED]", 1, "[REDACTED]").is_none());
    assert!(check("xx", "x", &"a".repeat(LIMIT), 2, &"a".repeat(2 * LIMIT)).is_none());
}
