// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline-safe workflow parsing and deployment policy primitives.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

mod plan;
mod triggers;
pub use plan::{build_job_plan, WorkflowJobPlan};
pub use triggers::{changed_paths_match, Triggers};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum JobKind {
    Presubmit,
    Postsubmit,
    Periodic,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub name: Option<String>,
    #[serde(rename = "timeout-minutes", default = "workflow_timeout")]
    pub timeout_minutes: i64,
    #[serde(rename = "on", default, deserialize_with = "triggers::present")]
    pub triggers: Option<Triggers>,
    pub jobs: BTreeMap<String, Job>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub permissions: Option<serde_yaml::Value>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct JobStrategy {
    #[serde(default)]
    pub matrix: Option<serde_yaml::Value>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub name: Option<String>,
    #[serde(rename = "timeout-minutes", default = "job_timeout")]
    pub timeout_minutes: i64,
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
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Needs {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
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
    #[error("workflow exceeds 256 jobs after matrix expansion")]
    TooManyJobs,
    #[error("expanded workflow exceeds the plan size limit")]
    PlanTooLarge,
    #[error("job `{job}`: {reason}")]
    Unsupported { job: String, reason: String },
    #[error("job `{0}` contains more than one actions/checkout step")]
    MultipleCheckout(String),
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct JobInstance {
    pub key: String,
    pub matrix: BTreeMap<String, String>,
}

fn workflow_timeout() -> i64 {
    jewel_core::MAX_WORKFLOW_MINUTES
}

fn job_timeout() -> i64 {
    jewel_core::DEFAULT_JOB_MINUTES
}

pub fn parse_workflow(source: &str) -> Result<Workflow, WorkflowError> {
    if source.len() > 256 * 1024 {
        return Err(WorkflowError::PlanTooLarge);
    }
    let workflow: Workflow =
        serde_yaml::from_str(source).map_err(|e| WorkflowError::InvalidYaml(e.to_string()))?;
    if workflow.jobs.is_empty() {
        return Err(WorkflowError::NoJobs);
    }
    if workflow.jobs.len() > 256 {
        return Err(WorkflowError::TooManyJobs);
    }
    let minutes = 1..=jewel_core::MAX_WORKFLOW_MINUTES;
    if !minutes.contains(&workflow.timeout_minutes) {
        return Err(WorkflowError::InvalidYaml(format!(
            "timeout-minutes must be in {minutes:?}"
        )));
    }
    if let Some(triggers) = &workflow.triggers {
        triggers.validate()?;
    }
    if workflow.permissions.is_some() {
        return Err(WorkflowError::InvalidYaml(
            "permissions are not supported".into(),
        ));
    }
    for (job_name, job) in &workflow.jobs {
        if !minutes.contains(&job.timeout_minutes) {
            return Err(WorkflowError::Unsupported {
                job: job_name.clone(),
                reason: format!("timeout-minutes must be in {minutes:?}"),
            });
        }
        if !identifier(job_name) || job_name.len() > 128 {
            return Err(WorkflowError::InvalidYaml("invalid job identifier".into()));
        }
        job.bindings(job_name, &workflow)?;
        if job.matrix.is_some() && job.strategy.as_ref().is_some_and(|s| s.matrix.is_some()) {
            return Err(WorkflowError::InvalidMatrix {
                job: job_name.clone(),
            });
        }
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
            if step.run.is_some() && (step.uses.is_some() || step.with.is_some())
                || step.run.as_ref().is_some_and(|s| s.trim().is_empty())
            {
                return Err(WorkflowError::Unsupported {
                    job: job_name.clone(),
                    reason: format!("step {index} requires a nonempty run or a single action"),
                });
            }
            if let Some(action) = &step.uses {
                if action != "actions/checkout"
                    && !action
                        .strip_prefix("actions/checkout@")
                        .is_some_and(identifier)
                {
                    return Err(WorkflowError::UnsupportedAction(action.clone()));
                }
                if let Some(inputs) = &step.with {
                    for (key, value) in inputs {
                        if !matches!(key.as_str(), "path" | "ref") || scalar_value(value).is_none()
                        {
                            return Err(WorkflowError::Unsupported {
                                job: job_name.clone(),
                                reason: format!("invalid or unsupported checkout input `{key}`"),
                            });
                        }
                    }
                }
            }
        }
    }
    Ok(workflow)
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

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

/// Only static, whole-value references are accepted. They are deliberately
/// separate from env and matrix expansion; ordinary plans have no bindings.
impl Job {
    pub fn bindings<'a>(
        &'a self,
        job: &str,
        workflow: &Workflow,
    ) -> Result<Vec<(&'a str, &'static str, &'a str)>, WorkflowError> {
        let invalid = || {
            WorkflowError::Unsupported {
            job: job.into(),
            reason: "secrets requires at most 16 distinct environment names mapped to ${{ secrets.NAME }} or ${{ vars.NAME }} in a jewel.merged workflow".into(),
        }
        };
        if self.secrets.is_empty() {
            return Ok(Vec::new());
        }
        if self.secrets.len() > 16
            || !workflow
                .triggers
                .as_ref()
                .is_some_and(|t| t.contains("jewel.merged"))
        {
            return Err(invalid());
        }
        self.secrets
            .iter()
            .map(|(key, value)| {
                let raw = value
                    .strip_prefix("${{")
                    .and_then(|v| v.strip_suffix("}}"))
                    .ok_or_else(invalid)?
                    .trim();
                let (kind, name) = match raw.split_once('.') {
                    Some(("secrets", name)) => ("secret", name),
                    Some(("vars", name)) => ("variable", name),
                    _ => return Err(invalid()),
                };
                if !jewel_core::workflow_value_name(key)
                    || !jewel_core::workflow_value_name(name)
                    || workflow.env.contains_key(key)
                    || self.env.as_ref().is_some_and(|e| e.contains_key(key))
                    || self
                        .steps
                        .iter()
                        .any(|s| s.env.as_ref().is_some_and(|e| e.contains_key(key)))
                {
                    return Err(invalid());
                }
                Ok((key.as_str(), kind, name))
            })
            .collect()
    }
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
        .map(|(key, value)| {
            format!(
                "{key}={}",
                value
                    .replace('%', "%25")
                    .replace(',', "%2C")
                    .replace('[', "%5B")
                    .replace(']', "%5D")
                    .replace('=', "%3D")
            )
        })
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
        let Some(key) = key.as_str().filter(|k| identifier(k) && k.len() <= 64) else {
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
                let Some(item) = map_values(item).filter(|item| {
                    !item.is_empty()
                        && item.len() <= 32
                        && item.iter().all(|(k, v)| {
                            identifier(k) && k.len() <= 64 && v.len() <= 1024 && !v.contains('\0')
                        })
                }) else {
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
        let Some(values) = values.filter(|values| {
            !values.is_empty()
                && values.iter().all(|v| v.len() <= 1024 && !v.contains('\0'))
                && axes.len() < 32
        }) else {
            return Err(WorkflowError::InvalidMatrixAxis {
                job: job_name.to_owned(),
                axis: key.to_owned(),
            });
        };
        axes.insert(key.to_owned(), values);
    }

    let mut combinations = if axes.is_empty() && !include.is_empty() {
        Vec::new()
    } else {
        vec![BTreeMap::new()]
    };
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
            if combinations.len() == 256 {
                return Err(WorkflowError::MatrixTooLarge {
                    job: job_name.to_owned(),
                });
            }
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

pub fn workflow_paths() -> [&'static str; 3] {
    [".jewel/workflows", ".gitea/workflows", ".github/workflows"]
}

/// Repository-local deployment configuration.  The parser intentionally keeps
/// the repository file declarative: commands are argv arrays and the planner
/// only emits a bounded set of node operations.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct JewelConfig {
    #[serde(default)]
    pub deploy: Option<DeployConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeployStrategy {
    Compose,
    Systemd,
    Script,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeployConfig {
    pub strategy: DeployStrategy,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default)]
    pub expose: Vec<Exposure>,
    #[serde(default)]
    pub project_dir: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub compose_file: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub commands: Vec<DeployCommandConfig>,
    #[serde(default)]
    pub rollback_commands: Vec<DeployCommandConfig>,
    #[serde(default)]
    pub health: Option<HealthCheckConfig>,
    #[serde(default)]
    pub rollback_health: Option<HealthCheckConfig>,
    #[serde(default = "default_deploy_timeout_seconds")]
    pub timeout_seconds: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct DeployCommandConfig {
    pub id: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

pub use jewel_core::HealthCheck as HealthCheckConfig;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Exposure {
    pub host: String,
    pub port: u16,
    pub tls: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GeneratedDeploymentPlan {
    pub strategy: DeployStrategy,
    pub require_approval: bool,
    pub expose: Vec<Exposure>,
    pub steps: Vec<DeployCommandConfig>,
    pub rollback_steps: Vec<DeployCommandConfig>,
    pub health: Option<HealthCheckConfig>,
    pub rollback_health: Option<HealthCheckConfig>,
    pub timeout_seconds: u64,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DeploymentConfigError {
    #[error("deployment YAML is invalid: {0}")]
    InvalidYaml(String),
    #[error("deployment configuration is missing the deploy section")]
    MissingDeploy,
    #[error("deployment field is invalid: {0}")]
    InvalidField(String),
}

const fn default_deploy_timeout_seconds() -> u64 {
    1_800
}

pub fn parse_deployment_config(
    source: &str,
) -> Result<GeneratedDeploymentPlan, DeploymentConfigError> {
    let config: JewelConfig = serde_yaml::from_str(source)
        .map_err(|error| DeploymentConfigError::InvalidYaml(error.to_string()))?;
    let deploy = config.deploy.ok_or(DeploymentConfigError::MissingDeploy)?;
    generate_deployment_plan(deploy)
}

pub fn generate_deployment_plan(
    config: DeployConfig,
) -> Result<GeneratedDeploymentPlan, DeploymentConfigError> {
    if config.timeout_seconds == 0 || config.timeout_seconds > 86_400 {
        return Err(DeploymentConfigError::InvalidField(
            "timeout_seconds must be between 1 and 86400".into(),
        ));
    }
    validate_commands(&config.commands, "commands")?;
    validate_commands(&config.rollback_commands, "rollback_commands")?;
    for check in config.health.iter().chain(&config.rollback_health) {
        check
            .validate()
            .map_err(|error| DeploymentConfigError::InvalidField(error.into()))?;
    }
    let mut hosts = std::collections::HashSet::new();
    for entry in &config.expose {
        if entry.host.is_empty()
            || entry.host.len() > 253
            || entry.port <= 1023
            || !hosts.insert(entry.host.trim_end_matches('.').to_ascii_lowercase())
            || hosts.len() > 32
        {
            return Err(DeploymentConfigError::InvalidField("deploy.expose".into()));
        }
    }
    let mut steps = Vec::new();
    match config.strategy {
        DeployStrategy::Compose => {
            let project_dir = config
                .project_dir
                .as_deref()
                .ok_or_else(|| missing_field("project_dir"))?;
            let project_name = config
                .project_name
                .as_deref()
                .ok_or_else(|| missing_field("project_name"))?;
            validate_absolute_path(project_dir, "project_dir")?;
            validate_identifier(project_name, "project_name")?;
            if project_name.starts_with('-') {
                return Err(DeploymentConfigError::InvalidField(
                    "invalid project_name".into(),
                ));
            }
            let mut prefix = vec![
                "docker".into(),
                "compose".into(),
                "--project-directory".into(),
                project_dir.into(),
                "--project-name".into(),
                project_name.into(),
            ];
            if let Some(file) = config.compose_file.as_deref() {
                validate_relative_path(file, "compose_file")?;
                prefix.extend([
                    "-f".into(),
                    format!("{}/{file}", project_dir.trim_end_matches('/')),
                ]);
            }
            steps.push(DeployCommandConfig {
                id: "pull".into(),
                command: [prefix.clone(), vec!["pull".into()]].concat(),
                environment: BTreeMap::new(),
            });
            let mut up = prefix;
            up.extend(["up".into(), "-d".into()]);
            if config.service.is_none() {
                up.push("--remove-orphans".into());
            }
            if let Some(service) = config.service.as_deref() {
                validate_identifier(service, "service")?;
                if service.starts_with('-') {
                    return Err(DeploymentConfigError::InvalidField(
                        "invalid service".into(),
                    ));
                }
                up.push(service.into());
            }
            steps.push(DeployCommandConfig {
                id: "switch".into(),
                command: up,
                environment: BTreeMap::new(),
            });
        }
        DeployStrategy::Systemd => {
            let unit = config
                .unit
                .as_deref()
                .ok_or_else(|| missing_field("unit"))?;
            validate_identifier(unit, "unit")?;
            steps.push(DeployCommandConfig {
                id: "restart".into(),
                command: vec!["systemctl".into(), "restart".into(), unit.into()],
                environment: BTreeMap::new(),
            });
        }
        DeployStrategy::Script => {
            if config.commands.is_empty() {
                return Err(DeploymentConfigError::InvalidField(
                    "script strategy requires commands".into(),
                ));
            }
        }
    }
    steps.extend(config.commands);
    Ok(GeneratedDeploymentPlan {
        strategy: config.strategy,
        require_approval: config.require_approval,
        expose: config.expose,
        steps,
        rollback_steps: config.rollback_commands,
        health: config.health,
        rollback_health: config.rollback_health,
        timeout_seconds: config.timeout_seconds,
    })
}

fn missing_field(field: &str) -> DeploymentConfigError {
    DeploymentConfigError::InvalidField(format!("{field} is required"))
}

fn validate_identifier(value: &str, field: &str) -> Result<(), DeploymentConfigError> {
    if value.is_empty()
        || value.len() > 128
        || !value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        return Err(DeploymentConfigError::InvalidField(format!(
            "{field} contains unsafe characters"
        )));
    }
    Ok(())
}

fn validate_absolute_path(value: &str, field: &str) -> Result<(), DeploymentConfigError> {
    if !value.starts_with('/') || value.contains(['\0', '\r', '\n']) {
        return Err(DeploymentConfigError::InvalidField(format!(
            "{field} must be an absolute POSIX path"
        )));
    }
    Ok(())
}

fn validate_relative_path(value: &str, field: &str) -> Result<(), DeploymentConfigError> {
    if value.is_empty()
        || value.starts_with('/')
        || value.contains(['\0', '\r', '\n'])
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(DeploymentConfigError::InvalidField(format!(
            "{field} must be a safe relative path"
        )));
    }
    Ok(())
}

fn validate_commands(
    commands: &[DeployCommandConfig],
    field: &str,
) -> Result<(), DeploymentConfigError> {
    if commands.len() > 64 {
        return Err(DeploymentConfigError::InvalidField(format!(
            "{field} contains too many commands"
        )));
    }
    for command in commands {
        validate_identifier(&command.id, "command id")?;
        if command.command.is_empty()
            || command.command.len() > 64
            || command
                .command
                .iter()
                .any(|argument| argument.is_empty() || argument.contains('\0'))
        {
            return Err(DeploymentConfigError::InvalidField(format!(
                "{field} contains an invalid argv command"
            )));
        }
        if command
            .environment
            .keys()
            .any(|key| key.is_empty() || key.contains(['=', '\0', '\r', '\n']))
        {
            return Err(DeploymentConfigError::InvalidField(format!(
                "{field} contains an invalid environment key"
            )));
        }
    }
    Ok(())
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
        let plan = build_job_plan(&workflow).unwrap();
        assert_eq!(plan[0].commands[0][0], "__jewel_checkout__");
        assert_eq!(plan[0].commands[1][0], "sh");
    }

    #[test]
    fn rejects_checkout_path_escape_and_duplicate_checkout() {
        let workflow = parse_workflow(
            "jobs:\n  test:\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          path: ../outside\n      - uses: actions/checkout@v4\n",
        )
        .unwrap();
        assert!(matches!(
            build_job_plan(&workflow),
            Err(WorkflowError::MultipleCheckout(_))
        ));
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
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[2].instance.key, "test[rust=beta]");
    }

    #[test]
    fn expands_legacy_matrix_and_applies_exclude_and_include() {
        let workflow = parse_workflow(
            "jobs:\n  test:\n    matrix:\n      os: [linux, windows]\n      rust: [stable, beta]\n      exclude:\n        - os: windows\n          rust: beta\n      include:\n        - os: macos\n          rust: stable\n    steps:\n      - run: true\n",
        )
        .unwrap();
        let plan = build_job_plan(&workflow).unwrap();
        let instances: Vec<_> = plan.iter().map(|item| &item.instance).collect();
        assert_eq!(instances.len(), 4);
        assert!(instances
            .iter()
            .any(|item| item.key == "test[os=macos,rust=stable]"));
        assert!(!instances
            .iter()
            .any(|item| item.key == "test[os=windows,rust=beta]"));
    }

    #[test]
    fn include_only_matrix_has_no_implicit_unconfigured_job() {
        let workflow = parse_workflow("jobs:\n  test:\n    strategy:\n      matrix:\n        include: [{os: linux}, {os: macos}]\n    steps: [{run: echo ok}]\n").unwrap();
        let plan = build_job_plan(&workflow).unwrap();
        let keys = plan
            .iter()
            .map(|i| i.instance.key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["test[os=linux]", "test[os=macos]"]);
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

    #[test]
    fn approval_is_opt_in_and_malformed_policy_never_enables_automatic_deployment() {
        let base = "deploy:\n  strategy: systemd\n  unit: app\n";
        assert!(!parse_deployment_config(base).unwrap().require_approval);
        let parse = |option: &str| parse_deployment_config(&format!("{base}  {option}\n"));
        assert!(parse("require_approval: true").unwrap().require_approval);
        assert!(!parse("require_approval: false").unwrap().require_approval);
        for option in [
            "require-approval: true",
            "require_approval: 'true'",
            "require_approval: null",
            "require_approval: 0",
            "require_approval: true\n  require_approval: false",
        ] {
            assert!(parse(option).is_err(), "{option}");
        }
    }

    #[test]
    fn generates_safe_compose_deployment_plan() {
        let plan = parse_deployment_config(
            "deploy:\n  strategy: compose\n  project_dir: /srv/acme\n  project_name: acme\n  health:\n    kind: http\n    host: 127.0.0.1\n    port: 8080\n    path: /healthz\n",
        )
        .unwrap();
        assert_eq!(plan.steps[0].command[0], "docker");
        assert_eq!(plan.steps[1].command.last().unwrap(), "--remove-orphans");
        let check = plan.health.unwrap();
        assert!(matches!(
            check.probe,
            jewel_core::HealthProbe::Http {
                expected_status: 200,
                ..
            }
        ));
        assert!(!check.requires_stability_policy());
    }

    #[test]
    fn parses_stability_policy_and_rejects_impossible_or_misspelled_checks() {
        let source = "deploy:\n  strategy: systemd\n  unit: app\n  timeout_seconds: 9\n  health: &check\n    kind: command\n    command: [probe]\n    consecutive_successes: 3\n    attempts: 5\n    interval_ms: 750\n  rollback_health: *check\n";
        let plan = parse_deployment_config(source).unwrap();
        assert_eq!(plan.health, plan.rollback_health);
        let check = plan.health.unwrap();
        assert_eq!(
            (
                plan.timeout_seconds,
                check.attempts,
                check.consecutive_successes,
                check.interval_ms
            ),
            (9, 5, 3, 750)
        );
        for (key, value) in [
            ("attempts: 5", "attempts: 2"),
            ("attempts: 5", "attempts: 31"),
            ("interval_ms: 750", "interval_ms: 0"),
            ("consecutive_successes", "consecutive_success"),
            (
                "rollback_health: *check",
                "rollback_health: {kind: tcp, port: 0, host: localhost}",
            ),
        ] {
            assert!(
                parse_deployment_config(&source.replace(key, value)).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn rejects_shell_like_deployment_configuration() {
        let error = parse_deployment_config(
            "deploy:\n  strategy: compose\n  project_dir: /srv/acme\n  project_name: 'acme; rm -rf /'\n",
        )
        .unwrap_err();
        assert!(matches!(error, DeploymentConfigError::InvalidField(_)));
    }

    #[test]
    fn compose_uses_the_target_project_directory_and_rejects_option_names() {
        let source = "deploy:\n  strategy: compose\n  project_dir: /srv/acme/\n  project_name: acme\n  compose_file: infra/app.yml\n  service: api\n";
        let plan = parse_deployment_config(source).unwrap();
        for step in plan.steps {
            assert_eq!(step.command[7], "/srv/acme/infra/app.yml");
        }
        assert!(
            parse_deployment_config(&source.replace("service: api", "service: --build")).is_err()
        );
    }
}
