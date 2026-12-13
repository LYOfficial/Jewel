// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed node protocol and deployment planning primitives.
//!
//! The transport is intentionally only an NDJSON codec.  A process launcher,
//! SSH client, and Docker Compose integration belong to later adapters.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use thiserror::Error;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcRequest<T = serde_json::Value> {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: T,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcResponse<T = serde_json::Value> {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid JSON-RPC line: {0}")]
    Json(#[from] serde_json::Error),
    #[error("NDJSON line contains a newline")]
    Newline,
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

pub fn encode_line<T: Serialize>(value: &T) -> Result<String, ProtocolError> {
    let encoded = serde_json::to_string(value)?;
    if encoded.contains(['\r', '\n']) {
        return Err(ProtocolError::Newline);
    }
    Ok(format!("{encoded}\n"))
}

pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, ProtocolError> {
    Ok(serde_json::from_str(line.trim_end_matches(['\r', '\n']))?)
}

pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), ProtocolError> {
    writer.write_all(encode_line(value)?.as_bytes())?;
    writer.flush()?;
    Ok(())
}

pub fn read_messages<R: BufRead, T: DeserializeOwned>(
    reader: R,
) -> impl Iterator<Item = Result<T, ProtocolError>> {
    reader.lines().map(|line| match line {
        Ok(line) => decode_line(&line),
        Err(error) => Err(error.into()),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeployStep {
    pub id: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeploymentPlan {
    pub plan_id: String,
    pub revision: String,
    pub steps: Vec<DeployStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanAction {
    Apply,
    AlreadyApplied,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DockerMethod {
    Info,
    Ps,
    Inspect,
    Logs,
    Stats,
    Start,
    Stop,
    Restart,
    Kill,
    Remove,
    ImagesList,
    ImagesPull,
    ImagesTag,
    ImagesRemove,
    ImagesPrune,
    VolumesList,
    VolumesInspect,
    VolumesUsage,
    VolumesRemove,
    NetworksList,
    DiskUsage,
}

impl DockerMethod {
    pub const fn is_destructive(self) -> bool {
        matches!(
            self,
            Self::Stop
                | Self::Restart
                | Self::Kill
                | Self::Remove
                | Self::ImagesRemove
                | Self::ImagesPrune
                | Self::VolumesRemove
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DockerRequest {
    pub method: DockerMethod,
    pub resource: Option<String>,
    #[serde(default)]
    pub managed: bool,
    #[serde(default)]
    pub confirmation: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerPermission {
    Read,
    Operate,
    Manage,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DockerPolicyError {
    #[error("docker resource name is required")]
    MissingResource,
    #[error("docker resource name is unsafe")]
    UnsafeResource,
    #[error("destructive operation requires an explicitly managed resource")]
    UnmanagedResource,
    #[error("destructive operation requires administrator confirmation")]
    ConfirmationRequired,
}

pub fn validate_docker_request(request: &DockerRequest) -> Result<(), DockerPolicyError> {
    if request.method == DockerMethod::Info
        || request.method == DockerMethod::Ps
        || request.method == DockerMethod::ImagesList
        || request.method == DockerMethod::VolumesList
        || request.method == DockerMethod::NetworksList
        || request.method == DockerMethod::DiskUsage
    {
        return Ok(());
    }
    let resource = request
        .resource
        .as_deref()
        .ok_or(DockerPolicyError::MissingResource)?;
    if resource.is_empty()
        || resource.len() > 128
        || resource.contains(['/', '\\', '\0'])
        || resource == "."
        || resource == ".."
    {
        return Err(DockerPolicyError::UnsafeResource);
    }
    if request.method.is_destructive() && !request.managed {
        return Err(DockerPolicyError::UnmanagedResource);
    }
    if request.method.is_destructive() && request.confirmation.as_deref() != Some(resource) {
        return Err(DockerPolicyError::ConfirmationRequired);
    }
    Ok(())
}

pub fn redact_log(value: &str, secrets: &[&str]) -> String {
    let mut result = value.to_owned();
    for secret in secrets.iter().copied().filter(|secret| !secret.is_empty()) {
        result = result.replace(secret, "[REDACTED]");
    }
    result
}

pub fn validate_loopback_port(host: &str, port: u16) -> bool {
    port != 0 && matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// The caller persists the returned revision after successful application.
/// Replaying the same plan is therefore a no-op, making retries safe.
pub fn plan_action(plan: &DeploymentPlan, applied_revision: Option<&str>) -> PlanAction {
    if applied_revision == Some(plan.revision.as_str()) {
        PlanAction::AlreadyApplied
    } else {
        PlanAction::Apply
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeCapacity {
    pub running_jobs: u32,
    pub max_jobs: u32,
    pub healthy: bool,
}

/// Choose the least-loaded healthy node, with node id as a stable tie-breaker.
pub fn select_node<'a, I>(nodes: I) -> Option<&'a str>
where
    I: IntoIterator<Item = (&'a str, NodeCapacity)>,
{
    nodes
        .into_iter()
        .filter(|(_, c)| c.healthy && c.running_jobs < c.max_jobs)
        .min_by_key(|(id, c)| (c.running_jobs, *id))
        .map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ndjson_round_trip_is_one_line() {
        let request = RpcRequest {
            id: 7,
            method: "node.info".into(),
            params: serde_json::json!({"verbose": true}),
        };
        let line = encode_line(&request).unwrap();
        assert_eq!(line.matches('\n').count(), 1);
        assert_eq!(decode_line::<RpcRequest>(&line).unwrap(), request);
    }
    #[test]
    fn plan_retries_are_idempotent() {
        let plan = DeploymentPlan {
            plan_id: "p".into(),
            revision: "r1".into(),
            steps: vec![],
        };
        assert_eq!(plan_action(&plan, None), PlanAction::Apply);
        assert_eq!(plan_action(&plan, Some("r1")), PlanAction::AlreadyApplied);
    }
    #[test]
    fn scheduler_is_healthy_and_stable() {
        let nodes = [
            (
                "z",
                NodeCapacity {
                    running_jobs: 1,
                    max_jobs: 2,
                    healthy: true,
                },
            ),
            (
                "a",
                NodeCapacity {
                    running_jobs: 1,
                    max_jobs: 2,
                    healthy: true,
                },
            ),
            (
                "bad",
                NodeCapacity {
                    running_jobs: 0,
                    max_jobs: 2,
                    healthy: false,
                },
            ),
        ];
        assert_eq!(select_node(nodes), Some("a"));
    }

    #[test]
    fn unmanaged_destructive_docker_action_is_rejected() {
        let request = DockerRequest {
            method: DockerMethod::Remove,
            resource: Some("app".into()),
            managed: false,
            confirmation: Some("app".into()),
        };
        assert_eq!(
            validate_docker_request(&request),
            Err(DockerPolicyError::UnmanagedResource)
        );
    }

    #[test]
    fn destructive_action_requires_exact_confirmation() {
        let request = DockerRequest {
            method: DockerMethod::ImagesPrune,
            resource: Some("old-image".into()),
            managed: true,
            confirmation: Some("other".into()),
        };
        assert_eq!(
            validate_docker_request(&request),
            Err(DockerPolicyError::ConfirmationRequired)
        );
    }

    #[test]
    fn logs_redact_registered_secrets() {
        assert_eq!(redact_log("token=abc", &["abc"]), "token=[REDACTED]");
        assert!(!validate_loopback_port("0.0.0.0", 8080));
        assert!(validate_loopback_port("127.0.0.1", 8080));
    }
}
