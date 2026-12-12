// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline-safe workflow parsing and deployment policy primitives.

use serde::Deserialize;
use std::collections::BTreeMap;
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
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Job {
    pub needs: Option<Needs>,
    pub runs_on: Option<String>,
    pub steps: Vec<Step>,
    pub env: Option<BTreeMap<String, String>>,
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
}

pub fn parse_workflow(source: &str) -> Result<Workflow, WorkflowError> {
    let workflow: Workflow =
        serde_yaml::from_str(source).map_err(|e| WorkflowError::InvalidYaml(e.to_string()))?;
    if workflow.jobs.is_empty() {
        return Err(WorkflowError::NoJobs);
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
}
