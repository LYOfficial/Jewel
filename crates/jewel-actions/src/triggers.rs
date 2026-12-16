// SPDX-License-Identifier: GPL-3.0-or-later
//! An ordered filter applies separately to each changed path, not to the PR as a whole.
use crate::WorkflowError;
use serde::{de::Error, Deserialize, Deserializer};
use serde_yaml::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Triggers {
    One(String),
    Many(Vec<String>),
    Map(BTreeMap<String, Vec<String>>, Option<String>),
}

// Omitting `on` is allowed for a directly submitted workflow. Explicit null is not.
pub(super) fn present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Triggers>, D::Error> {
    Triggers::deserialize(deserializer).map(Some)
}

// A null event configuration is valid, but an explicit null paths filter is not.
// Parse via Value to reject duplicate mapping keys and non-string scalars.
impl<'de> Deserialize<'de> for Triggers {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let strings = |items: Vec<Value>| {
            items
                .into_iter()
                .map(|v| match v {
                    Value::String(s) => Ok(s),
                    _ => Err(D::Error::custom(
                        "expected a string in workflow trigger list",
                    )),
                })
                .collect::<Result<Vec<_>, _>>()
        };
        match Value::deserialize(deserializer)? {
            Value::String(name) => Ok(Self::One(name)),
            Value::Sequence(items) => Ok(Self::Many(strings(items)?)),
            Value::Mapping(events) => {
                let mut map = BTreeMap::new();
                let mut cron = None;
                for (name, config) in events {
                    let Value::String(name) = name else {
                        return Err(D::Error::custom("expected a workflow event name"));
                    };
                    if name == "schedule" {
                        let text = config.as_sequence().filter(|v| v.len() == 1)
                            .and_then(|v| v[0].as_mapping()).filter(|m| m.len() == 1)
                            .and_then(|m| m.get("cron")).and_then(Value::as_str)
                            .filter(|s| jewel_core::Schedule::parse(s).is_some())
                            .ok_or_else(|| D::Error::custom("schedule requires one UTC cron: minute (* or */1–59 or 0–59), hour (* or 0–23), then * * *"))?;
                        cron = Some(text.to_owned());
                        map.insert(name, Vec::new());
                        continue;
                    }
                    let paths = match config {
                        Value::Null => Vec::new(),
                        Value::Mapping(fields) if fields.is_empty() => Vec::new(),
                        Value::Mapping(mut fields)
                            if fields.len() == 1
                                && matches!(name.as_str(), "push" | "pull_request") =>
                        {
                            match fields.remove("paths") {
                                Some(Value::Sequence(items)) if !items.is_empty() => {
                                    strings(items)?
                                }
                                _ => {
                                    return Err(D::Error::custom(format!(
                                        "only a nonempty {name}.paths list is supported"
                                    )))
                                }
                            }
                        }
                        _ => {
                            return Err(D::Error::custom(format!(
                                "unsupported {name} trigger configuration"
                            )))
                        }
                    };
                    map.insert(name, paths);
                }
                Ok(Self::Map(map, cron))
            }
            _ => Err(D::Error::custom("expected an event name, list or map")),
        }
    }
}

impl Triggers {
    pub fn cron(&self) -> Option<&str> {
        match self {
            Self::Map(_, cron) => cron.as_deref(),
            _ => None,
        }
    }

    pub(super) fn validate(&self) -> Result<(), WorkflowError> {
        let names: Vec<_> = match self {
            Self::One(name) => vec![name],
            Self::Many(items) => items.iter().collect(),
            Self::Map(entries, _) => entries.keys().collect(),
        };
        if names.is_empty() || names.iter().collect::<BTreeSet<_>>().len() != names.len() {
            return Err(WorkflowError::InvalidYaml(
                "empty or repeated trigger".into(),
            ));
        }
        for name in names {
            if name == "schedule" && self.cron().is_some() {
                continue;
            }
            if !matches!(
                name.as_str(),
                "push" | "pull_request" | "workflow_dispatch" | "jewel.merged" | "jewel.run"
            ) {
                return Err(WorkflowError::UnsupportedTrigger(name.clone()));
            }
            if let Self::Map(entries, _) = self {
                let paths = &entries[name];
                if !paths.is_empty()
                    && (paths.len() > 64
                        || !paths.iter().any(|p| !p.starts_with('!'))
                        || !paths.iter().all(|p| valid_pattern(p)))
                {
                    return Err(WorkflowError::InvalidYaml(format!(
                        "invalid or unsupported {name}.paths filter"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn contains(&self, event: &str) -> bool {
        match self {
            Self::One(name) => name == event,
            Self::Many(entries) => entries.iter().any(|name| name == event),
            Self::Map(entries, _) => entries.contains_key(event),
        }
    }

    pub fn matches(&self, event: &str, paths: &[String]) -> bool {
        match self {
            Self::Map(entries, _) => entries
                .get(event)
                .is_some_and(|patterns| changed_paths_match(patterns, paths)),
            _ => self.contains(event),
        }
    }
}

fn valid_pattern(pattern: &str) -> bool {
    let pattern = pattern.strip_prefix('!').unwrap_or(pattern);
    pattern.len() <= 256
        && !pattern.starts_with('!')
        && !pattern.chars().any(char::is_control)
        && !pattern.contains(['[', ']', '?', '\\', '{', '}'])
        && pattern
            .split('/')
            .all(|p| !matches!(p, "" | "." | "..") && (p == "**" || !p.contains("**")))
}

pub fn changed_paths_match(patterns: &[String], paths: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    let filters: Vec<_> = patterns
        .iter()
        .rev()
        .map(|p| {
            let positive = !p.starts_with('!');
            let parts = p
                .strip_prefix('!')
                .unwrap_or(p)
                .split('/')
                .collect::<Vec<_>>();
            (positive, parts)
        })
        .collect();
    paths.iter().any(|path| {
        let parts = path.split('/').collect::<Vec<_>>();
        filters
            .iter()
            .find(|(_, pattern)| matches_path(pattern, &parts))
            .is_some_and(|(positive, _)| *positive)
    })
}

// Retry only the last globstar. A single '*' never consumes a slash.
fn matches_path(pattern: &[&str], parts: &[&str]) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut retry = None;
    while i < parts.len() {
        if pattern.get(p) == Some(&"**") {
            p += 1;
            retry = Some((p, i));
        } else if pattern.get(p).is_some_and(|piece| segment(piece, parts[i])) {
            i += 1;
            p += 1;
        } else if let Some((next, start)) = retry {
            p = next;
            i = start + 1;
            retry = Some((p, i));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|part| *part == "**")
}

fn segment(pattern: &str, value: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == value;
    };
    let Some(mut tail) = value.strip_prefix(prefix) else {
        return false;
    };
    let mut parts = rest.split('*');
    let suffix = parts.next_back().unwrap();
    let Some(middle) = tail.strip_suffix(suffix) else {
        return false;
    };
    tail = middle;
    for part in parts {
        let Some((_, remaining)) = tail.split_once(part) else {
            return false;
        };
        tail = remaining;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_workflow;

    #[test]
    fn pr_paths_use_ordered_exclusions_and_segment_boundaries() {
        let yaml="on:\n  pull_request:\n    paths: ['src/**/*.rs', '!src/**/gen/**', 'src/gen/keep.rs']\n  workflow_dispatch:\njobs: {a: {steps: [{run: echo ok}]}}";
        let filters = parse_workflow(yaml).unwrap().triggers.unwrap();
        assert!(filters.matches("workflow_dispatch", &[]));
        assert!(!filters.matches("push", &["src/lib.rs".into()]));
        assert!(!filters.matches("pull_request", &[]));
        for path in [
            "src/lib.rs",
            "src/a/b/lib.rs",
            "src/gen/keep.rs",
            "src/代码.rs",
        ] {
            assert!(filters.matches("pull_request", &[path.into(), "src/gen/t.rs".into()]));
        }
        for path in [
            "src/gen/foo.rs",
            "src/a/gen/t.rs",
            "src/a/lib.txt",
            "other/src/lib.rs",
        ] {
            assert!(!filters.matches("pull_request", &[path.into()]));
        }
        assert!(!changed_paths_match(
            &["src/*.rs".into()],
            &["src/a/lib.rs".into()]
        ));
        assert!(!segment("abc*bc", "abc"));
        assert!(segment("a*b*c", "azbc"));
    }

    #[test]
    fn schedule_is_explicit_and_independent_of_path_filters() {
        let parse = |on: &str| {
            parse_workflow(&format!(
                "on: {on}\njobs: {{a: {{steps: [{{run: echo ok}}]}}}}"
            ))
        };
        let triggers =
            parse("{schedule: [{cron: '*/15 4 * * *'}], pull_request: {paths: ['src/*']}}")
                .unwrap()
                .triggers
                .unwrap();
        assert_eq!(triggers.cron(), Some("*/15 4 * * *"));
        assert!(!triggers.matches("pull_request", &["README".into()]));
        for on in [
            "schedule",
            "[push, schedule]",
            "{schedule: null}",
            "{schedule: []}",
            "{schedule: {cron: '* * * * *'}}",
            "{schedule: [{cron: '* * * * *', zone: UTC}]}",
            "{schedule: [{cron: '* * * * *'}, {cron: '2 * * * *'}]}",
        ] {
            assert!(parse(on).is_err(), "{on}");
        }
        for cron in [
            "*/0 * * * *",
            "*/60 * * * *",
            "60 * * * *",
            "0 24 * * *",
            "* * * * 1",
            "@daily",
            "0 * * * * *",
            "+1 * * * *",
        ] {
            assert!(
                parse(&format!("{{schedule: [{{cron: '{cron}'}}]}}")).is_err(),
                "{cron}"
            );
        }
    }

    #[test]
    fn invalid_filters_never_turn_into_unconditional_triggers() {
        for trigger in [
            "",
            "null",
            "{}",
            "[]",
            "[push, push]",
            "[push, {}]",
            "{push: {path: ['a']}}",
            "{pull_request: {paths: []}}",
            "{pull_request: {paths: null}}",
            "{pull_request: {paths: [42]}}",
            "{pull_request: {paths: ['a']}, pull_request: null}",
            "{pull_request: {paths: ['a'], paths: ['b']}}",
            "{pull_request: {paths: ['!src/**']}}",
            "{pull_request: {paths: ['src/**.rs']}}",
            "{workflow_dispatch: {paths: ['src/**']}}",
            "{pull_request: {paths: 'abc'}}",
        ] {
            assert!(
                parse_workflow(&format!(
                    "on: {trigger}\njobs: {{a: {{steps: [{{run: echo ok}}]}}}}"
                ))
                .is_err(),
                "{trigger}"
            );
        }
    }
}
