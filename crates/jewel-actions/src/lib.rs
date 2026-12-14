// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline-safe workflow parsing and deployment policy primitives.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum JobKind {
    Presubmit,
    Postsubmit,
    Periodic,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Workflow {
    pub name: Option<String>,
    #[serde(rename = "on")]
    pub triggers: Option<serde_yaml::Value>,
    pub jobs: BTreeMap<String, Job>,
    #[serde(default)]
    pub permissions: Option<serde_yaml::Value>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct JobStrategy {
    #[serde(default)]
    pub matrix: Option<serde_yaml::Value>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Job {
    pub needs: Option<Needs>,
    #[serde(rename = "runs-on", alias = "runs_on")]
    pub runs_on: Option<String>,
    pub steps: Vec<Step>,
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub matrix: Option<serde_yaml::Value>,
    #[serde(default)]
    pub strategy: Option<JobStrategy>,
    #[serde(rename = "if", default)]
    pub condition: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Needs {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Step {
    pub name: Option<String>,
    pub run: Option<String>,
    pub uses: Option<String>,
    pub env: Option<BTreeMap<String, String>>,
    #[serde(rename = "if", default)]
    pub condition: Option<String>,
    #[serde(default)]
    pub with: Option<BTreeMap<String, serde_yaml::Value>>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum WorkflowError {
    #[error("workflow YAML is invalid: {0}")]
    InvalidYaml(String),
    #[error("workflow must define at least one job")]
    NoJobs,
    #[error("job `{0}` must define steps")]
    NoSteps(String),
    #[error("step `{step}` in job `{job}` has neither run nor uses")]
    EmptyStep { job: String, step: usize },
    #[error("unsupported action `{0}`")]
    UnsupportedAction(String),
    #[error("unsupported workflow trigger `{0}`")]
    UnsupportedTrigger(String),
    #[error("job dependency cycle involving `{0}`")]
    DependencyCycle(String),
    #[error("job `{job}` depends on unknown job `{dependency}`")]
    UnknownDependency { job: String, dependency: String },
    #[error("job {job} matrix must be a mapping")]
    InvalidMatrix { job: String },
    #[error("job {job} matrix axis {axis} must be a non-empty list of scalar values")]
    InvalidMatrixAxis { job: String, axis: String },
    #[error("job {job} matrix contains too many combinations")]
    MatrixTooLarge { job: String },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct JobInstance {
    pub key: String,
    pub matrix: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorkflowJobPlan {
    pub job_name: String,
    pub needs: Vec<String>,
    pub runs_on: Option<String>,
    pub env: BTreeMap<String, String>,
    pub condition: Option<String>,
    pub instances: Vec<JobInstance>,
}

pub fn parse_workflow(source: &str) -> Result<Workflow, WorkflowError> {
    let workflow: Workflow =
        serde_yaml::from_str(source).map_err(|e| WorkflowError::InvalidYaml(e.to_string()))?;
    if workflow.jobs.is_empty() {
        return Err(WorkflowError::NoJobs);
    }
    validate_triggers(workflow.triggers.as_ref())?;
    for (job_name, job) in &workflow.jobs {
        if let Some(needs) = &job.needs {
            let dependencies: Vec<&str> = match needs {
                Needs::One(name) => vec![name.as_str()],
                Needs::Many(names) => names.iter().map(String::as_str).collect(),
            };
            for dependency in dependencies {
                if !workflow.jobs.contains_key(dependency) {
                    return Err(WorkflowError::UnknownDependency {
                        job: job_name.clone(),
                        dependency: dependency.to_owned(),
                    });
                }
            }
        }
    }
    for (job_name, job) in &workflow.jobs {
        if job.steps.is_empty() {
            return Err(WorkflowError::NoSteps(job_name.clone()));
        }
        for (index, step) in job.steps.iter().enumerate() {
            if step.run.is_none() && step.uses.is_none() {
                return Err(WorkflowError::EmptyStep {
                    job: job_name.clone(),
                    step: index,
                });
            }
            if let Some(action) = &step.uses {
                if action != "actions/checkout" && !action.starts_with("actions/checkout@") {
                    return Err(WorkflowError::UnsupportedAction(action.clone()));
                }
            }
        }
    }
    Ok(workflow)
}

fn validate_triggers(value: Option<&serde_yaml::Value>) -> Result<(), WorkflowError> {
    let Some(value) = value else {
        return Ok(());
    };
    let allowed = [
        "push",
        "pull_request",
        "workflow_dispatch",
        "schedule",
        "jewel.merged",
        "jewel.run",
    ];
    let keys: Vec<&str> = match value {
        serde_yaml::Value::String(name) => vec![name.as_str()],
        serde_yaml::Value::Mapping(mapping) => mapping
            .keys()
            .filter_map(serde_yaml::Value::as_str)
            .collect(),
        serde_yaml::Value::Sequence(items) => {
            items.iter().filter_map(serde_yaml::Value::as_str).collect()
        }
        serde_yaml::Value::Null => return Ok(()),
        _ => {
            return Err(WorkflowError::InvalidYaml(
                "workflow trigger must be a string, list, or map".into(),
            ))
        }
    };
    if let Some(name) = keys.into_iter().find(|name| !allowed.contains(name)) {
        return Err(WorkflowError::UnsupportedTrigger(name.to_owned()));
    }
    Ok(())
}

/// Return jobs in deterministic dependency order and reject cycles.
pub fn execution_order(workflow: &Workflow) -> Result<Vec<String>, WorkflowError> {
    fn visit(
        name: &str,
        workflow: &Workflow,
        visiting: &mut Vec<String>,
        visited: &mut std::collections::BTreeSet<String>,
        order: &mut Vec<String>,
    ) -> Result<(), WorkflowError> {
        if visited.contains(name) {
            return Ok(());
        }
        if visiting.iter().any(|item| item == name) {
            return Err(WorkflowError::DependencyCycle(name.to_owned()));
        }
        visiting.push(name.to_owned());
        if let Some(needs) = workflow.jobs[name].needs.as_ref() {
            let dependencies: Vec<&str> = match needs {
                Needs::One(value) => vec![value.as_str()],
                Needs::Many(values) => values.iter().map(String::as_str).collect(),
            };
            for dependency in dependencies {
                visit(dependency, workflow, visiting, visited, order)?;
            }
        }
        visiting.pop();
        visited.insert(name.to_owned());
        order.push(name.to_owned());
        Ok(())
    }

    let mut visiting = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut order = Vec::new();
    for name in workflow.jobs.keys() {
        visit(name, workflow, &mut visiting, &mut visited, &mut order)?;
    }
    Ok(order)
}

/// Expand a workflow into deterministic, persistable job instances.
pub fn build_job_plan(workflow: &Workflow) -> Result<Vec<WorkflowJobPlan>, WorkflowError> {
    execution_order(workflow)?
        .into_iter()
        .map(|job_name| {
            let job = &workflow.jobs[&job_name];
            let needs = match job.needs.as_ref() {
                Some(Needs::One(value)) => vec![value.clone()],
                Some(Needs::Many(values)) => values.clone(),
                None => Vec::new(),
            };
            Ok(WorkflowJobPlan {
                job_name: job_name.clone(),
                needs,
                runs_on: job.runs_on.clone(),
                env: job.env.clone().unwrap_or_default(),
                condition: job.condition.clone(),
                instances: expand_matrix(
                    &job_name,
                    job.strategy
                        .as_ref()
                        .and_then(|strategy| strategy.matrix.as_ref())
                        .or(job.matrix.as_ref()),
                )?,
            })
        })
        .collect()
}

fn scalar_value(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Bool(value) => Some(value.to_string()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

fn map_values(value: &serde_yaml::Value) -> Option<BTreeMap<String, String>> {
    let serde_yaml::Value::Mapping(mapping) = value else {
        return None;
    };
    mapping
        .iter()
        .map(|(key, value)| Some((key.as_str()?.to_owned(), scalar_value(value)?)))
        .collect()
}

fn matrix_instance_key(job_name: &str, matrix: &BTreeMap<String, String>) -> String {
    if matrix.is_empty() {
        return job_name.to_owned();
    }
    let values = matrix
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    format!("{job_name}[{values}]")
}

fn expand_matrix(
    job_name: &str,
    matrix: Option<&serde_yaml::Value>,
) -> Result<Vec<JobInstance>, WorkflowError> {
    let Some(matrix) = matrix else {
        return Ok(vec![JobInstance {
            key: job_name.to_owned(),
            matrix: BTreeMap::new(),
        }]);
    };
    let serde_yaml::Value::Mapping(mapping) = matrix else {
        return Err(WorkflowError::InvalidMatrix {
            job: job_name.to_owned(),
        });
    };
    let mut axes = BTreeMap::<String, Vec<String>>::new();
    let mut include = Vec::<BTreeMap<String, String>>::new();
    let mut exclude = Vec::<BTreeMap<String, String>>::new();
    for (key, value) in mapping {
        let Some(key) = key.as_str() else {
            return Err(WorkflowError::InvalidMatrix {
                job: job_name.to_owned(),
            });
        };
        if key == "include" || key == "exclude" {
            let serde_yaml::Value::Sequence(items) = value else {
                return Err(WorkflowError::InvalidMatrix {
                    job: job_name.to_owned(),
                });
            };
            let target = if key == "include" {
                &mut include
            } else {
                &mut exclude
            };
            for item in items {
                let Some(item) = map_values(item) else {
                    return Err(WorkflowError::InvalidMatrix {
                        job: job_name.to_owned(),
                    });
                };
                target.push(item);
            }
            continue;
        }
        let serde_yaml::Value::Sequence(values) = value else {
            return Err(WorkflowError::InvalidMatrixAxis {
                job: job_name.to_owned(),
                axis: key.to_owned(),
            });
        };
        let values = values.iter().map(scalar_value).collect::<Option<Vec<_>>>();
        let Some(values) = values.filter(|values| !values.is_empty()) else {
            return Err(WorkflowError::InvalidMatrixAxis {
                job: job_name.to_owned(),
                axis: key.to_owned(),
            });
        };
        axes.insert(key.to_owned(), values);
    }

    let mut combinations = vec![BTreeMap::new()];
    for (axis, values) in axes {
        let mut next = Vec::new();
        for current in &combinations {
            for value in &values {
                let mut item = current.clone();
                item.insert(axis.clone(), value.clone());
                next.push(item);
                if next.len() > 256 {
                    return Err(WorkflowError::MatrixTooLarge {
                        job: job_name.to_owned(),
                    });
                }
            }
        }
        combinations = next;
    }
    combinations.retain(|item| {
        !exclude.iter().any(|excluded| {
            excluded
                .iter()
                .all(|(key, value)| item.get(key) == Some(value))
        })
    });
    for item in include {
        if !combinations.iter().any(|current| current == &item) {
            combinations.push(item);
        }
    }
    if combinations.is_empty() {
        return Err(WorkflowError::InvalidMatrix {
            job: job_name.to_owned(),
        });
    }
    let mut seen = BTreeSet::new();
    Ok(combinations
        .into_iter()
        .map(|matrix| JobInstance {
            key: matrix_instance_key(job_name, &matrix),
            matrix,
        })
        .filter(|instance| seen.insert(instance.key.clone()))
        .collect())
}

pub fn changed_paths_match(patterns: &[String], changed_paths: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    changed_paths.iter().any(|path| {
        patterns.iter().any(|pattern| {
            let pattern = pattern.replace("**", "*");
            wildcard_match(&pattern, path)
        })
    })
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == value;
    }
    if !value.starts_with(parts[0]) || !value.ends_with(parts[parts.len() - 1]) {
        return false;
    }
    let mut cursor = parts[0].len();
    for part in parts.iter().skip(1).take(parts.len().saturating_sub(2)) {
        let Some(offset) = value[cursor..].find(part) else {
            return false;
        };
        cursor += offset + part.len();
    }
    true
}

pub fn workflow_paths() -> [&'static str; 3] {
    [".jewel/workflows", ".gitea/workflows", ".github/workflows"]
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum DeployStrategy {
    Compose,
    Systemd,
    Script,
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum HealthCheck {
    Http,
    Tcp,
    Command,
}
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct DeploymentSpec {
    pub strategy: DeployStrategy,
    pub health_check: HealthCheck,
    pub retries: u8,
    pub stable_successes: u8,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum TransportStrategy {
    Registry,
    GitBuild,
    Relay,
}

pub fn choose_transport(
    bytes: u64,
    round_trip_ms: u32,
    throughput_bytes_per_second: u64,
) -> TransportStrategy {
    if bytes >= 50 * 1024 * 1024 && throughput_bytes_per_second > 0 {
        TransportStrategy::Registry
    } else if bytes <= 10 * 1024 * 1024 && round_trip_ms <= 250 {
        TransportStrategy::GitBuild
    } else {
        TransportStrategy::Relay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_run_and_checkout_steps() {
        let workflow = parse_workflow("name: CI\non: push\njobs:\n  test:\n    runs_on: linux\n    steps:\n      - uses: actions/checkout@v4\n      - run: cargo test\n").unwrap();
        assert_eq!(workflow.jobs["test"].steps.len(), 2);
    }
    #[test]
    fn rejects_unknown_actions_instead_of_ignoring_them() {
        let error = parse_workflow("jobs:\n  test:\n    steps:\n      - uses: evil/action@v1\n")
            .unwrap_err();
        assert!(matches!(error, WorkflowError::UnsupportedAction(_)));
    }

    #[test]
    fn parses_standard_runs_on_and_orders_dependencies() {
        let workflow = parse_workflow(
            "name: CI\non: pull_request\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n  package:\n    needs: build\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo build\n",
        )
        .unwrap();
        assert_eq!(
            workflow.jobs["build"].runs_on.as_deref(),
            Some("ubuntu-latest")
        );
        assert_eq!(
            execution_order(&workflow).unwrap(),
            vec!["build", "package"]
        );
    }

    #[test]
    fn rejects_unknown_trigger_and_matches_changed_paths() {
        let error = parse_workflow("on: mystery\njobs:\n  test:\n    steps:\n      - run: true\n")
            .unwrap_err();
        assert!(matches!(error, WorkflowError::UnsupportedTrigger(_)));
        assert!(changed_paths_match(
            &["src/*.rs".into()],
            &["src/lib.rs".into()]
        ));
        assert_eq!(choose_transport(100, 30, 1000), TransportStrategy::GitBuild);
        assert_eq!(
            choose_transport(100 * 1024 * 1024, 300, 1000),
            TransportStrategy::Registry
        );
    }

    #[test]
    fn expands_matrix_in_dependency_order() {
        let workflow = parse_workflow(
            "name: CI\non: pull_request\njobs:\n  test:\n    needs: build\n    strategy:\n      matrix:\n        rust: [stable, beta]\n    steps:\n      - run: cargo test\n  build:\n    steps:\n      - run: cargo build\n",
        )
        .unwrap();
        let plan = build_job_plan(&workflow).unwrap();
        assert_eq!(plan[0].job_name, "build");
        assert_eq!(plan[1].job_name, "test");
        assert_eq!(plan[1].instances.len(), 2);
    }

    #[test]
    fn expands_legacy_matrix_and_applies_exclude_and_include() {
        let workflow = parse_workflow(
            "jobs:\n  test:\n    matrix:\n      os: [linux, windows]\n      rust: [stable, beta]\n      exclude:\n        - os: windows\n          rust: beta\n      include:\n        - os: macos\n          rust: stable\n    steps:\n      - run: true\n",
        )
        .unwrap();
        let plan = build_job_plan(&workflow).unwrap();
        let instances = &plan[0].instances;
        assert_eq!(instances.len(), 4);
        assert!(instances
            .iter()
            .any(|item| item.key == "test[os=macos,rust=stable]"));
        assert!(!instances
            .iter()
            .any(|item| item.key == "test[os=windows,rust=beta]"));
    }

    #[test]
    fn rejects_non_scalar_matrix_values() {
        let workflow = parse_workflow(
            "jobs:\n  test:\n    matrix:\n      os: [[linux]]\n    steps:\n      - run: true\n",
        )
        .unwrap();
        assert!(matches!(
            build_job_plan(&workflow),
            Err(WorkflowError::InvalidMatrixAxis { .. })
        ));
    }
}
