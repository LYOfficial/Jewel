// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent storage foundations used by Jewel.

use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
use base64::{
    engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD},
    Engine,
};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqlitePool,
};
use std::path::Path;
use thiserror::Error;

mod adaptation;
pub use adaptation::AdaptationReports;
mod agents;
mod artifact_copies;
mod audit;
mod check_preview;
mod checkpoints;
mod container_history;
pub use artifact_copies::{ArtifactCleanup, ArtifactSource, ArtifactUpload};
pub use audit::{AuditPage, AuditSearch};
pub use check_preview::CheckPreview;
pub use checkpoints::CheckpointIntent;
pub use container_history::{ContainerSample, ContainerStats};
mod dashboard;
pub mod default_branch;
pub use dashboard::{DashboardRead, RunList};
pub mod deployment_follow_up;
mod deployment_history;
pub use deployment_history::{DeploymentCounts, DeploymentPage, DeploymentQuery};
mod manual_deployments;
pub use manual_deployments::{DeploymentAccess, DeploymentControl};
mod agent_git;
mod gateway_budget;
pub use gateway_budget::{GatewayBudget, GatewayBudgetChange, GatewayRates};
mod git_access;
pub use agent_git::AgentGitToken;
mod git_tokens;
pub use git_tokens::{GitGrant, GitToken};
mod guidance;
mod handoff;
pub use guidance::Guidance;
pub use handoff::{PendingHandoff, WorkspaceReturn};
pub mod imports;
mod issues;
pub use issues::{IssueLink, IssuePage, IssuePin, IssueQuery};
mod job_attempts;
mod job_control;
mod job_history;
mod job_retention;
pub use agents::{
    AgentClaim, PublicationIntent, PublicationSnapshot, PullPublication, RunChecks, TakeoverPreview,
};
pub use git_access::{GitKey, VisibleRepository};
pub use job_attempts::{JobAttempt, JobAttempts};
pub use job_control::{JobAction, JobVersion, ReplayReader, RetryGroup};
pub use job_history::{FullJobs, JobHistory, JobQuery};
mod merge_pool;
pub use merge_pool::{AutoMergeConfig, Candidate, MergePoolStatus};
mod merge_journal;
pub use merge_journal::{MergeIntent, PreparedMerge};
mod models;
mod notifications;
pub use notifications::{Inbox, Notification};
mod oauth;
mod organization_members;
pub use organization_members::{RoleChange, Roster};
mod path_approvals;
mod pr_changes;
pub use pr_changes::PullRequestChange;
pub mod pr_watches;
pub use path_approvals::{MergePaths, PathApproval, PathPolicy};
mod probes;
pub use oauth::{OAuthClient, OAuthLink, OAuthLinkPin, ProviderProfile};
pub use probes::{ProbeFailure, ProbeHistory, ProbeSample};
mod proxy;
pub mod pushes;
pub use models::{CodingOption, ModelBindings, ModelSelection, RepositoryModels};
pub use proxy::ProxyRoute;
pub mod registries;
mod registry_path;
pub mod registry_pulls;
mod release_archives;
pub use release_archives::ReleaseArchive;
mod releases;
pub use releases::{
    DeploymentDetail, DigestImages, ManagedRelease, PortReport, RelayUpdate, ReleaseContext,
    ReleaseOutcome,
};
mod repository_creation;
pub use repository_creation::RepositoryCreation;
mod repository_members;
mod repository_paths;
pub mod repository_rename;
pub mod repository_trash;
pub use repository_members::{RepositoryRoleChange, RepositoryRoster, VisibilityChange};
mod reviewer;
mod run_control;
pub use run_control::{RunDetail, RunWorkflowReceipt, WorkflowAction};
mod server_access;
mod server_revocation;
mod server_rotation;
pub use server_access::{
    ServerAccess, ServerGrant, ServerPermissions, ServerSettings, ServerSettingsChange,
};
pub use server_revocation::Revocation;
pub use server_rotation::ServerRotation;
mod schedules;
mod ssh_keys;
mod task_runs;
mod teams;
pub use teams::{TeamChange, TeamGrant, TeamRoster};
mod usage;
pub use usage::UsageReport;
pub mod webhooks;
mod worker_readiness;
#[cfg(test)]
mod workflow_artifact_tests;
mod workflow_checks;
#[cfg(test)]
mod workflow_parallelism_tests;
pub mod workflow_values;
pub use reviewer::ReviewClaim;
pub use schedules::{WorkflowPin, WorkflowSchedule};
pub use ssh_keys::PersonalKey;
pub use task_runs::{RoleHarnesses, RunOptions, TaskPreview};
pub use worker_readiness::{WorkerReadiness, WorkerReadinessItem};
pub use workflow_checks::{
    CheckSnapshot, CheckSource, ManualWorkflow, MergeCheck, PendingCheck, WorkflowCheck,
    WorkflowSource,
};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("gateway_budget_exceeded")]
    GatewayBudgetExceeded,
    #[error("git_storage_full")]
    GitStorageFull,
    #[error("workflow_artifact_quota_exceeded")]
    WorkflowArtifactQuotaExceeded,
    #[error("password_service_busy")]
    PasswordBusy,
    #[error("server_access_denied")]
    Forbidden,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("invalid stored run state")]
    CorruptRunState,
    #[error("invalid master key: expected 32 raw bytes encoded as base64")]
    InvalidMasterKey,
    #[error("encryption failed")]
    Encryption,
    #[error("record not found")]
    NotFound,
    #[error("record already exists")]
    Conflict,
    #[error("server_name_taken")]
    ServerNameTaken,
    #[error("job_version_required")]
    JobVersionRequired,
    #[error("run_changed")]
    RunChanged,
    #[error("invalid value: {0}")]
    InvalidValue(String),
    #[error("invalid run transition: {0}")]
    InvalidTransition(String),
    #[error("merge conflicts in {0:?}")]
    MergeConflict(Vec<String>),
    #[error("path_approval_required")]
    PathApprovalRequired,
    #[error("pull_request_changed")]
    PullRequestChanged,
    #[error("rebase_unavailable")]
    RebaseUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct RepositoryRecord {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub default_branch: String,
    pub visibility: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct UserRecord {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub kind: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct AuthUserRecord {
    pub user: UserRecord,
    pub is_superadmin: bool,
    pub must_change_password: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct OrganizationRecord {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct TaskRecord {
    pub id: String,
    pub repository_id: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub title: String,
    pub description: String,
    pub mode: String,
    pub merge_policy: String,
    pub max_rework: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct RunRecord {
    pub id: String,
    pub task_id: String,
    #[schema(value_type = jewel_core::RunState)]
    pub state: String,
    pub state_version: i64,
    pub rework_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct RunEventRecord {
    pub sequence: i64,
    pub state: String,
    pub message: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct RunTakeoverRecord {
    pub id: String,
    pub run_id: String,
    pub holder: String,
    pub status: String,
    pub expires_at: String,
    pub acquired_at: String,
    pub returned_at: Option<String>,
    pub note: Option<String>,
    pub commit_id: Option<String>,
    pub diff_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_attempt: Option<String>,
}

#[derive(Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeoverReturn {
    pub takeover_id: String,
    pub holder: Option<String>,
    #[serde(default, deserialize_with = "TakeoverPreview::provided")]
    #[schema(value_type = TakeoverPreview, required = false)]
    pub expected: Option<TakeoverPreview>,
    #[serde(default)]
    pub note: String,
    pub commit_id: Option<String>,
    #[serde(default)]
    pub diff_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct PullRequestRecord {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub origin: imports::Origin,
    pub id: String,
    pub repository_id: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub title: String,
    pub body: String,
    pub source_branch: String,
    pub target_branch: String,
    pub edit_revision: i64,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct IssueRecord {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub origin: imports::Origin,
    pub id: String,
    pub repository_id: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub title: String,
    pub body: String,
    pub state: String,
    pub author: String,
    pub edit_revision: i64,
    #[sqlx(json)]
    pub task_ids: Vec<String>,
    #[sqlx(json)]
    pub pull_request_ids: Vec<String>,
    pub comment_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct IssueCommentRecord {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub origin: imports::Origin,
    pub id: String,
    pub issue_id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewAnchor {
    pub path: String,
    /// `source` or `target`.
    #[schema(pattern = "^(source|target)$")]
    pub side: String,
    #[schema(minimum = 1)]
    pub line: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReviewSeverity {
    Info,
    Warning,
    Error,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewAnnotation {
    pub severity: ReviewSeverity,
    /// Plain text, up to 2000 UTF-8 bytes. Never applied automatically.
    #[serde(default)]
    #[schema(max_length = 2000)]
    pub suggestion: String,
}

impl ReviewAnnotation {
    pub fn valid(&self) -> bool {
        self.suggestion.len() <= 2000 && !self.suggestion.contains('\0')
    }
}

pub struct InlineReview<'a> {
    pub anchor: &'a ReviewAnchor,
    pub annotation: Option<&'a ReviewAnnotation>,
}

macro_rules! review_select {
    ($suffix:literal) => {
        concat!(
            "SELECT r.*, v.source_oid, v.target_oid, a.anchor, n.annotation,
    v.reviewer_id IS 'system:reviewer' AS system_reviewer FROM reviews r
    LEFT JOIN review_revisions v ON v.review_id=r.id
    LEFT JOIN review_anchors a ON a.review_id=r.id
    LEFT JOIN review_annotations n ON n.review_id=a.review_id ",
            $suffix
        )
    };
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct ReviewRecord {
    pub id: String,
    pub pull_request_id: String,
    pub edit_revision: i64,
    pub reviewer: String,
    pub decision: String,
    pub body: String,
    pub submitted_at: String,
    pub source_oid: Option<String>,
    pub target_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<ReviewAnchor>)]
    pub anchor: Option<sqlx::types::Json<ReviewAnchor>>,
    #[serde(skip)]
    #[sqlx(json(nullable))]
    pub annotation: Option<ReviewAnnotation>,
    #[serde(skip)]
    pub system_reviewer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct ServerRecord {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: i64,
    pub user: String,
    pub role: String,
    pub region: String,
    pub status: String,
    pub host_key_confirmed: i64,
    pub host_key_fingerprint: String,
    /// JSON-encoded array of label strings.
    pub labels: String,
    pub capacity: i64,
    #[sqlx(default, json(nullable))]
    pub last_probe: Option<serde_json::Value>,
    #[sqlx(default)]
    pub probed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[sqlx(default, json(nullable))]
    pub permissions: Option<ServerGrant>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct ModelProfileRecord {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub protocol: String,
    pub scope: String,
    pub harness: String,
    pub adaptation_status: String,
    pub api_key_last4: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[sqlx(default)]
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct GatewayTokenRecord {
    pub id: String,
    pub model_id: String,
    pub run_id: String,
    pub expires_at: String,
    pub input_budget: i64,
    pub output_budget: i64,
    pub used_input: i64,
    pub used_output: i64,
    pub requests_per_minute: i64,
    pub request_count: i64,
    pub revoked: i64,
    pub created_at: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ModelUsage {
    pub items: Vec<GatewayUsageSummary>,
    pub harness: Vec<adaptation::HarnessUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct GatewayUsageSummary {
    pub run_id: String,
    pub model_id: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub requests: i64,
}

#[derive(Debug, sqlx::FromRow)]
pub struct ActivityCounts {
    pub runs: i64,
    pub queued_runs: i64,
    pub unreadable_runs: i64,
    pub jobs: i64,
    pub queued_jobs: i64,
    pub running_jobs: i64,
    pub artifact_copies: i64,
    pub expired_artifact_copies: i64,
    pub pending_artifact_uploads: i64,
    pub overdue_artifact_uploads: i64,
    pub release_archive_receipts: i64,
    pub unresolved_import_installs: i64,
    pub pending_repository_creations: i64,
    pub pending_repository_renames: i64,
    pub pending_registry_pulls: i64,
    pub pending_default_branches: i64,
    pub pending_pushes: i64,
    pub unconfirmed_pushes: i64,
    pub retrying_pushes: i64,
    pub unresolved_pushes: i64,
    pub webhook_pending: i64,
    pub webhook_failed: i64,
    pub webhook_dropped: i64,
    pub deployments: i64,
    pub retrying_releases: i64,
    pub stalled_releases: i64,
    pub interrupted_releases: i64,
    pub finished: i64,
    pub succeeded: i64,
    pub servers: i64,
    pub pending_key_rotations: i64,
    pub pending_revocations: i64,
    pub ready: i64,
    pub disk_unknown: i64,
    pub disk_low: i64,
    pub disk_critical: i64,
    pub cleanup_errors: i64,
    pub artifact_unknown: i64,
    pub artifact_low: i64,
    pub artifact_full: i64,
    pub cache_unknown: i64,
    pub cache_high: i64,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct HarnessAdaptationReportRecord {
    pub id: String,
    pub model_id: String,
    pub selected_harness: String,
    pub status: String,
    pub score: i64,
    pub checks: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct RunChildRecord {
    pub id: String,
    pub run_id: String,
    pub role: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct DeploymentRecord<RunId = String> {
    pub id: String,
    pub run_id: RunId,
    pub server_id: String,
    pub revision: String,
    pub state: String,
    pub health: String,
    pub rollback_revision: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct JobRecord {
    pub id: String,
    pub run_id: String,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_oid: Option<String>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<i64>,
    pub workflow_name: String,
    pub job_key: String,
    pub needs: String,
    pub matrix: String,
    pub commands: String,
    pub env: String,
    pub step_env: String,
    pub required_labels: String,
    pub state: String,
    pub state_version: i64,
    pub trust_level: String,
    #[schema(required = true)]
    pub runner_server_id: Option<String>,
    #[schema(required = true)]
    pub error: Option<String>,
    pub attempts: i64,
    pub max_attempts: i64,
    pub timeout_minutes: i64,
    #[schema(required = true)]
    pub workflow_deadline: Option<i64>,
    #[schema(required = true)]
    pub attempt_deadline: Option<i64>,
    pub created_at: String,
    #[schema(required = true)]
    pub started_at: Option<String>,
    #[schema(required = true)]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct JobLogRecord {
    pub job_id: String,
    pub sequence: i64,
    /// One-based claim number, or null for unattributed output and expiry markers.
    #[schema(required = true, minimum = 1)]
    pub attempt: Option<i64>,
    pub stream: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct ArtifactRecord {
    pub digest: String,
    pub size: i64,
    pub media_type: String,
    pub retention_until: String,
    pub created_at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct JobArtifactPage {
    pub items: Vec<ArtifactRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_usage: Option<WorkflowUsage>,
}

/// Each enabled limit is reported with its current usage to human administrators.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct WorkflowUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_limit_bytes: Option<i64>,
    /// Configured budget across parallel slots, independent of disk usage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_limit_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_per_slot_bytes: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct ExternalIdentityRecord {
    pub id: String,
    pub user_id: String,
    pub provider: String,
    pub provider_user_id: String,
    pub login: String,
    pub verified_emails: String,
    pub linked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct ImportJobRecord {
    pub id: String,
    pub user_id: String,
    pub provider: String,
    pub state: String,
    #[schema(required = true)]
    pub cursor: Option<String>,
    pub imported: i64,
    pub skipped: i64,
    pub failed: i64,
    pub created_at: String,
    pub updated_at: String,
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub rate_limits: Vec<imports::ImportRateLimit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct ImportItemRecord {
    pub id: String,
    pub job_id: String,
    pub source_url: String,
    pub target_owner: String,
    pub target_name: String,
    pub state: String,
    #[schema(required = true)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateTaskInput<'a> {
    pub owner: &'a str,
    pub repository: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub mode: &'a str,
    pub merge_policy: &'a str,
    pub max_rework: u8,
}

#[derive(Debug, Clone)]
pub struct CreateUserInput<'a> {
    pub username: &'a str,
    pub display_name: &'a str,
    pub kind: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateOrganizationInput<'a> {
    pub name: &'a str,
    pub slug: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreatePullRequestInput<'a> {
    pub owner: &'a str,
    pub repository: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub source_branch: &'a str,
    pub target_branch: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct CreateIssueInput<'a> {
    pub owner: &'a str,
    pub repository: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub session: &'a str,
}

#[derive(Debug, Clone)]
pub struct UpdateIssueInput<'a> {
    pub session: &'a str,
    pub expected_revision: i64,
    pub title: &'a str,
    pub body: &'a str,
    pub state: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateIssueCommentInput<'a> {
    pub issue_id: &'a str,
    pub session: &'a str,
    pub body: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateReviewInput<'a> {
    pub pull_request_id: &'a str,
    pub reviewer_id: &'a str,
    pub source_oid: &'a str,
    pub target_oid: &'a str,
    pub decision: &'a str,
    pub body: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateServerInput<'a> {
    pub name: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub user: &'a str,
    pub role: &'a str,
    pub region: &'a str,
    pub host_key_confirmed: bool,
    pub host_key_fingerprint: &'a str,
    pub labels: &'a str,
    pub capacity: i64,
}

#[derive(Debug, Clone)]
pub struct CreateModelProfileInput<'a> {
    pub name: &'a str,
    pub base_url: &'a str,
    pub model: &'a str,
    pub protocol: &'a str,
    pub scope: &'a str,
    pub harness: &'a str,
    pub adaptation_status: &'a str,
    pub api_key_last4: &'a str,
    pub api_key_ciphertext: &'a str,
}

#[derive(Debug, Clone)]
pub struct IssueGatewayTokenInput<'a> {
    pub max_cents: Option<i64>,
    pub model_id: &'a str,
    pub run_id: &'a str,
    pub ttl_seconds: i64,
    pub input_budget: i64,
    pub output_budget: i64,
    pub requests_per_minute: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ModelTokenReceipt {
    pub token: String,
    pub token_id: String,
    pub expires_at: String,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct CreateDeploymentInput<'a> {
    pub run_id: &'a str,
    pub server_id: &'a str,
    pub revision: &'a str,
    pub health: &'a str,
    pub rollback_revision: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct CreateJobInput<'a> {
    pub timeout_minutes: i64,
    pub workflow_timeout_minutes: i64,
    pub skipped: bool,
    pub run_id: &'a str,
    pub workflow_name: &'a str,
    pub job_key: &'a str,
    pub needs: &'a str,
    pub matrix: &'a str,
    pub commands: &'a str,
    pub env: &'a str,
    pub step_env: &'a str,
    pub trust_level: &'a str,
    pub runner_server_id: Option<&'a str>,
    pub max_attempts: i64,
    pub required_labels: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateArtifactInput<'a> {
    pub digest: &'a str,
    pub size: i64,
    pub media_type: &'a str,
    pub retention_days: i64,
}

impl CreateArtifactInput<'_> {
    pub fn validate(&self) -> Result<(), StoreError> {
        if self.digest.len() != 64
            || !self.digest.bytes().all(|b| b.is_ascii_hexdigit())
            || !(1..=4_294_967_296).contains(&self.size)
            || self.media_type.trim().is_empty()
            || self.media_type.len() > 255
            || !(1..=3650).contains(&self.retention_days)
        {
            return Err(StoreError::InvalidValue("artifact metadata".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct CreateExternalIdentityInput<'a> {
    pub user_id: &'a str,
    pub provider: &'a str,
    pub provider_user_id: &'a str,
    pub login: &'a str,
    pub verified_emails: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateImportJobInput<'a> {
    pub user_id: &'a str,
    pub provider: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateImportItemInput<'a> {
    pub job_id: &'a str,
    pub source_url: &'a str,
    pub target_owner: &'a str,
    pub target_name: &'a str,
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    password_workers: std::sync::Arc<tokio::sync::Semaphore>,
    max_parallel_per_workflow: u16,
    workflow_artifact_bytes: i64,
    workflow_workspace_bytes: i64,
}

// Scope attribution to the authenticated request future. The connection pool
// is shared, and schedulers run in separate tasks without a request identity.
tokio::task_local! { static REQUEST_ACTOR: String; }

pub async fn with_request_actor<T>(
    actor: String,
    request: impl std::future::Future<Output = T>,
) -> T {
    REQUEST_ACTOR.scope(actor, request).await
}

fn audit_actor() -> String {
    REQUEST_ACTOR
        .try_with(Clone::clone)
        .unwrap_or_else(|_| "system".into())
}

impl Store {
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path.as_ref())
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&pool)
            .await?;
        audit::migrate(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS users (id TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE, display_name TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'human', created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        let user_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('users')")
                .fetch_all(&pool)
                .await?;
        if !user_columns.iter().any(|column| column == "is_superadmin") {
            sqlx::query("ALTER TABLE users ADD COLUMN is_superadmin INTEGER NOT NULL DEFAULT 0")
                .execute(&pool)
                .await?;
        }
        sqlx::query("CREATE TABLE IF NOT EXISTS auth_accounts (user_id TEXT PRIMARY KEY REFERENCES users(id), password_hash TEXT NOT NULL, must_change_password INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS auth_sessions (token_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id), expires_at TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS organizations (id TEXT PRIMARY KEY, name TEXT NOT NULL, slug TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS organization_memberships (organization_id TEXT NOT NULL REFERENCES organizations(id), user_id TEXT NOT NULL REFERENCES users(id), role TEXT NOT NULL, PRIMARY KEY (organization_id, user_id))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS repositories (id TEXT PRIMARY KEY, owner TEXT NOT NULL, name TEXT NOT NULL, default_branch TEXT NOT NULL, visibility TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, UNIQUE(owner, name))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS tasks (id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id), title TEXT NOT NULL, description TEXT NOT NULL, mode TEXT NOT NULL, merge_policy TEXT NOT NULL, max_rework INTEGER NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS runs (id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), state TEXT NOT NULL, rework_count INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        run_control::migrate(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS run_events (run_id TEXT NOT NULL REFERENCES runs(id), sequence INTEGER NOT NULL, state TEXT NOT NULL, message TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY(run_id, sequence))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS run_takeovers (id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), holder TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', expires_at TEXT NOT NULL, acquired_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, returned_at TEXT, note TEXT, commit_id TEXT, diff_summary TEXT)").execute(&pool).await?;
        sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS idx_run_takeovers_active ON run_takeovers(run_id) WHERE status = 'active'").execute(&pool).await?;
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_takeovers') WHERE name='actor')",
        )
        .fetch_one(&pool)
        .await?
        {
            sqlx::query("ALTER TABLE run_takeovers ADD COLUMN actor TEXT")
                .execute(&pool)
                .await?;
        }
        sqlx::query("CREATE TABLE IF NOT EXISTS pull_requests (id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id), title TEXT NOT NULL, body TEXT NOT NULL, source_branch TEXT NOT NULL, target_branch TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'open', created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS reviews (id TEXT PRIMARY KEY, pull_request_id TEXT NOT NULL REFERENCES pull_requests(id), reviewer TEXT NOT NULL, decision TEXT NOT NULL, body TEXT NOT NULL, submitted_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS review_revisions (review_id TEXT PRIMARY KEY REFERENCES reviews(id), reviewer_id TEXT NOT NULL REFERENCES users(id), source_oid TEXT NOT NULL, target_oid TEXT NOT NULL)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS review_anchors (review_id TEXT PRIMARY KEY REFERENCES review_revisions(review_id) ON DELETE CASCADE, anchor TEXT NOT NULL)").execute(&pool).await?;
        // Keep the strict anchor JSON readable by previous binaries during rollback.
        sqlx::query("CREATE TABLE IF NOT EXISTS review_annotations (review_id TEXT PRIMARY KEY REFERENCES review_anchors(review_id) ON DELETE CASCADE, annotation TEXT NOT NULL)").execute(&pool).await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS reviews_by_pr ON reviews(pull_request_id)")
            .execute(&pool)
            .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS issues (id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id), title TEXT NOT NULL, body TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'open', author TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS issue_comments (id TEXT PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id), author TEXT NOT NULL, body TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS external_identities (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, provider TEXT NOT NULL, provider_user_id TEXT NOT NULL, login TEXT NOT NULL, verified_emails TEXT NOT NULL DEFAULT '[]', linked_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, UNIQUE(provider, provider_user_id))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS import_jobs (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, provider TEXT NOT NULL, state TEXT NOT NULL, cursor TEXT, imported INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0, failed INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS import_items (id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES import_jobs(id), source_url TEXT NOT NULL, target_owner TEXT NOT NULL, target_name TEXT NOT NULL, state TEXT NOT NULL, error TEXT, UNIQUE(job_id, source_url))").execute(&pool).await?;
        server_revocation::migrate(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS server_keys (server_id TEXT PRIMARY KEY REFERENCES servers(id) ON DELETE CASCADE, ciphertext BLOB NOT NULL)").execute(&pool).await?;
        server_rotation::migrate(&pool).await?;
        // Never promote a legacy free-form role string to an enrolled trusted host.
        sqlx::query("CREATE TABLE IF NOT EXISTS trusted_workers (server_id TEXT PRIMARY KEY REFERENCES server_keys(server_id) ON DELETE CASCADE, fingerprint TEXT NOT NULL UNIQUE, enrolled_by TEXT NOT NULL REFERENCES users(id))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS server_probes (server_id TEXT PRIMARY KEY REFERENCES servers(id) ON DELETE CASCADE, last_probe TEXT NOT NULL, probed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        probes::migrate(&pool).await?;
        container_history::migrate(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS model_profiles (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, base_url TEXT NOT NULL, model TEXT NOT NULL, protocol TEXT NOT NULL, scope TEXT NOT NULL, harness TEXT NOT NULL, adaptation_status TEXT NOT NULL, api_key_last4 TEXT NOT NULL DEFAULT '', api_key_ciphertext TEXT NOT NULL DEFAULT '')").execute(&pool).await?;
        models::migrate(&pool).await?;
        task_runs::migrate(&pool).await?;
        let model_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('model_profiles')")
                .fetch_all(&pool)
                .await?;
        if !model_columns
            .iter()
            .any(|column| column == "api_key_ciphertext")
        {
            sqlx::query(
                "ALTER TABLE model_profiles ADD COLUMN api_key_ciphertext TEXT NOT NULL DEFAULT ''",
            )
            .execute(&pool)
            .await?;
        }
        sqlx::query("CREATE TABLE IF NOT EXISTS harness_adaptation_reports (id TEXT PRIMARY KEY, model_id TEXT NOT NULL REFERENCES model_profiles(id), selected_harness TEXT NOT NULL, status TEXT NOT NULL, score INTEGER NOT NULL, checks TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS run_children (id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), role TEXT NOT NULL, state TEXT NOT NULL)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS deployments (id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), server_id TEXT NOT NULL REFERENCES servers(id), revision TEXT NOT NULL, state TEXT NOT NULL, health TEXT NOT NULL, rollback_revision TEXT, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS run_releases (run_id TEXT PRIMARY KEY REFERENCES runs(id), server_id TEXT NOT NULL REFERENCES servers(id), config_digest TEXT NOT NULL, deployment_id TEXT UNIQUE REFERENCES deployments(id), follow_up_task_id TEXT UNIQUE REFERENCES tasks(id), phase TEXT NOT NULL DEFAULT 'bound')").execute(&pool).await?;
        releases::migrate(&pool).await?;
        manual_deployments::migrate(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), workflow_name TEXT NOT NULL, job_key TEXT NOT NULL, needs TEXT NOT NULL DEFAULT '[]', matrix TEXT NOT NULL DEFAULT '{}', commands TEXT NOT NULL DEFAULT '[]', env TEXT NOT NULL DEFAULT '{}', step_env TEXT NOT NULL DEFAULT '[]', required_labels TEXT NOT NULL DEFAULT '[]', state TEXT NOT NULL DEFAULT 'queued', trust_level TEXT NOT NULL, runner_server_id TEXT REFERENCES servers(id), error TEXT, attempts INTEGER NOT NULL DEFAULT 0, max_attempts INTEGER NOT NULL DEFAULT 1, heartbeat_at TEXT, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, started_at TEXT, finished_at TEXT, UNIQUE(run_id, job_key))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS job_logs (job_id TEXT NOT NULL REFERENCES jobs(id), sequence INTEGER NOT NULL, stream TEXT NOT NULL, content TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY(job_id, sequence))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS artifacts (digest TEXT PRIMARY KEY, size INTEGER NOT NULL, media_type TEXT NOT NULL, retention_until TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS job_artifacts (job_id TEXT NOT NULL REFERENCES jobs(id), digest TEXT NOT NULL REFERENCES artifacts(digest), name TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY(job_id, digest, name))").execute(&pool).await?;
        artifact_copies::migrate(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS scheduler_leases (name TEXT PRIMARY KEY, holder TEXT NOT NULL, expires_at TEXT NOT NULL)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS job_tokens (token_hash TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE, expires_at TEXT NOT NULL)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS gateway_tokens (id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, model_id TEXT NOT NULL REFERENCES model_profiles(id), run_id TEXT NOT NULL REFERENCES runs(id), expires_at TEXT NOT NULL, input_budget INTEGER NOT NULL, output_budget INTEGER NOT NULL, used_input INTEGER NOT NULL DEFAULT 0, used_output INTEGER NOT NULL DEFAULT 0, requests_per_minute INTEGER NOT NULL DEFAULT 60, request_count INTEGER NOT NULL DEFAULT 0, window_started_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, revoked INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS gateway_usage (id TEXT PRIMARY KEY, token_id TEXT NOT NULL REFERENCES gateway_tokens(id) ON DELETE CASCADE, run_id TEXT NOT NULL, model_id TEXT NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS gateway_usage_by_token_time ON gateway_usage(token_id, created_at)").execute(&pool).await?;
        gateway_budget::migrate(&pool).await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS gateway_usage_by_time ON gateway_usage(created_at)",
        )
        .execute(&pool)
        .await?;
        let job_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('jobs')")
                .fetch_all(&pool)
                .await?;
        if !job_columns.iter().any(|column| column == "needs") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN needs TEXT NOT NULL DEFAULT '[]'")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "commands") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN commands TEXT NOT NULL DEFAULT '[]'")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "env") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN env TEXT NOT NULL DEFAULT '{}'")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "step_env") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN step_env TEXT NOT NULL DEFAULT '[]'")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "required_labels") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN required_labels TEXT NOT NULL DEFAULT '[]'")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "attempts") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "max_attempts") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN max_attempts INTEGER NOT NULL DEFAULT 1")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "heartbeat_at") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN heartbeat_at TEXT")
                .execute(&pool)
                .await?;
        }
        if !job_columns.iter().any(|column| column == "state_version") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN state_version INTEGER NOT NULL DEFAULT 0")
                .execute(&pool)
                .await?;
        }
        // Names and timestamps cannot prove that historical jobs were enqueued together.
        if !job_columns.iter().any(|column| column == "graph_id") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN graph_id TEXT")
                .execute(&pool)
                .await?;
        }
        sqlx::query("CREATE INDEX IF NOT EXISTS jobs_by_graph ON jobs(graph_id,id) WHERE graph_id IS NOT NULL")
            .execute(&pool).await?;
        if !job_columns.iter().any(|column| column == "run_oid") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN run_oid TEXT")
                .execute(&pool)
                .await?;
        }
        schedules::migrate(&pool, &job_columns).await?;
        pushes::migrate(&pool, &job_columns).await?;
        // SQLite RETURNING precedes AFTER triggers. Writers returning a job inline
        // increment explicitly; this covers bulk recovery, expiry and revocations.
        sqlx::query(
            "CREATE TRIGGER IF NOT EXISTS advance_job_version AFTER UPDATE OF state ON jobs
            WHEN OLD.state<>NEW.state AND OLD.state_version=NEW.state_version BEGIN
            UPDATE jobs SET state_version=state_version+1 WHERE id=NEW.id; END",
        )
        .execute(&pool)
        .await?;
        if !job_columns.iter().any(|column| column == "timeout_minutes") {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("ALTER TABLE jobs ADD COLUMN timeout_minutes INTEGER NOT NULL DEFAULT 30 CHECK(timeout_minutes BETWEEN 1 AND 360)").execute(&mut *tx).await?;
            sqlx::query("ALTER TABLE jobs ADD COLUMN workflow_deadline INTEGER")
                .execute(&mut *tx)
                .await?;
            sqlx::query("ALTER TABLE jobs ADD COLUMN attempt_deadline INTEGER")
                .execute(&mut *tx)
                .await?;
            // Give pre-upgrade jobs one bounded window, never renew it on restart.
            sqlx::query("UPDATE jobs SET workflow_deadline=unixepoch()+?, attempt_deadline=CASE WHEN state='running' THEN unixepoch()+timeout_minutes*60 END WHERE state IN ('queued','running')")
                .bind(jewel_core::MAX_WORKFLOW_MINUTES*60).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        if !job_columns.iter().any(|column| column == "auto_assign") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN auto_assign INTEGER NOT NULL DEFAULT 0")
                .execute(&pool)
                .await?;
            sqlx::query("UPDATE jobs SET auto_assign=1 WHERE runner_server_id IS NULL")
                .execute(&pool)
                .await?;
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS jobs_by_worker_state ON jobs(runner_server_id, state)",
        )
        .execute(&pool)
        .await?;
        agents::migrate(&pool).await?;
        checkpoints::migrate(&pool).await?;
        adaptation::migrate(&pool).await?;
        reviewer::migrate(&pool).await?;
        merge_pool::migrate(&pool).await?;
        merge_journal::migrate(&pool).await?;
        path_approvals::migrate(&pool).await?;
        proxy::migrate(&pool).await?;
        release_archives::migrate(&pool).await?;
        oauth::migrate(&pool).await?;
        imports::migrate(&pool).await?;
        // A merged PR must keep showing the reviewed pair after either ref moves.
        // Backfill old installations only from the matching merge audit, never
        // from the latest review (which may belong to a different revision).
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='merge_revisions')")
            .fetch_one(&mut *tx).await? {
            sqlx::query("CREATE TABLE merge_revisions (pr_id TEXT PRIMARY KEY REFERENCES pull_requests(id),
                source_oid TEXT NOT NULL, target_oid TEXT NOT NULL, merge_oid TEXT NOT NULL,
                method TEXT NOT NULL DEFAULT 'merge' CHECK(method IN ('merge','squash','rebase')))")
                .execute(&mut *tx).await?;
            sqlx::query("WITH audit AS MATERIALIZED (SELECT CASE WHEN json_valid(event) THEN event END AS e
                FROM audit_log WHERE instr(event,'pull_request.merged')>0)
                INSERT OR IGNORE INTO merge_revisions(pr_id,source_oid,target_oid,merge_oid,method)
                SELECT p.id,e->>'$.source_oid',e->>'$.target_oid',e->>'$.merge_oid',coalesce(e->>'$.method','merge')
                FROM audit JOIN pull_requests p ON p.id=e->>'$.id'
                WHERE e->>'$.event'='pull_request.merged' AND p.state='merged'
                AND NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=p.id)
                AND EXISTS (SELECT 1 FROM reviews r JOIN review_revisions v ON v.review_id=r.id
                    WHERE r.pull_request_id=p.id AND r.decision='approve'
                    AND v.source_oid=e->>'$.source_oid' AND v.target_oid=e->>'$.target_oid')")
                .execute(&mut *tx).await?;
        }
        for (table, migration) in [
            ("merge_intents", "ALTER TABLE merge_intents ADD COLUMN method TEXT NOT NULL DEFAULT 'merge' CHECK(method IN ('merge','squash','rebase'))"),
            ("merge_revisions", "ALTER TABLE merge_revisions ADD COLUMN method TEXT NOT NULL DEFAULT 'merge' CHECK(method IN ('merge','squash','rebase'))"),
        ] {
            if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name='method')")
                .bind(table).fetch_one(&mut *tx).await? {
                sqlx::query(migration)
                    .execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        organization_members::migrate(&pool).await?;
        teams::migrate(&pool).await?;
        git_access::migrate_keys(&pool).await?;
        repository_creation::migrate(&pool).await?;
        repository_members::migrate(&pool).await?;
        default_branch::migrate(&pool).await?;
        repository_rename::migrate(&pool).await?;
        git_tokens::migrate(&pool).await?;
        ssh_keys::migrate(&pool).await?;
        server_access::migrate(&pool).await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS deployments_by_time ON deployments(created_at,id)")
            .execute(&pool)
            .await?;
        workflow_checks::migrate(&pool).await?;
        pr_watches::migrate(&pool).await?;
        pr_changes::migrate(&pool).await?;
        issues::migrate(&pool).await?;
        workflow_values::migrate(&pool).await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS jobs_by_run_time ON jobs(run_id,created_at,id)")
            .execute(&pool)
            .await?;
        handoff::migrate(&pool).await?;
        guidance::migrate(&pool).await?;
        notifications::migrate(&pool).await?;
        path_approvals::migrate_teams(&pool).await?;
        job_retention::migrate(&pool).await?;
        job_attempts::migrate(&pool).await?;
        // Rank only eligible workers. The region is a preference, never a requirement.
        sqlx::query("CREATE VIEW IF NOT EXISTS job_dispatch_v10 AS SELECT j.id,
            EXISTS (SELECT need.key FROM json_each(j.needs) need
                LEFT JOIN jobs dep ON dep.run_id=j.run_id AND dep.workflow_name=j.workflow_name
                AND dep.graph_id IS j.graph_id
                AND (dep.job_key=need.value OR instr(dep.job_key, need.value || '[')=1)
                GROUP BY need.key HAVING COUNT(dep.id)=0 OR COUNT(dep.id)<>COUNT(*) FILTER(WHERE dep.state='succeeded')) AS blocked,
            (SELECT s.id FROM servers s LEFT JOIN jobs active ON active.runner_server_id=s.id AND active.state='running'
                LEFT JOIN server_probes probe ON probe.server_id=s.id
                LEFT JOIN run_releases b ON b.run_id=j.run_id
                LEFT JOIN servers target ON target.id=b.server_id
                WHERE ((x.job_id IS NULL AND s.role='worker') OR (x.job_id IS NOT NULL
                    AND EXISTS(SELECT 1 FROM live_trusted_jobs l WHERE l.job_id=j.id)
                    AND EXISTS(SELECT 1 FROM trusted_nodes n WHERE n.id=s.id)))
                AND s.status='ready' AND s.host_key_confirmed=1
                AND json_type(probe.last_probe,'$.node.job_sandbox')='integer'
                AND json_extract(probe.last_probe,'$.node.job_sandbox')=1
                AND json_type(probe.last_probe,'$.node.job_deadline')='integer'
                AND json_extract(probe.last_probe,'$.node.job_deadline')=1
                AND (j.auto_assign=1 OR j.runner_server_id=s.id)
                AND (j.delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers a WHERE a.user_id=j.delegated_by AND a.run_id=j.run_id AND a.server_id=s.id AND a.can_use))
                AND NOT EXISTS (SELECT 1 FROM json_each(j.required_labels) required
                    WHERE required.value NOT IN (SELECT value FROM json_each(s.labels)))
                GROUP BY s.id HAVING COUNT(active.id) + (SELECT coalesce(sum(slots),0) FROM worker_slots a WHERE a.worker=s.id) < s.capacity
                ORDER BY coalesce(nullif(trim(target.region),'')=trim(s.region) COLLATE NOCASE,0) DESC,
                    COUNT(active.id),s.id LIMIT 1) AS worker
            FROM jobs j LEFT JOIN trusted_jobs x ON x.job_id=j.id WHERE j.state='queued' AND j.attempts<j.max_attempts").execute(&pool).await?;
        sqlx::query("CREATE TRIGGER IF NOT EXISTS end_job_checkout AFTER UPDATE OF state ON jobs WHEN NEW.state <> 'running' BEGIN DELETE FROM job_tokens WHERE job_id=NEW.id; END").execute(&pool).await?;
        // Upgrade the existing view atomically. Log writes, checkout token use
        // and each execution poll must all observe the same live authorization.
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::raw_sql("DROP VIEW IF EXISTS active_job_attempts;
            CREATE VIEW active_job_attempts AS SELECT j.* FROM authorized_jobs j
            WHERE j.state='running' AND j.attempt_deadline>unixepoch() AND j.workflow_deadline>unixepoch()
            AND (NOT EXISTS(SELECT 1 FROM trusted_jobs WHERE job_id=j.id) OR EXISTS(
                SELECT 1 FROM live_trusted_jobs x JOIN trusted_nodes n ON n.id=j.runner_server_id WHERE x.job_id=j.id));")
            .execute(&mut *tx).await?;
        tx.commit().await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS unfinished_job_deadlines ON jobs(workflow_deadline,attempt_deadline) WHERE state IN ('queued','running')").execute(&pool).await?;
        sqlx::query("CREATE TRIGGER IF NOT EXISTS audit_job_timeout AFTER UPDATE OF state ON jobs
            WHEN OLD.state IN ('queued','running') AND NEW.state='failed' AND NEW.error IN ('workflow timeout','job timeout') BEGIN
            INSERT INTO audit_log(event) VALUES(json_object('kind','job.timed_out','run_id',NEW.run_id,'job_id',NEW.id,'attempt',NEW.attempts,'reason',NEW.error)); END")
            .execute(&pool).await?;
        sqlx::query("DELETE FROM job_tokens WHERE expires_at <= CURRENT_TIMESTAMP OR job_id IN (SELECT id FROM jobs WHERE state <> 'running')").execute(&pool).await?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        // The view is shared by list queries and outbox triggers. Its only
        // input is the compile-time enum, never database or request text.
        let names = serde_json::json!(jewel_core::RunState::ALL);
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP VIEW IF EXISTS run_state_names;
             CREATE VIEW run_state_names(name) AS SELECT value FROM json_each('{names}');"
        )))
        .execute(&mut *tx)
        .await?;
        sqlx::raw_sql(include_str!("webhooks.sql"))
            .execute(&mut *tx)
            .await?;
        // Revoke permanently, including credentials issued before an upgrade.
        // Repairing a damaged state must never reactivate an old credential.
        sqlx::raw_sql(
            "DROP VIEW IF EXISTS gateway_run_states;
             CREATE VIEW gateway_run_states AS SELECT name FROM run_state_names
             WHERE name NOT IN ('Succeeded','RolledBack','Cancelled','NeedsHuman','Paused');
             DROP TRIGGER IF EXISTS revoke_run_tokens;
             CREATE TRIGGER revoke_run_tokens AFTER UPDATE OF state ON runs
             WHEN NEW.state NOT IN (SELECT name FROM gateway_run_states) BEGIN
             UPDATE gateway_tokens SET revoked=1 WHERE run_id=NEW.id AND revoked=0; END;
             UPDATE gateway_tokens SET revoked=1 WHERE revoked=0 AND NOT EXISTS(
                SELECT 1 FROM runs r WHERE r.id=gateway_tokens.run_id
                AND r.state IN (SELECT name FROM gateway_run_states));
             CREATE TABLE IF NOT EXISTS interrupted_transfers (
                deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE);
             CREATE TRIGGER IF NOT EXISTS quarantine_agent AFTER UPDATE OF state ON runs
             WHEN NEW.state NOT IN (SELECT name FROM run_state_names) BEGIN
             UPDATE agent_dispatch SET phase='quarantined' WHERE run_id=NEW.id AND phase='running';
             UPDATE publication_intents SET revoked=1 WHERE run_id=NEW.id;
             INSERT INTO interrupted_transfers SELECT deployment_id FROM run_releases
                WHERE run_id=NEW.id AND phase='transferring' ON CONFLICT DO NOTHING; END;
             INSERT INTO interrupted_transfers SELECT b.deployment_id FROM run_releases b JOIN runs r ON r.id=b.run_id
                WHERE b.phase='transferring' AND r.state NOT IN (SELECT name FROM run_state_names) ON CONFLICT DO NOTHING;
             UPDATE agent_dispatch SET phase='quarantined' WHERE phase='running' AND EXISTS
                (SELECT 1 FROM runs r WHERE r.id=agent_dispatch.run_id AND r.state NOT IN (SELECT name FROM run_state_names));
             UPDATE publication_intents SET revoked=1 WHERE EXISTS
                (SELECT 1 FROM runs r WHERE r.id=publication_intents.run_id AND r.state NOT IN (SELECT name FROM run_state_names));",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        repository_trash::migrate(&pool).await?;
        git_access::migrate_access(&pool).await?;
        registries::migrate(&pool).await?;
        registry_pulls::migrate(&pool).await?;
        Ok(Self {
            pool,
            password_workers: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
            max_parallel_per_workflow: 0,
            workflow_artifact_bytes: 0,
            workflow_workspace_bytes: 0,
        })
    }

    /// Limit running jobs per workflow graph across all workers. Zero disables the limit.
    #[must_use]
    pub fn with_workflow_parallelism(mut self, limit: u16) -> Self {
        self.max_parallel_per_workflow = limit;
        self
    }

    /// Limit artifact bytes per workflow batch. Zero disables admission checks.
    #[must_use]
    pub fn with_workflow_artifact_bytes(mut self, limit: i64) -> Self {
        self.workflow_artifact_bytes = limit;
        self
    }

    /// The configured batch allowance is shared equally by the admission slots.
    #[must_use]
    pub fn with_workflow_workspace_mib(mut self, total: u32) -> Self {
        self.workflow_workspace_bytes = i64::from(total) << 20;
        self
    }

    fn workspace_per_slot(&self) -> Option<i64> {
        self.workflow_workspace_bytes
            .checked_div(i64::from(self.max_parallel_per_workflow))
            .filter(|&bytes| bytes > 0)
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Exercise the pool and the migrated schema without scanning the history.
    pub async fn check_ready(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT state FROM runs LIMIT 1")
            .fetch_optional(&self.pool)
            .await?;
        Ok(())
    }

    /// Probe a running or stopped instance without migrating it. Check every
    /// registry entry and sample other credential families on old and new schemas. Only the
    /// authentication result leaves the store, never a credential or row ID.
    pub async fn diagnose_database(
        path: &Path,
        key: Option<&MasterKey>,
    ) -> Result<bool, StoreError> {
        Ok(Self::diagnose_database_samples(path, key).await?.is_some())
    }

    /// None means a missing key or a failed check. Some(0) means no stored
    /// credential could confirm a well-formed key. Never expose row identities.
    pub async fn diagnose_database_samples(
        path: &Path,
        key: Option<&MasterKey>,
    ) -> Result<Option<usize>, StoreError> {
        use sqlx::{Connection, SqliteConnection};
        let options = SqliteConnectOptions::new().filename(path).read_only(true);
        let mut db = SqliteConnection::connect_with(&options).await?;
        let mut tx = db.begin().await?;
        sqlx::query("SELECT state FROM runs LIMIT 1")
            .fetch_optional(&mut *tx)
            .await?;
        let matches = match key {
            Some(key) => Self::volume_key_samples(&mut tx, key).await?,
            None => None,
        };
        tx.commit().await?;
        db.close().await?;
        Ok(matches)
    }

    async fn volume_key_samples(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        key: &MasterKey,
    ) -> Result<Option<usize>, StoreError> {
        let Some(workflow) = workflow_values::diagnose(tx, key).await? else {
            return Ok(None);
        };
        let Some(grants) = imports::diagnose(tx, key).await? else {
            return Ok(None);
        };
        let Some(registry) = registries::diagnose(tx, key).await? else {
            return Ok(None);
        };
        let mut samples = workflow + grants + registry;
        for (table, column, query) in [
            ("webhooks", "sealed", "SELECT 'webhook:'||repository_id||':'||id||':'||host, sealed FROM webhooks LIMIT 1"),
            ("server_keys", "ciphertext", "SELECT 'server-key:'||server_id, ciphertext FROM server_keys LIMIT 1"),
            ("server_rotations", "other_key", "SELECT 'server-key:'||server_id, other_key FROM server_rotations LIMIT 1"),
            ("personal_ssh_keys", "ciphertext", "SELECT 'personal-ssh:'||user_id||':'||id, ciphertext FROM personal_ssh_keys LIMIT 1"),
            ("oauth_clients", "secret", "SELECT 'oauth:'||provider||':'||client_id, secret FROM oauth_clients LIMIT 1"),
            ("import_queue", "secret", "SELECT job_id, secret FROM import_queue WHERE length(secret)>0 LIMIT 1"),
            ("proxy_hosts", "certificate", "SELECT 'proxy:'||hostname, certificate FROM proxy_hosts WHERE certificate IS NOT NULL LIMIT 1"),
            ("acme_accounts", "credentials", "SELECT 'acme:'||directory, credentials FROM acme_accounts LIMIT 1"),
            ("model_profiles", "api_key_ciphertext", "SELECT 'model-profile-api-key', CAST(api_key_ciphertext AS BLOB) FROM model_profiles WHERE api_key_ciphertext<>'' LIMIT 1"),
        ] {
            if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)")
                .bind(table).bind(column).fetch_one(&mut **tx).await? {
                continue;
            }
            if let Some((aad, mut blob)) = sqlx::query_as::<_, (String, Vec<u8>)>(query)
                .fetch_optional(&mut **tx).await? {
                if table == "model_profiles" {
                    let Ok(decoded) = URL_SAFE_NO_PAD.decode(blob) else { return Ok(None) };
                    blob = decoded;
                }
                if key.open(&blob, aad.as_bytes()).is_err() {
                    return Ok(None);
                }
                samples += 1;
            }
        }
        Ok(Some(samples))
    }

    /// A single read snapshot, with no repository, user or job identifiers.
    pub async fn activity_counts(&self) -> Result<ActivityCounts, StoreError> {
        // Aggregate each table independently. Per-token balances include live
        // reservations and are reconciled in the same transaction as usage.
        Ok(sqlx::query_as(
            "SELECT * FROM
             (SELECT count(*) runs, count(*) FILTER (WHERE state='Queued') queued_runs,
                     count(*) FILTER (WHERE state NOT IN (SELECT name FROM run_state_names)) unreadable_runs FROM runs)
             CROSS JOIN (SELECT count(*) jobs, count(*) FILTER (WHERE state='queued') queued_jobs,
                         count(*) FILTER (WHERE state='running') running_jobs FROM jobs)
             CROSS JOIN (SELECT count(*) artifact_copies,
                         count(*) FILTER (WHERE a.retention_until<=CURRENT_TIMESTAMP) expired_artifact_copies
                         FROM artifact_copies JOIN artifacts a USING(digest))
             CROSS JOIN (SELECT count(*) pending_artifact_uploads,
                         count(*) FILTER (WHERE due<=unixepoch()) overdue_artifact_uploads FROM artifact_uploads)
             CROSS JOIN (SELECT count(receipt) release_archive_receipts FROM release_archives)
             CROSS JOIN (SELECT count(*) pending_repository_creations FROM repository_creations)
             CROSS JOIN (SELECT count(*) pending_repository_renames FROM repository_rename_intents)
             CROSS JOIN (SELECT count(*) pending_registry_pulls FROM registry_pulls WHERE state='pending')
             CROSS JOIN (SELECT count(*) pending_default_branches FROM default_branch_intents)
             CROSS JOIN (SELECT count(*) unresolved_import_installs FROM import_installs p
                         JOIN import_items i ON p.item_id=i.id LEFT JOIN import_queue q ON i.job_id=q.job_id
                         WHERE q.job_id IS NULL OR q.deadline<=unixepoch())
             CROSS JOIN (SELECT count(*) pending_pushes, count(*) FILTER (WHERE confirmed=0) unconfirmed_pushes,
                         count(*) FILTER (WHERE failures>0) retrying_pushes FROM pending_pushes WHERE done=0)
             CROSS JOIN (SELECT count(*) unresolved_pushes FROM pending_pushes WHERE done=1 AND confirmed=0 AND unresolved=1)
             CROSS JOIN (SELECT count(*) FILTER (WHERE state='pending') webhook_pending,
                         count(*) FILTER (WHERE state='failed') webhook_failed FROM webhook_deliveries)
             CROSS JOIN (SELECT coalesce(sum(dropped),0) webhook_dropped FROM webhooks)
             CROSS JOIN (SELECT count(*) deployments, count(*) FILTER (WHERE state='succeeded') succeeded,
                         count(*) FILTER (WHERE state IN ('succeeded','failed','rolled_back')) finished FROM deployments)
             CROSS JOIN (SELECT count(*) retrying_releases, count(*) FILTER (WHERE alerted) stalled_releases FROM release_retries)
             CROSS JOIN (SELECT count(*) interrupted_releases FROM run_releases WHERE phase='inspection')
             CROSS JOIN (SELECT count(*) pending_key_rotations FROM server_rotations)
             CROSS JOIN (SELECT count(*) FILTER (WHERE status!='revoked') servers,
                          count(*) FILTER (WHERE status='revoking') pending_revocations,
                          count(*) FILTER (WHERE status='ready') ready,
                         count(*) FILTER (WHERE status='ready' AND disk='unknown') disk_unknown,
                         count(*) FILTER (WHERE status='ready' AND disk IN ('disk_low','disk_critical')) disk_low,
                         count(*) FILTER (WHERE status='ready' AND disk='disk_critical') disk_critical,
                         count(*) FILTER (WHERE status='ready' AND cleanup_error) cleanup_errors
                         FROM server_storage_v1)
             CROSS JOIN (SELECT count(*) FILTER (WHERE level='unknown') artifact_unknown,
                         count(*) FILTER (WHERE level IN ('artifact_low','artifact_full')) artifact_low,
                         count(*) FILTER (WHERE level='artifact_full') artifact_full FROM artifact_pressure_v1)
             CROSS JOIN (SELECT count(*) FILTER (WHERE level='unknown') cache_unknown,
                         count(*) FILTER (WHERE level='cache_high') cache_high FROM build_cache_pressure_v1)
             CROSS JOIN (SELECT coalesce(sum(request_count),0) requests,
                         coalesce(sum(used_input),0) input_tokens, coalesce(sum(used_output),0) output_tokens
                         FROM gateway_tokens)",
        )
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn append_audit(&self, event: &str) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO audit_log (event) VALUES (?)")
            .bind(event)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Read an existing database without applying migrations. SQLite includes
    /// committed WAL frames in the snapshot, even after an unclean shutdown.
    pub async fn offline_snapshot(
        path: &Path,
        output: Option<&Path>,
    ) -> Result<Vec<(String, String)>, StoreError> {
        use sqlx::{Connection, SqliteConnection};
        let options = SqliteConnectOptions::new().filename(path).read_only(true);
        let mut db = SqliteConnection::connect_with(&options).await?;
        let integrity: String = sqlx::query_scalar("PRAGMA integrity_check(1)")
            .fetch_one(&mut db)
            .await?;
        if integrity != "ok"
            || sqlx::query("PRAGMA foreign_key_check")
                .fetch_optional(&mut db)
                .await?
                .is_some()
        {
            return Err(StoreError::InvalidValue(
                "database integrity check failed".into(),
            ));
        }
        if sqlx::query(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='default_branch_intents'",
        )
        .fetch_optional(&mut db)
        .await?
        .is_some()
            && sqlx::query("SELECT 1 FROM default_branch_intents LIMIT 1")
                .fetch_optional(&mut db)
                .await?
                .is_some()
        {
            return Err(StoreError::InvalidValue(
                "pending default branch change; recover before backup or restore".into(),
            ));
        }
        if sqlx::query(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='repository_rename_intents'",
        )
        .fetch_optional(&mut db)
        .await?
        .is_some()
            && sqlx::query("SELECT 1 FROM repository_rename_intents LIMIT 1")
                .fetch_optional(&mut db)
                .await?
                .is_some()
        {
            return Err(StoreError::InvalidValue(
                "pending repository rename; recover before backup or restore".into(),
            ));
        }
        let repos = sqlx::query_as("SELECT owner,name FROM repositories ORDER BY owner,name")
            .fetch_all(&mut db)
            .await?;
        if let Some(out) = output {
            let dest = out
                .to_str()
                .ok_or_else(|| StoreError::InvalidValue("backup path must be UTF-8".into()))?;
            sqlx::query("VACUUM INTO ?")
                .bind(dest)
                .execute(&mut db)
                .await?;
        }
        db.close().await?;
        Ok(repos)
    }

    pub async fn preflight_migrations(path: &Path) -> Result<(), StoreError> {
        let staged = Self::connect(path).await?;
        staged.pool.close().await;
        Self::offline_snapshot(path, None).await?;
        Ok(())
    }

    pub async fn create_user(
        &self,
        id: &str,
        input: &CreateUserInput<'_>,
    ) -> Result<UserRecord, StoreError> {
        validate_name(input.username, "username")?;
        if input.display_name.trim().is_empty() || input.kind.trim().is_empty() {
            return Err(StoreError::InvalidValue("user fields".into()));
        }
        let inserted = sqlx::query("INSERT INTO users (id, username, display_name, kind) SELECT ?1, ?2, ?3, ?4
            WHERE NOT EXISTS(SELECT 1 FROM users WHERE username=?2 COLLATE NOCASE AND (kind='agent' OR ?4='agent'))
            AND (?4<>'agent' OR (NOT EXISTS(SELECT 1 FROM organizations WHERE slug=?2 COLLATE NOCASE)
                AND NOT EXISTS(SELECT 1 FROM repositories WHERE owner=?2 COLLATE NOCASE)))")
            .bind(id)
            .bind(input.username)
            .bind(input.display_name)
            .bind(input.kind)
            .execute(&self.pool)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        self.user(id).await
    }

    pub async fn user(&self, id: &str) -> Result<UserRecord, StoreError> {
        sqlx::query_as(
            "SELECT id, username, display_name, kind, created_at FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn setup_required(&self) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM users)")
            .fetch_one(&self.pool)
            .await?)
    }

    pub async fn user_by_username(&self, username: &str) -> Result<UserRecord, StoreError> {
        sqlx::query_as(
            "SELECT id, username, display_name, kind, created_at FROM users WHERE username = ?",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn ensure_bootstrap_admin(&self) -> Result<Option<String>, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?;
        if count > 0 {
            return Ok(None);
        }
        let password = random_token(24);
        let password_hash = self.password_work(&password, hash_password).await?;
        let user_id = uuid::Uuid::now_v7().to_string();
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO users (id, username, display_name, kind, is_superadmin) VALUES (?, 'admin', 'Jewel Administrator', 'human', 1)",
        )
        .bind(&user_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO auth_accounts (user_id, password_hash, must_change_password) VALUES (?, ?, 1)",
        )
        .bind(&user_id)
        .bind(password_hash)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Some(password))
    }

    // Keep memory-hard work off the HTTP executor. The worker owns its slot
    // until it finishes, even if the requesting client disconnects.
    async fn password_work<T: Send + 'static>(
        &self,
        password: &str,
        work: impl FnOnce(&str) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let slot = self
            .password_workers
            .clone()
            .try_acquire_owned()
            .map_err(|_| StoreError::PasswordBusy)?;
        let password = password.to_owned();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            work(&password)
        })
        .await
        .map_err(|_| StoreError::PasswordBusy)?
    }

    pub async fn password_login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(AuthUserRecord, String), StoreError> {
        let row = sqlx::query_as::<_, (String, String, String, String, String, i64, String, i64)>(
            "SELECT u.id, u.username, u.display_name, u.kind, u.created_at, u.is_superadmin, a.password_hash, a.must_change_password FROM users u JOIN auth_accounts a ON a.user_id = u.id WHERE u.username = ?",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            // Match the Argon2 cost for unknown accounts, without storing a hash.
            self.password_work(password, hash_password).await?;
            return Err(StoreError::InvalidValue("invalid credentials".into()));
        };
        let hash = row.6;
        let verified = self
            .password_work(password, move |password| {
                verify_password(&hash, password)?;
                Ok(hash)
            })
            .await?;
        let token = self.issue_password_session(&row.0, &verified).await?;
        Ok((
            AuthUserRecord {
                user: UserRecord {
                    id: row.0,
                    username: row.1,
                    display_name: row.2,
                    kind: row.3,
                    created_at: row.4,
                },
                is_superadmin: row.5 != 0,
                must_change_password: row.7 != 0,
            },
            token,
        ))
    }

    async fn issue_password_session(
        &self,
        user_id: &str,
        verified: &str,
    ) -> Result<String, StoreError> {
        // A concurrent password change must either revoke this session or
        // prevent its creation. Never hold a write lock during verification.
        let token = random_token(32);
        let result = sqlx::query(
            "INSERT INTO auth_sessions (token_hash, user_id, expires_at)
             SELECT ?, user_id, datetime('now', '+30 days') FROM auth_accounts WHERE user_id=? AND password_hash=?",
        )
        .bind(hash_token(&token))
        .bind(user_id)
        .bind(verified)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidValue("invalid credentials".into()));
        }
        Ok(token)
    }

    pub async fn revoke_session(&self, token: &str) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(hash_token(token))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn session_user(&self, token: &str) -> Result<Option<UserRecord>, StoreError> {
        Ok(self
            .session_auth_user(token)
            .await?
            .map(|record| record.user))
    }

    pub async fn session_auth_user(
        &self,
        token: &str,
    ) -> Result<Option<AuthUserRecord>, StoreError> {
        let row = sqlx::query_as::<_, (String, String, String, String, String, i64, i64)>(
            "SELECT u.id, u.username, u.display_name, u.kind, u.created_at, u.is_superadmin, a.must_change_password FROM auth_sessions s JOIN users u ON u.id = s.user_id JOIN auth_accounts a ON a.user_id = u.id WHERE s.token_hash = ? AND s.expires_at > CURRENT_TIMESTAMP",
        )
        .bind(hash_token(token))
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| AuthUserRecord {
            user: UserRecord {
                id: row.0,
                username: row.1,
                display_name: row.2,
                kind: row.3,
                created_at: row.4,
            },
            is_superadmin: row.5 != 0,
            must_change_password: row.6 != 0,
        }))
    }

    pub async fn update_credentials(
        &self,
        user_id: &str,
        username: &str,
        password: &str,
    ) -> Result<UserRecord, StoreError> {
        self.change_credentials(user_id, username, password, None)
            .await
    }

    pub async fn change_credentials(
        &self,
        user_id: &str,
        username: &str,
        password: &str,
        session: Option<&str>,
    ) -> Result<UserRecord, StoreError> {
        validate_name(username, "username")?;
        if password.chars().count() < 12 {
            return Err(StoreError::InvalidValue(
                "password must contain at least 12 characters".into(),
            ));
        }
        let password_hash = self.password_work(password, hash_password).await?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND (is_superadmin OR username=?))",
        )
        .bind(user_id)
        .bind(username)
        .fetch_one(&mut *transaction)
        .await?
        {
            return Err(StoreError::Forbidden);
        }
        if let Some(token) = session {
            let current = hash_token(token);
            if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE user_id=? AND token_hash=? AND expires_at>CURRENT_TIMESTAMP)").bind(user_id).bind(&current).fetch_one(&mut *transaction).await? {return Err(StoreError::Forbidden);}
        }
        sqlx::query("DELETE FROM auth_sessions WHERE user_id=? AND token_hash IS NOT ?")
            .bind(user_id)
            .bind(session.map(hash_token))
            .execute(&mut *transaction)
            .await?;
        git_tokens::password_changed(&mut transaction, user_id).await?;
        let updated = sqlx::query("UPDATE users SET username = ?1, display_name = ?2 WHERE id = ?3
            AND (username=?1 OR NOT EXISTS(SELECT 1 FROM users WHERE username=?1 COLLATE NOCASE AND kind='agent'))")
            .bind(username)
            .bind(username)
            .bind(user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query(
            "UPDATE auth_accounts SET password_hash = ?, must_change_password = 0, updated_at = CURRENT_TIMESTAMP WHERE user_id = ?",
        )
        .bind(password_hash)
        .bind(user_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        self.user(user_id).await
    }

    pub async fn create_external_identity(
        &self,
        id: &str,
        input: &CreateExternalIdentityInput<'_>,
    ) -> Result<ExternalIdentityRecord, StoreError> {
        if input.user_id.trim().is_empty()
            || input.provider_user_id.trim().is_empty()
            || input.login.trim().is_empty()
            || !matches!(input.provider, "github" | "gitee")
        {
            return Err(StoreError::InvalidValue("external identity".into()));
        }
        serde_json::from_str::<Vec<String>>(input.verified_emails)
            .map_err(|_| StoreError::InvalidValue("verified emails".into()))?;
        sqlx::query("INSERT INTO external_identities (id, user_id, provider, provider_user_id, login, verified_emails) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(id)
            .bind(input.user_id)
            .bind(input.provider)
            .bind(input.provider_user_id)
            .bind(input.login)
            .bind(input.verified_emails)
            .execute(&self.pool)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        self.external_identity(id).await
    }

    pub async fn external_identity(&self, id: &str) -> Result<ExternalIdentityRecord, StoreError> {
        sqlx::query_as("SELECT id, user_id, provider, provider_user_id, login, verified_emails, linked_at FROM external_identities WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn external_identities(&self) -> Result<Vec<ExternalIdentityRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT id, user_id, provider, provider_user_id, login, verified_emails, linked_at FROM external_identities ORDER BY linked_at DESC")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn create_import_job(
        &self,
        id: &str,
        input: &CreateImportJobInput<'_>,
    ) -> Result<ImportJobRecord, StoreError> {
        if input.user_id.trim().is_empty() || !matches!(input.provider, "github" | "gitee") {
            return Err(StoreError::InvalidValue("import provider".into()));
        }
        sqlx::query(
            "INSERT INTO import_jobs (id, user_id, provider, state) VALUES (?, ?, ?, 'queued')",
        )
        .bind(id)
        .bind(input.user_id)
        .bind(input.provider)
        .execute(&self.pool)
        .await?;
        self.import_job(id).await
    }

    pub async fn import_job(&self, id: &str) -> Result<ImportJobRecord, StoreError> {
        sqlx::query_as("SELECT id, user_id, provider, state, cursor, imported, skipped, failed, created_at, updated_at FROM import_jobs WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn import_jobs(&self) -> Result<Vec<ImportJobRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT id, user_id, provider, state, cursor, imported, skipped, failed, created_at, updated_at FROM import_jobs ORDER BY created_at DESC")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn create_import_item(
        &self,
        id: &str,
        input: &CreateImportItemInput<'_>,
    ) -> Result<ImportItemRecord, StoreError> {
        validate_name(input.target_owner, "target owner")?;
        validate_name(input.target_name, "target name")?;
        if input.source_url.trim().is_empty() {
            return Err(StoreError::InvalidValue("source URL".into()));
        }
        self.import_job(input.job_id).await?;
        sqlx::query("INSERT INTO import_items (id, job_id, source_url, target_owner, target_name, state) VALUES (?, ?, ?, ?, ?, 'queued')")
            .bind(id)
            .bind(input.job_id)
            .bind(input.source_url)
            .bind(input.target_owner)
            .bind(input.target_name)
            .execute(&self.pool)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        self.import_item(id).await
    }

    pub async fn import_item(&self, id: &str) -> Result<ImportItemRecord, StoreError> {
        sqlx::query_as("SELECT id, job_id, source_url, target_owner, target_name, state, error FROM import_items WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn import_items(&self, job_id: &str) -> Result<Vec<ImportItemRecord>, StoreError> {
        self.import_job(job_id).await?;
        Ok(sqlx::query_as("SELECT id, job_id, source_url, target_owner, target_name, state, error FROM import_items WHERE job_id = ? ORDER BY rowid")
            .bind(job_id)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn update_import_item_state(
        &self,
        id: &str,
        state: &str,
        error: Option<&str>,
    ) -> Result<ImportItemRecord, StoreError> {
        if !matches!(
            state,
            "queued" | "running" | "succeeded" | "failed" | "cancelled" | "skipped"
        ) {
            return Err(StoreError::InvalidValue("import item state".into()));
        }
        sqlx::query("UPDATE import_items SET state = ?, error = ? WHERE id = ?")
            .bind(state)
            .bind(error)
            .bind(id)
            .execute(&self.pool)
            .await?;
        self.import_item(id).await
    }

    pub async fn update_import_job_state(
        &self,
        id: &str,
        state: &str,
        cursor: Option<&str>,
    ) -> Result<ImportJobRecord, StoreError> {
        if !matches!(
            state,
            "queued" | "running" | "paused" | "succeeded" | "failed" | "cancelled"
        ) {
            return Err(StoreError::InvalidValue("import state".into()));
        }
        sqlx::query("UPDATE import_jobs SET state = ?, cursor = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
            .bind(state)
            .bind(cursor)
            .bind(id)
            .execute(&self.pool)
            .await?;
        self.import_job(id).await
    }

    pub async fn create_organization(
        &self,
        id: &str,
        input: &CreateOrganizationInput<'_>,
    ) -> Result<OrganizationRecord, StoreError> {
        validate_name(input.slug, "organization slug")?;
        if input.name.trim().is_empty() {
            return Err(StoreError::InvalidValue("organization name".into()));
        }
        let inserted=sqlx::query("INSERT INTO organizations (id, name, slug) SELECT ?, ?, ?
            WHERE NOT EXISTS(SELECT 1 FROM users u LEFT JOIN auth_accounts a ON a.user_id=u.id
                WHERE u.username=? COLLATE NOCASE AND (u.kind='agent' OR (a.user_id IS NOT NULL AND NOT u.is_superadmin)))")
            .bind(id)
            .bind(input.name)
            .bind(input.slug)
            .bind(input.slug)
            .execute(&self.pool)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        self.organization(id).await
    }

    pub async fn organization(&self, id: &str) -> Result<OrganizationRecord, StoreError> {
        sqlx::query_as("SELECT id, name, slug, created_at FROM organizations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn repository(&self, id: &str) -> Result<RepositoryRecord, StoreError> {
        sqlx::query_as("SELECT id, owner, name, default_branch, visibility, created_at FROM active_repositories WHERE id = ?")
            .bind(id).fetch_optional(&self.pool).await?.ok_or(StoreError::NotFound)
    }

    pub async fn repositories(&self) -> Result<Vec<RepositoryRecord>, StoreError> {
        Self::repositories_in(&mut *self.pool.acquire().await?).await
    }

    async fn repositories_in(
        db: &mut sqlx::SqliteConnection,
    ) -> Result<Vec<RepositoryRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT id, owner, name, default_branch, visibility, created_at FROM active_repositories ORDER BY created_at DESC")
            .fetch_all(db).await?)
    }

    pub async fn create_task(
        &self,
        id: &str,
        input: &CreateTaskInput<'_>,
    ) -> Result<TaskRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let task = Self::insert_task(&mut tx, id, input).await?;
        tx.commit().await?;
        Ok(task)
    }

    async fn insert_task(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
        input: &CreateTaskInput<'_>,
    ) -> Result<TaskRecord, StoreError> {
        if input.title.trim().is_empty()
            || input.title.len() > 200
            || input.description.len() > 100_000
        {
            return Err(StoreError::InvalidValue("task title or description".into()));
        }
        if !matches!(input.mode, "single" | "group") {
            return Err(StoreError::InvalidValue("task mode".into()));
        }
        if !matches!(
            input.merge_policy,
            "auto" | "human_required" | "agent_plus_human"
        ) {
            return Err(StoreError::InvalidValue("merge policy".into()));
        }
        if input.max_rework > 20 {
            return Err(StoreError::InvalidValue("max rework".into()));
        }
        let repository: String =
            sqlx::query_scalar("SELECT id FROM active_repositories WHERE owner = ? AND name = ?")
                .bind(input.owner)
                .bind(input.repository)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        Ok(sqlx::query_as("INSERT INTO tasks (id, repository_id, title, description, mode, merge_policy, max_rework) VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING *, ? AS repository_owner, ? AS repository_name")
            .bind(id)
            .bind(repository)
            .bind(input.title)
            .bind(input.description)
            .bind(input.mode)
            .bind(input.merge_policy)
            .bind(input.max_rework)
            .bind(input.owner)
            .bind(input.repository)
            .fetch_one(&mut **tx).await?)
    }

    pub async fn task(&self, id: &str) -> Result<TaskRecord, StoreError> {
        Self::task_in(&mut *self.pool.acquire().await?, id).await
    }

    async fn task_in(db: &mut sqlx::SqliteConnection, id: &str) -> Result<TaskRecord, StoreError> {
        sqlx::query_as("SELECT t.id, t.repository_id, r.owner AS repository_owner, r.name AS repository_name, t.title, t.description, t.mode, t.merge_policy, t.max_rework, t.created_at FROM tasks t JOIN repositories r ON r.id = t.repository_id WHERE t.id = ?")
            .bind(id).fetch_optional(db).await?.ok_or(StoreError::NotFound)
    }

    #[cfg(test)]
    async fn tasks(&self) -> Result<Vec<TaskRecord>, StoreError> {
        self.dashboard(None).await?.tasks().await
    }

    pub async fn create_pull_request(
        &self,
        id: &str,
        session: Option<&str>,
        input: &CreatePullRequestInput<'_>,
    ) -> Result<PullRequestRecord, StoreError> {
        if input.title.trim().is_empty()
            || input.title.len() > 200
            || input.body.len() > 100_000
            || input.source_branch.is_empty()
            || input.source_branch.contains(' ')
        {
            return Err(StoreError::InvalidValue("pull request fields".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (repository_id, default): (String, String) = sqlx::query_as(
            "SELECT id, default_branch FROM active_repositories WHERE owner = ? AND name = ?",
        )
        .bind(input.owner)
        .bind(input.repository)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        if let Some(token) = session {
            issues::project_writer(&mut tx, token, &repository_id).await?;
        } else if !matches!(audit_actor().as_str(), "api-token" | "system") {
            return Err(StoreError::Forbidden);
        }
        let target = input.target_branch.unwrap_or(&default);
        default_branch::available(&mut tx, &repository_id).await?;
        if target.is_empty() || target.contains(' ') || target == input.source_branch {
            return Err(StoreError::InvalidValue("pull request fields".into()));
        }
        let inserted=sqlx::query("INSERT INTO pull_requests (id, repository_id, title, body, source_branch, target_branch)
            SELECT ?, ?, ?, ?, ?, ? WHERE NOT EXISTS (
                SELECT 1 FROM agent_dispatch a JOIN runs r ON r.id=a.run_id JOIN tasks t ON t.id=r.task_id
                WHERE t.repository_id=? AND 'agent/'||r.id=?)")
            .bind(id)
            .bind(&repository_id)
            .bind(input.title)
            .bind(input.body)
            .bind(input.source_branch)
            .bind(target)
            .bind(&repository_id)
            .bind(input.source_branch)
            .execute(&mut *tx)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        let result = sqlx::query_as("SELECT * FROM forge_pulls WHERE id=?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        schedules::audit(&mut tx, serde_json::json!({
            "event":"pull_request.created", "actor":audit_actor(), "repository_id":repository_id,
            "pull_request_id":id, "edit_revision":0
        })).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub async fn pull_request(&self, id: &str) -> Result<PullRequestRecord, StoreError> {
        Self::pull_in(&mut *self.pool.acquire().await?, id).await
    }

    async fn pull_in(
        db: &mut sqlx::SqliteConnection,
        id: &str,
    ) -> Result<PullRequestRecord, StoreError> {
        sqlx::query_as("SELECT * FROM forge_pulls WHERE id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn pull_detail(
        &self,
        id: &str,
        session: Option<&str>,
    ) -> Result<(PullRequestRecord, Option<PullPublication>), StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::check_pr_reader(&mut tx, id, session).await?;
        let pull = Self::pull_in(&mut tx, id).await?;
        let publication = Self::pull_publication_in(&mut tx, id).await?;
        tx.commit().await?;
        Ok((pull, publication))
    }

    pub async fn read_pull(
        &self,
        id: &str,
        session: Option<&str>,
    ) -> Result<PullRequestRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::check_pr_reader(&mut tx, id, session).await?;
        let pull = Self::pull_in(&mut tx, id).await?;
        tx.commit().await?;
        Ok(pull)
    }

    #[cfg(test)]
    async fn pull_requests(&self) -> Result<Vec<PullRequestRecord>, StoreError> {
        self.list_pulls(None).await
    }

    pub async fn list_pulls(
        &self,
        session: Option<&str>,
    ) -> Result<Vec<PullRequestRecord>, StoreError> {
        self.dashboard(session).await?.pulls().await
    }

    pub async fn issue(&self, id: &str) -> Result<IssueRecord, StoreError> {
        sqlx::query_as("SELECT * FROM issue_details WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn issue_comments(
        &self,
        issue_id: &str,
    ) -> Result<Vec<IssueCommentRecord>, StoreError> {
        sqlx::query_scalar::<_, String>("SELECT id FROM issues WHERE id = ?")
            .bind(issue_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)?;
        Ok(sqlx::query_as(
            "SELECT * FROM forge_comments WHERE issue_id = ? ORDER BY created_at ASC, id ASC",
        )
        .bind(issue_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn issues_for_repository(
        &self,
        owner: &str,
        repository: &str,
    ) -> Result<Vec<IssueRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT * FROM issue_details WHERE repository_owner = ? AND repository_name = ? ORDER BY created_at DESC, id DESC")
            .bind(owner)
            .bind(repository)
            .fetch_all(&self.pool)
            .await?)
    }

    #[cfg(test)]
    async fn create_review(
        &self,
        id: &str,
        input: &CreateReviewInput<'_>,
    ) -> Result<ReviewRecord, StoreError> {
        self.insert_review(id, input, None, 0, None).await
    }

    pub async fn create_review_at(
        &self,
        id: &str,
        input: &CreateReviewInput<'_>,
        inline: Option<InlineReview<'_>>,
        edit_revision: i64,
        session: &str,
    ) -> Result<ReviewRecord, StoreError> {
        if input.reviewer_id != audit_actor() {
            return Err(StoreError::Forbidden);
        }
        self.insert_review(id, input, inline, edit_revision, Some(session))
            .await
    }

    async fn insert_review(
        &self,
        id: &str,
        input: &CreateReviewInput<'_>,
        inline: Option<InlineReview<'_>>,
        edit_revision: i64,
        session: Option<&str>,
    ) -> Result<ReviewRecord, StoreError> {
        let anchor = inline.as_ref().map(|line| line.anchor);
        let annotation = inline.and_then(|line| line.annotation);
        if anchor.is_some_and(|a| {
            input.decision != "comment"
                || input.body.trim().is_empty()
                || a.path.is_empty()
                || a.line == 0
                || !matches!(a.side.as_str(), "source" | "target")
                || annotation.is_some_and(|note| !note.valid())
        }) {
            return Err(StoreError::InvalidValue("inline comment".into()));
        }
        if input.source_oid.is_empty() || input.target_oid.is_empty() || input.body.len() > 100_000
        {
            return Err(StoreError::InvalidValue("review fields".into()));
        }
        if !matches!(input.decision, "comment" | "approve" | "request_changes") {
            return Err(StoreError::InvalidValue("review decision".into()));
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(session) = session {
            pr_changes::check_session(&mut transaction, input.pull_request_id, session).await?;
        }
        let user: UserRecord = sqlx::query_as("SELECT * FROM users WHERE id=?")
            .bind(input.reviewer_id)
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(StoreError::NotFound)?;
        if input.decision == "approve" && user.kind != "human" {
            return Err(StoreError::InvalidTransition(
                "human approval required".into(),
            ));
        }
        let result = sqlx::query("INSERT INTO reviews (id, pull_request_id, reviewer, decision, body, edit_revision)
            SELECT ?, id, ?, ?, ?, edit_revision FROM pull_requests WHERE id = ? AND edit_revision=? AND state = 'open'
            AND id NOT IN (SELECT local_id FROM import_origins) AND id NOT IN (SELECT pr_id FROM merge_intents)")
            .bind(id)
            .bind(&user.username)
            .bind(input.decision)
            .bind(input.body)
            .bind(input.pull_request_id)
            .bind(edit_revision)
            .execute(&mut *transaction)
            .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("INSERT INTO review_revisions (review_id, reviewer_id, source_oid, target_oid) VALUES (?, ?, ?, ?)")
            .bind(id).bind(&user.id).bind(input.source_oid).bind(input.target_oid)
            .execute(&mut *transaction).await?;
        if let Some(anchor) = anchor {
            sqlx::query("INSERT INTO review_anchors(review_id, anchor) VALUES (?, ?)")
                .bind(id)
                .bind(sqlx::types::Json(anchor))
                .execute(&mut *transaction)
                .await?;
        }
        if let Some(note) = annotation {
            sqlx::query("INSERT INTO review_annotations(review_id, annotation) VALUES (?, ?)")
                .bind(id)
                .bind(sqlx::types::Json(note))
                .execute(&mut *transaction)
                .await?;
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(
                serde_json::json!({"event":"pull_request.reviewed", "actor":user.id,
                "review_id":id, "pull_request_id":input.pull_request_id, "decision":input.decision,
                "source_oid":input.source_oid, "target_oid":input.target_oid,"inline":anchor.is_some(),"edit_revision":edit_revision,
                "severity": annotation.map(|note| note.severity)})
                .to_string(),
            )
            .execute(&mut *transaction)
            .await?;
        if input.decision == "request_changes" {
            if let Some(run) = Self::pr_run(&mut transaction, input.pull_request_id).await? {
                if run.state == "Reviewing" {
                    let reason = serde_json::json!({"kind":"request_changes", "review_id":id,
                        "pull_request_id":input.pull_request_id, "source_oid":input.source_oid,
                        "target_oid":input.target_oid})
                    .to_string();
                    Self::transition_in(
                        &mut transaction,
                        &run.id,
                        jewel_core::RunState::Rework,
                        &reason,
                    )
                    .await?;
                }
            }
        }
        if anchor.is_none()
            && input.decision == "comment"
            && matches!(input.body.trim(), "/hold" | "/unhold" | "/retest")
        {
            Self::pool_command(
                &mut transaction,
                input.pull_request_id,
                &user.id,
                input.body.trim(),
            )
            .await?;
        }
        let receipt = sqlx::query_as(review_select!("WHERE r.id = ?"))
            .bind(id)
            .fetch_one(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(receipt)
    }

    pub async fn reviews(&self, pull_request_id: &str) -> Result<Vec<ReviewRecord>, StoreError> {
        self.pull_request(pull_request_id).await?;
        Self::reviews_in(&mut *self.pool.acquire().await?, pull_request_id).await
    }

    pub async fn read_reviews(
        &self,
        id: &str,
        session: Option<&str>,
    ) -> Result<Vec<ReviewRecord>, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::check_pr_reader(&mut tx, id, session).await?;
        let rows = Self::reviews_in(&mut tx, id).await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn reviews_in(
        db: &mut sqlx::SqliteConnection,
        pull_request_id: &str,
    ) -> Result<Vec<ReviewRecord>, StoreError> {
        Ok(sqlx::query_as(review_select!(
            "WHERE r.pull_request_id = ? ORDER BY r.rowid"
        ))
        .bind(pull_request_id)
        .fetch_all(db)
        .await?)
    }

    // A branch name alone does not bind another repository's Run or a non-default target.
    async fn pr_run(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
    ) -> Result<Option<RunRecord>, StoreError> {
        let run: Option<RunRecord> = sqlx::query_as("SELECT r.* FROM pull_requests p
            JOIN repositories repo ON repo.id=p.repository_id AND p.target_branch=repo.default_branch
            JOIN runs r ON r.id=substr(p.source_branch,7)
            JOIN tasks t ON t.id=r.task_id AND t.repository_id=p.repository_id
            WHERE p.id=? AND p.source_branch='agent/'||r.id
            AND NOT EXISTS (SELECT 1 FROM agent_dispatch a WHERE a.run_id=r.id AND a.pr_id IS NOT p.id)")
            .bind(id).fetch_optional(&mut **tx).await?;
        if let Some(record) = &run {
            parse_run_state(&record.state)?;
        }
        Ok(run)
    }

    pub async fn merged_revisions(
        &self,
        id: &str,
    ) -> Result<Option<(String, String, String, String)>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT source_oid,target_oid,merge_oid,method FROM merge_revisions WHERE pr_id=?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    #[cfg(test)]
    async fn merge_pull_request(
        &self,
        id: &str,
        source_oid: &str,
        target_oid: &str,
        publish: impl FnOnce() -> Result<String, StoreError>,
    ) -> Result<PullRequestRecord, StoreError> {
        self.merge_checked(id, source_oid, target_oid, None, &empty_paths(), publish)
            .await
    }

    #[cfg(test)]
    async fn merge_checked(
        &self,
        id: &str,
        source_oid: &str,
        target_oid: &str,
        tree: Option<&str>,
        evidence: &MergePaths,
        publish: impl FnOnce() -> Result<String, StoreError>,
    ) -> Result<PullRequestRecord, StoreError> {
        let attempt = self
            .prepare_checked(
                (id, 0, None),
                source_oid,
                target_oid,
                tree,
                evidence,
                || {
                    Ok(PreparedMerge {
                        method: Default::default(),
                        tree_oid: tree.unwrap_or("manual").into(),
                        merge_oid: publish()?,
                    })
                },
            )
            .await?;
        assert!(self.resolve_merge(&attempt, false, |_| Ok(true)).await?);
        self.pull_request(id).await
    }

    /// Reserve the reviewed pair before touching Git refs. The reservation
    /// freezes the decision until publication or an evidenced abort.
    pub async fn prepare_checked(
        &self,
        (id, edit_revision, session): (&str, i64, Option<&str>),
        source_oid: &str,
        target_oid: &str,
        tree: Option<&str>,
        evidence: &MergePaths,
        prepare: impl FnOnce() -> Result<PreparedMerge, StoreError>,
    ) -> Result<String, StoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(session) = session {
            pr_changes::check_session(&mut transaction, id, session).await?;
        }
        let (state, current): (String, i64) = sqlx::query_as("SELECT state,edit_revision FROM pull_requests WHERE id = ? AND id NOT IN (SELECT local_id FROM import_origins)")
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(StoreError::NotFound)?;
        if current != edit_revision {
            return Err(StoreError::PullRequestChanged);
        }
        if state != "open" || sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM merge_intents m JOIN pull_requests p ON p.repository_id=m.repository_id AND p.target_branch=m.target_branch WHERE p.id=?1)
            OR EXISTS(SELECT 1 FROM switching_repositories d JOIN pull_requests p USING(repository_id) WHERE p.id=?1)")
            .bind(id).fetch_one(&mut *transaction).await? {
            return Err(StoreError::Conflict);
        }
        let (approved, blocked): (i64, i64) = sqlx::query_as(
            "WITH latest AS (
                SELECT r.decision, u.kind, ROW_NUMBER() OVER (PARTITION BY r.reviewer_id ORDER BY r.sequence DESC) AS position
                FROM current_pr_decisions r JOIN users u ON u.id = r.reviewer_id
                WHERE r.pull_request_id = ? AND r.source_oid = ? AND r.target_oid = ?
            ) SELECT COUNT(*) FILTER (WHERE decision = 'approve' AND kind = 'human'),
                     COUNT(*) FILTER (WHERE decision = 'request_changes') FROM latest WHERE position = 1",
        )
        .bind(id)
        .bind(source_oid)
        .bind(target_oid)
        .fetch_one(&mut *transaction)
        .await?;
        let auto = Self::check_auto(&mut transaction, id, source_oid, target_oid, tree).await?;
        if (!auto && approved == 0) || blocked > 0 {
            return Err(StoreError::InvalidTransition(
                "current revisions require human approval and no outstanding changes".into(),
            ));
        }
        let approvals =
            Self::path_approvals_in(&mut transaction, id, source_oid, target_oid, evidence).await?;
        if approvals.iter().any(|r| !r.approved) {
            if auto {
                sqlx::query("INSERT OR REPLACE INTO merge_signature_wait(pr_id,job_id) SELECT pr_id,job_id FROM merge_candidates WHERE pr_id=?")
                    .bind(id).execute(&mut *transaction).await?;
                Self::notify_signers(&mut transaction, id, &approvals).await?;
                transaction.commit().await?;
            }
            return Err(StoreError::PathApprovalRequired);
        }
        use jewel_core::RunState;
        let run = Self::pr_run(&mut transaction, id).await?;
        if auto && run.is_none() {
            return Err(StoreError::Conflict);
        }
        if let Some(run) = &run {
            if run.state != "Reviewing" || Self::merge_pending(&mut transaction, &run.id).await? {
                return Err(StoreError::Conflict);
            }
            if !Self::review_ready(&mut transaction, run, id, source_oid, target_oid).await? {
                transaction.commit().await?;
                return Err(StoreError::InvalidTransition(
                    "current revisions require Agent review".into(),
                ));
            }
        }
        let prepared = match prepare() {
            Err(StoreError::MergeConflict(paths)) => {
                let reason = serde_json::json!({"kind":"merge_conflict", "pull_request_id":id,
                    "source_oid":source_oid, "target_oid":target_oid, "paths":paths})
                .to_string();
                if let Some(run) = &run {
                    Self::begin_merge(&mut transaction, &run.id).await?;
                    Self::transition_in(
                        &mut transaction,
                        &run.id,
                        RunState::MergeConflict,
                        &reason,
                    )
                    .await?;
                    // The native editor cannot resolve a three-way merge yet. Don't
                    // leave a dispatched Run in Rework with no runnable attempt.
                    let managed = sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT 1 FROM agent_dispatch WHERE run_id=?)",
                    )
                    .bind(&run.id)
                    .fetch_one(&mut *transaction)
                    .await?;
                    Self::transition_in(
                        &mut transaction,
                        &run.id,
                        if managed {
                            RunState::NeedsHuman
                        } else {
                            RunState::Rework
                        },
                        "resolve conflicts and request a fresh review",
                    )
                    .await?;
                }
                sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
                    .bind(reason)
                    .execute(&mut *transaction)
                    .await?;
                transaction.commit().await?;
                return Err(StoreError::MergeConflict(paths));
            }
            result => result?,
        };
        if tree.is_some_and(|tested| tested != prepared.tree_oid) {
            return Err(StoreError::Conflict);
        }
        if prepared.method != jewel_core::MergeMethod::Merge && (auto || run.is_some() || session.is_none()
            || sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM agent_dispatch WHERE pr_id=?1)
                OR EXISTS(SELECT 1 FROM pull_requests WHERE id=?1 AND source_branch GLOB 'agent/*')")
                .bind(id).fetch_one(&mut *transaction).await?) {
            return Err(StoreError::Forbidden);
        }
        let attempt = uuid::Uuid::now_v7().to_string();
        sqlx::query("INSERT INTO merge_intents(attempt,pr_id,repository_id,target_branch,run_id,run_version,actor,source_oid,target_oid,tree_oid,merge_oid,approvals,job_id,edit_revision,method,team_policy_revision)
            SELECT ?,p.id,p.repository_id,p.target_branch,?,?,?,?,?,?,?,?,(SELECT job_id FROM merge_candidates WHERE pr_id=p.id),p.edit_revision,?,
                (SELECT revision FROM path_policies WHERE repository_id=p.repository_id)
            FROM pull_requests p WHERE p.id=?")
            .bind(&attempt).bind(run.as_ref().map(|r| &r.id)).bind(run.as_ref().map(|r| r.state_version)).bind(audit_actor())
            .bind(source_oid).bind(target_oid).bind(prepared.tree_oid).bind(prepared.merge_oid)
            .bind(serde_json::json!(approvals).to_string()).bind(prepared.method.as_str()).bind(id).execute(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(attempt)
    }

    pub async fn create_run(&self, id: &str, task_id: &str) -> Result<RunRecord, StoreError> {
        self.create_run_with_tester(id, task_id, None).await
    }

    pub async fn create_run_with_tester(
        &self,
        id: &str,
        task_id: &str,
        tester_harness: Option<&str>,
    ) -> Result<RunRecord, StoreError> {
        self.create_selected_run(
            id,
            task_id,
            None,
            &RunOptions {
                tester_harness: tester_harness.map(str::to_owned),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn create_selected_run(
        &self,
        id: &str,
        task_id: &str,
        session: Option<&str>,
        options: &RunOptions,
    ) -> Result<RunRecord, StoreError> {
        let selected = options.coder_choice.is_some() || options.role_harnesses.is_some();
        let task = self.task(task_id).await?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(session) = session {
            issues::project_writer(&mut transaction, session, &task.repository_id).await?;
            if options.role_harnesses.is_some() || (selected && task.merge_policy == "auto") {
                admin_session(&mut transaction, session).await?;
            }
        } else if selected {
            return Err(StoreError::Forbidden);
        }
        let run = Self::insert_run(&mut transaction, id, &task, options, None).await?;
        if selected && task.merge_policy != "human_required" && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM run_models c JOIN run_models v USING(run_id)
             WHERE c.run_id=? AND c.role='coder' AND v.role='reviewer' AND (? OR c.model_id!=v.model_id))",
        ).bind(id).bind(task.merge_policy != "auto").fetch_one(&mut *transaction).await? {
            return Err(StoreError::InvalidValue("task models".into()));
        }
        transaction.commit().await?;
        Ok(run)
    }

    async fn insert_run(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
        task: &TaskRecord,
        options: &RunOptions,
        preview: Option<&[ModelSelection]>,
    ) -> Result<RunRecord, StoreError> {
        let task_id = &task.id;
        default_branch::available(transaction, &task.repository_id).await?;
        let run = sqlx::query_as(
            "INSERT INTO runs (id, task_id, state) VALUES (?, ?, 'Created') RETURNING *",
        )
        .bind(id)
        .bind(task_id)
        .fetch_one(&mut **transaction)
        .await?;
        sqlx::query("INSERT INTO run_events (run_id, sequence, state, message) VALUES (?, 0, 'Created', 'run created')")
            .bind(id).execute(&mut **transaction).await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(
                serde_json::json!({"event":"run.created", "actor":audit_actor(), "run_id":id,
                "task_id":task_id,"sequence":0})
                .to_string(),
            )
            .execute(&mut **transaction)
            .await?;
        sqlx::query("INSERT INTO run_creators(run_id,user_id) SELECT ?,id FROM users WHERE id=? AND kind='human'")
            .bind(id).bind(audit_actor()).execute(&mut **transaction).await?;
        models::snapshot(
            transaction,
            id,
            &task.repository_id,
            task.mode == "group",
            options,
            preview,
        )
        .await?;
        if task.mode == "group" {
            for role in ["coder", "tester"] {
                sqlx::query(
                    "INSERT INTO run_children (id, run_id, role, state) VALUES (?, ?, ?, ?)",
                )
                .bind(uuid::Uuid::now_v7().to_string())
                .bind(id)
                .bind(role)
                .bind("Created")
                .execute(&mut **transaction)
                .await?;
            }
        }
        Ok(run)
    }

    #[cfg(test)]
    async fn run_children(&self, run_id: &str) -> Result<Vec<RunChildRecord>, StoreError> {
        self.read_children(run_id, None).await
    }

    pub async fn read_children(
        &self,
        run_id: &str,
        session: Option<&str>,
    ) -> Result<Vec<RunChildRecord>, StoreError> {
        let mut tx = self.pool.begin().await?;
        ReplayReader::capture(session)?
            .check_run(&mut tx, run_id)
            .await?;
        Ok(sqlx::query_as(
            "SELECT id, run_id, role, state FROM run_children WHERE run_id = ? ORDER BY role",
        )
        .bind(run_id)
        .fetch_all(&mut *tx)
        .await?)
    }

    #[cfg(test)]
    async fn create_server(
        &self,
        id: &str,
        input: &CreateServerInput<'_>,
    ) -> Result<ServerRecord, StoreError> {
        self.register_server(id, input, None).await
    }

    pub async fn server_key(&self, id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        // Only a live legacy registration may return None. A stale caller must
        // never switch to the environment key after the managed key is erased.
        sqlx::query_scalar(
            "SELECT k.ciphertext FROM servers s LEFT JOIN server_keys k ON k.server_id=s.id
            WHERE s.id=? AND s.status NOT IN ('revoking','revoked')",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::Conflict)
    }

    pub fn validate_server(input: &CreateServerInput<'_>) -> Result<(), StoreError> {
        validate_name(input.name, "server name")?;
        validate_name(input.user, "server user")?;
        if input.host.trim().is_empty()
            || input.port == 0
            || (input.host_key_confirmed && input.host_key_fingerprint.trim().is_empty())
            || !matches!(input.role, "worker" | "deploy" | "trusted")
            || !(1..=1024).contains(&input.capacity)
        {
            return Err(StoreError::InvalidValue("server fields".into()));
        }
        serde_json::from_str::<Vec<String>>(input.labels)
            .map_err(|_| StoreError::InvalidValue("server labels".into()))?;
        Ok(())
    }

    // Check before sending bootstrap credentials and again under the insert lock.
    // The host key also catches aliases, alternate ports and different SSH users.
    #[cfg(test)]
    async fn check_server_isolation(
        &self,
        input: &CreateServerInput<'_>,
    ) -> Result<(), StoreError> {
        Self::check_isolation_in(&mut *self.pool.acquire().await?, input).await
    }

    /// Revalidate the requesting administrator after an external read.
    pub async fn check_admin_session(&self, session: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn check_server_identity(
        &self,
        session: &str,
        name: Option<&str>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        if let Some(name) = name {
            Self::check_server_name_in(&mut tx, name).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    #[cfg(test)]
    async fn check_server_name(&self, name: &str) -> Result<(), StoreError> {
        Self::check_server_name_in(&mut *self.pool.acquire().await?, name).await
    }

    async fn check_server_name_in(
        db: &mut sqlx::SqliteConnection,
        name: &str,
    ) -> Result<(), StoreError> {
        validate_name(name, "server name")?;
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM servers WHERE name=? AND status!='revoked')",
        )
        .bind(name)
        .fetch_one(db)
        .await?
        {
            return Err(StoreError::ServerNameTaken);
        }
        Ok(())
    }

    async fn check_isolation_in(
        db: &mut sqlx::SqliteConnection,
        input: &CreateServerInput<'_>,
    ) -> Result<(), StoreError> {
        Self::check_server_name_in(db, input.name).await?;
        // Offboarding does not erase remote workspaces or change trust domains.
        // Allow a dedicated host to re-enroll only in its original trust domain.
        let conflict: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM servers WHERE (role='trusted' OR ?1='trusted')
            AND NOT (status='revoked' AND role='trusted' AND ?1='trusted')
            AND (rtrim(trim(host),'.')=rtrim(trim(?2),'.') COLLATE NOCASE OR (host_key_fingerprint<>'' AND host_key_fingerprint=?3)))")
            .bind(input.role).bind(input.host).bind(input.host_key_fingerprint).fetch_one(db).await?;
        if conflict {
            return Err(StoreError::InvalidTransition(
                "dedicated_worker_required".into(),
            ));
        }
        Ok(())
    }

    /// Recheck after parsing credentials, after SSH authentication and at commit.
    /// No database lock spans a network operation.
    pub async fn check_enrollment(
        &self,
        session: &str,
        input: &CreateServerInput<'_>,
        saved_key: Option<&str>,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin().await?;
        let actor = Self::enrollment_actor(&mut tx, session, saved_key).await?;
        Self::check_isolation_in(&mut tx, input).await?;
        tx.commit().await?;
        Ok(actor)
    }

    async fn enrollment_actor(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        session: &str,
        saved_key: Option<&str>,
    ) -> Result<String, StoreError> {
        let actor = admin_session(tx, session).await?;
        if let Some(id) = saved_key {
            sqlx::query("SELECT 1 FROM personal_ssh_keys WHERE id=? AND user_id=?")
                .bind(id)
                .bind(&actor)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        }
        Ok(actor)
    }

    pub async fn enroll_server(
        &self,
        session: &str,
        id: &str,
        input: &CreateServerInput<'_>,
        ciphertext: Option<&[u8]>,
        saved_key: Option<&str>,
    ) -> Result<ServerRecord, StoreError> {
        Self::validate_server(input)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = Self::enrollment_actor(&mut tx, session, saved_key).await?;
        Self::insert_server(tx, id, input, ciphertext.map(|key| (key, actor.as_str()))).await
    }

    #[cfg(test)]
    async fn register_server(
        &self,
        id: &str,
        input: &CreateServerInput<'_>,
        key: Option<(&[u8], &str)>,
    ) -> Result<ServerRecord, StoreError> {
        Self::validate_server(input)?;
        let tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::insert_server(tx, id, input, key).await
    }

    async fn insert_server(
        mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
        input: &CreateServerInput<'_>,
        key: Option<(&[u8], &str)>,
    ) -> Result<ServerRecord, StoreError> {
        if input.role == "trusted" {
            if !input.host_key_confirmed || key.is_none_or(|(k, _)| k.is_empty()) {
                return Err(StoreError::InvalidValue("managed SSH key required".into()));
            }
            let actor = schedules::admin(&mut tx).await?;
            if key.is_none_or(|(_, id)| actor != id) {
                return Err(StoreError::Forbidden);
            }
        }
        Self::check_isolation_in(&mut tx, input).await?;
        let status = "pending";
        sqlx::query("INSERT INTO servers (id, name, host, port, user, role, region, status, host_key_confirmed, host_key_fingerprint, labels, capacity) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(id)
            .bind(input.name)
            .bind(input.host)
            .bind(i64::from(input.port))
            .bind(input.user)
            .bind(input.role)
            .bind(input.region)
            .bind(status)
            .bind(i64::from(input.host_key_confirmed))
            .bind(input.host_key_fingerprint)
            .bind(input.labels)
            .bind(input.capacity)
            .execute(&mut *tx)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database) if database.message() == "UNIQUE constraint failed: servers.name" => {
                    StoreError::ServerNameTaken
                }
                sqlx::Error::Database(database) if database.is_unique_violation() => {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        if let Some((ciphertext, actor)) = key {
            sqlx::query("INSERT INTO server_keys(server_id,ciphertext) VALUES(?,?)")
                .bind(id)
                .bind(ciphertext)
                .execute(&mut *tx)
                .await?;
            if input.role == "trusted" {
                sqlx::query(
                    "INSERT INTO trusted_workers(server_id,fingerprint,enrolled_by) VALUES(?,?,?)",
                )
                .bind(id)
                .bind(input.host_key_fingerprint)
                .bind(actor)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
                .bind(serde_json::json!({"event":"server.enrolled","server_id":id,"actor":actor,"role":input.role,"fingerprint":input.host_key_fingerprint}).to_string())
                .execute(&mut *tx).await?;
        }
        let server = sqlx::query_as("SELECT * FROM servers WHERE id=?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(server)
    }

    pub async fn server(&self, id: &str) -> Result<ServerRecord, StoreError> {
        Self::server_in(&mut *self.pool.acquire().await?, id).await
    }

    async fn server_in(
        db: &mut sqlx::SqliteConnection,
        id: &str,
    ) -> Result<ServerRecord, StoreError> {
        sqlx::query_as("SELECT s.*, p.last_probe, p.probed_at FROM servers s LEFT JOIN server_probes p ON p.server_id=s.id WHERE s.id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or(StoreError::NotFound)
    }

    #[cfg(test)]
    async fn servers(&self) -> Result<Vec<ServerRecord>, StoreError> {
        Self::servers_in(&mut *self.pool.acquire().await?).await
    }

    async fn servers_in(db: &mut sqlx::SqliteConnection) -> Result<Vec<ServerRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT s.*, p.last_probe, p.probed_at FROM servers s LEFT JOIN server_probes p ON p.server_id=s.id WHERE s.status!='revoked' ORDER BY s.name")
            .fetch_all(db)
            .await?)
    }

    pub async fn update_server_status(
        &self,
        id: &str,
        status: &str,
    ) -> Result<ServerRecord, StoreError> {
        validate_name(status, "server status")?;
        let result = sqlx::query("UPDATE servers SET status = ?1 WHERE id = ?2 AND status NOT IN ('revoking','revoked') AND ?1 NOT IN ('revoking','revoked')")
            .bind(status)
            .bind(id)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        self.server(id).await
    }

    pub async fn create_model_profile(
        &self,
        id: &str,
        input: &CreateModelProfileInput<'_>,
    ) -> Result<ModelProfileRecord, StoreError> {
        self.register_model_profile(id, input, None).await
    }

    pub async fn register_model_profile(
        &self,
        id: &str,
        input: &CreateModelProfileInput<'_>,
        session: Option<&str>,
    ) -> Result<ModelProfileRecord, StoreError> {
        validate_name(input.name, "model name")?;
        validate_harness_name(input.harness)?;
        models::validate_scope(input.scope)?;
        if input.base_url.trim().is_empty()
            || input.model.trim().is_empty()
            || input.protocol.trim().is_empty()
            || input.scope.trim().is_empty()
            || input.harness.trim().is_empty()
            || input.adaptation_status.trim().is_empty()
            || input.api_key_last4.len() > 4
        {
            return Err(StoreError::InvalidValue("model profile fields".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(session) = session {
            admin_session(&mut tx, session).await?;
        }
        if input.scope.starts_with("repository:") && sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT 1 FROM trashed_repository_paths WHERE ?='repository:'||owner||'/'||name)",
        ).bind(input.scope).fetch_one(&mut *tx).await? {
            return Err(StoreError::NotFound);
        }
        if let Some(user) = input.scope.strip_prefix("personal:") {
            if session.is_none() {
                return Err(StoreError::Forbidden);
            }
            if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM users u JOIN auth_accounts a ON a.user_id=u.id WHERE u.id=? AND u.kind='human')")
                .bind(user).fetch_one(&mut *tx).await? {
                return Err(StoreError::InvalidValue("model user".into()));
            }
        }
        sqlx::query("INSERT INTO model_profiles (id, name, base_url, model, protocol, scope, harness, adaptation_status, api_key_last4, api_key_ciphertext) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(id)
            .bind(input.name)
            .bind(input.base_url)
            .bind(input.model)
            .bind(input.protocol)
            .bind(input.scope)
            .bind(input.harness)
            .bind(input.adaptation_status)
            .bind(input.api_key_last4)
            .bind(input.api_key_ciphertext)
            .execute(&mut *tx)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        if input.protocol == "openai_responses" {
            sqlx::query("INSERT INTO responses_registrations(model_id) VALUES(?)")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(serde_json::json!({"event":"model.created","actor":audit_actor(),"model_id":id,"scope":input.scope}).to_string())
            .execute(&mut *tx).await?;
        tx.commit().await?;
        self.model_profile(id).await
    }

    pub async fn model_profile(&self, id: &str) -> Result<ModelProfileRecord, StoreError> {
        sqlx::query_as("SELECT * FROM model_profile_details WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn model_api_key_ciphertext(&self, id: &str) -> Result<String, StoreError> {
        sqlx::query_scalar("SELECT api_key_ciphertext FROM model_profiles WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn model_profiles(&self) -> Result<Vec<ModelProfileRecord>, StoreError> {
        Ok(
            sqlx::query_as("SELECT * FROM model_profile_details ORDER BY name")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn harness_adaptation_report(
        &self,
        id: &str,
    ) -> Result<HarnessAdaptationReportRecord, StoreError> {
        sqlx::query_as("SELECT id, model_id, selected_harness, status, score, checks, created_at FROM harness_adaptation_reports WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    #[cfg(test)]
    async fn create_deployment(
        &self,
        id: &str,
        input: &CreateDeploymentInput<'_>,
    ) -> Result<DeploymentRecord, StoreError> {
        Self::insert_deployment(&mut *self.pool.acquire().await?, id, input).await
    }

    async fn insert_deployment(
        db: &mut sqlx::SqliteConnection,
        id: &str,
        input: &CreateDeploymentInput<'_>,
    ) -> Result<DeploymentRecord, StoreError> {
        Self::run_in(db, input.run_id).await?;
        if Self::server_in(db, input.server_id).await?.role != "deploy" {
            return Err(StoreError::InvalidValue("deployment target role".into()));
        }
        if input.revision.trim().is_empty()
            || !matches!(input.health, "pending" | "healthy" | "failed")
        {
            return Err(StoreError::InvalidValue("deployment fields".into()));
        }
        let created = sqlx::query("INSERT INTO deployments (id, run_id, server_id, revision, state, health, rollback_revision)
            SELECT ?1, ?2, id, ?4, 'queued', ?5, ?6 FROM servers WHERE id=?3 AND role='deploy' AND status NOT IN ('revoking','revoked')
            AND NOT EXISTS(SELECT 1 FROM switching_runs WHERE id=?2)")
            .bind(id)
            .bind(input.run_id)
            .bind(input.server_id)
            .bind(input.revision)
            .bind(input.health)
            .bind(input.rollback_revision)
            .execute(&mut *db)
            .await?;
        if created.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Self::deployment_in(db, id).await
    }

    pub async fn deployment(&self, id: &str) -> Result<DeploymentRecord, StoreError> {
        Self::deployment_in(&mut *self.pool.acquire().await?, id).await
    }

    async fn deployment_in(
        db: &mut sqlx::SqliteConnection,
        id: &str,
    ) -> Result<DeploymentRecord, StoreError> {
        sqlx::query_as("SELECT id, run_id, server_id, revision, state, health, rollback_revision, created_at, updated_at FROM deployments WHERE id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// A redeploy of the same commit must not consume another retention slot.
    /// Manual deployments count for image history, but only managed releases
    /// can be selected by claim_deployment as the next automatic rollback.
    pub async fn protected_revisions(
        &self,
        server: &str,
        keep: u16,
    ) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar(
            "WITH successes AS (
                SELECT d.rowid AS seq,t.repository_id,d.revision,d.rollback_revision,
                    b.deployment_id IS NOT NULL AS managed
                FROM deployments d JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id
                LEFT JOIN run_releases b ON b.deployment_id=d.id
                WHERE d.server_id=?1 AND d.state='succeeded'
            ), recent AS (
                SELECT revision,row_number() OVER(PARTITION BY repository_id ORDER BY max(seq) DESC) AS pos
                FROM successes GROUP BY repository_id,revision
            ), heads AS (
                SELECT max(seq) AS seq FROM successes GROUP BY repository_id
                UNION SELECT max(seq) FROM successes WHERE managed GROUP BY repository_id
            ), protected AS (
                SELECT revision,rollback_revision FROM successes JOIN heads USING(seq)
                UNION ALL SELECT d.revision,d.rollback_revision FROM deployments d
                WHERE d.server_id=?1 AND (d.state IN ('awaiting_approval','queued','deploying','verifying')
                    OR EXISTS (SELECT 1 FROM proxy_hosts p WHERE p.deployment_id=d.id))
            )
            SELECT revision FROM recent WHERE pos<=?2
            UNION SELECT revision FROM protected
            UNION SELECT rollback_revision FROM protected WHERE rollback_revision IS NOT NULL",
        )
        .bind(server)
        .bind(i64::from(keep.max(2)))
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn deployments(&self) -> Result<Vec<DeploymentRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT id, run_id, server_id, revision, state, health, rollback_revision, created_at, updated_at FROM deployments ORDER BY created_at DESC")
            .fetch_all(&self.pool)
            .await?)
    }

    #[cfg(test)]
    async fn update_deployment_state(
        &self,
        id: &str,
        state: &str,
    ) -> Result<DeploymentRecord, StoreError> {
        Self::set_deployment_state(&mut *self.pool.acquire().await?, id, state).await
    }

    async fn set_deployment_state(
        db: &mut sqlx::SqliteConnection,
        id: &str,
        state: &str,
    ) -> Result<DeploymentRecord, StoreError> {
        if !matches!(
            state,
            "queued" | "deploying" | "verifying" | "succeeded" | "failed" | "rolled_back"
        ) {
            return Err(StoreError::InvalidValue("deployment state".into()));
        }
        let changed = sqlx::query(
            "UPDATE deployments SET state = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?
             AND EXISTS (SELECT 1 FROM servers WHERE id=deployments.server_id AND status NOT IN ('revoking','revoked'))
             AND NOT EXISTS (SELECT 1 FROM switching_runs WHERE id=deployments.run_id)
             AND NOT EXISTS (SELECT 1 FROM run_releases WHERE deployment_id=deployments.id)",
        )
        .bind(state)
        .bind(id)
        .execute(&mut *db)
        .await?;
        if changed.rows_affected() == 0 {
            Self::deployment_in(db, id).await?;
            return Err(StoreError::Conflict);
        }
        Self::deployment_in(db, id).await
    }

    /// Atomically claim a queued deployment.  A target server has one active
    /// deployment at a time; later requests remain observable as queued and
    /// can be retried after the active deployment reaches a terminal state.
    pub async fn claim_deployment(&self, id: &str) -> Result<DeploymentRecord, StoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = Self::deployment_in(&mut transaction, id).await?;
        Self::claim_target(&mut transaction, &current).await?;
        let managed = sqlx::query("UPDATE run_releases SET phase = 'transferring' WHERE deployment_id = ? AND phase = 'queued'")
            .bind(id).execute(&mut *transaction).await?;
        if managed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("UPDATE deployments SET rollback_revision=(SELECT d.revision FROM deployments d JOIN run_releases b ON b.deployment_id=d.id JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id WHERE d.server_id=? AND d.state='succeeded' AND t.repository_id=(SELECT t.repository_id FROM tasks t JOIN runs r ON r.task_id=t.id WHERE r.id=?) ORDER BY d.rowid DESC LIMIT 1) WHERE id=?")
            .bind(&current.server_id).bind(&current.run_id).bind(id).execute(&mut *transaction).await?;
        Self::transition_in(
            &mut transaction,
            &current.run_id,
            jewel_core::RunState::Deploying,
            "SSH transfer: SHA-256 verified chunks",
        )
        .await?;
        let receipt = Self::deployment_in(&mut transaction, id).await?;
        transaction.commit().await?;
        Ok(receipt)
    }

    async fn claim_target(
        db: &mut sqlx::SqliteConnection,
        current: &DeploymentRecord,
    ) -> Result<(), StoreError> {
        let id = &current.id;
        if current.state != "queued" {
            return Err(StoreError::InvalidTransition(
                "only queued deployments can be claimed".into(),
            ));
        }
        let active: Option<String> = sqlx::query_scalar(
            "SELECT id FROM deployments WHERE server_id = ? AND state IN ('deploying', 'verifying') AND id <> ? LIMIT 1",
        )
        .bind(&current.server_id)
        .bind(id)
        .fetch_optional(&mut *db)
        .await?;
        if active.is_some() {
            return Err(StoreError::Conflict);
        }
        sqlx::query(
            "UPDATE deployments SET state = 'deploying', updated_at = CURRENT_TIMESTAMP WHERE id = ? AND state = 'queued'",
        )
        .bind(id)
        .execute(db)
        .await?;
        Ok(())
    }

    pub async fn append_run_event(
        &self,
        id: &str,
        state: &str,
        message: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO run_events (run_id, sequence, state, message) SELECT ?, COALESCE(MAX(sequence), -1) + 1, ?, ? FROM run_events WHERE run_id = ?",
        )
        .bind(id)
        .bind(state)
        .bind(message)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[cfg(test)]
    async fn create_job(
        &self,
        id: &str,
        input: &CreateJobInput<'_>,
    ) -> Result<JobRecord, StoreError> {
        self.create_job_for(id, input, None).await
    }

    #[cfg(test)]
    async fn create_job_for(
        &self,
        id: &str,
        input: &CreateJobInput<'_>,
        delegated_by: Option<&str>,
    ) -> Result<JobRecord, StoreError> {
        self.create_jobs_for(&[(id, input.clone())], delegated_by)
            .await?
            .pop()
            .ok_or(StoreError::Conflict)
    }

    /// Publish the entire dependency graph in one commit. A worker must not
    /// claim an early instance while a later insert can still reject the plan.
    #[cfg(test)]
    async fn create_jobs_for(
        &self,
        jobs: &[(&str, CreateJobInput<'_>)],
        delegated_by: Option<&str>,
    ) -> Result<Vec<JobRecord>, StoreError> {
        self.enqueue_jobs(jobs, delegated_by, None).await
    }

    #[cfg(test)]
    async fn enqueue_jobs(
        &self,
        jobs: &[(&str, CreateJobInput<'_>)],
        delegated_by: Option<&str>,
        source: Option<&CheckSource>,
    ) -> Result<Vec<JobRecord>, StoreError> {
        Self::validate_workflow(jobs, delegated_by)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let created = Self::enqueue_workflow_in(
            &mut tx,
            jobs,
            delegated_by,
            source.map(WorkflowSource::Check),
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(created)
    }

    pub async fn enqueue_workflow(
        &self,
        jobs: &[(&str, CreateJobInput<'_>)],
        delegated_by: Option<&str>,
        source: WorkflowSource<'_>,
    ) -> Result<Vec<JobRecord>, StoreError> {
        Self::validate_workflow(jobs, delegated_by)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        match source {
            WorkflowSource::Direct { session } | WorkflowSource::RequestedCheck { session, .. } => {
                let operator = job_control::Operator::resolve(&mut tx, session).await?;
                if operator.member() != delegated_by {
                    return Err(StoreError::Forbidden);
                }
            }
            // Background discovery has its own durable authorization checked by CheckSource.
            WorkflowSource::Check(check)
                if check.publication.is_none() && check.merge.is_none() =>
            {
                return Err(StoreError::Forbidden);
            }
            _ => (),
        }
        let created =
            Self::enqueue_workflow_in(&mut tx, jobs, delegated_by, Some(source), None).await?;
        if matches!(source, WorkflowSource::Direct { .. }) {
            let first = &jobs[0].1;
            schedules::audit(&mut tx, serde_json::json!({
                "event":"workflow.requested", "trigger":"direct", "actor":audit_actor(),
                "run_id":first.run_id, "trust_level":first.trust_level, "server_id":first.runner_server_id,
                "jobs":created.iter().map(|job| &job.id).collect::<Vec<_>>()
            })).await?;
        }
        tx.commit().await?;
        Ok(created)
    }

    fn validate_workflow(
        jobs: &[(&str, CreateJobInput<'_>)],
        delegated_by: Option<&str>,
    ) -> Result<(), StoreError> {
        let Some((_, first)) = jobs.first() else {
            return Err(StoreError::InvalidValue("empty workflow".into()));
        };
        if jobs.len() > 256
            || !(1..=jewel_core::MAX_WORKFLOW_MINUTES).contains(&first.workflow_timeout_minutes)
            || first.workflow_name.trim().is_empty()
            || !matches!(first.trust_level, "presubmit" | "postsubmit" | "periodic")
        {
            return Err(StoreError::InvalidValue("workflow fields or size".into()));
        }
        if delegated_by.is_some() && first.trust_level != "presubmit" {
            return Err(StoreError::Forbidden);
        }
        for (id, input) in jobs {
            if id.is_empty()
                || input.job_key.trim().is_empty()
                || input.run_id != first.run_id
                || input.workflow_name != first.workflow_name
                || input.runner_server_id != first.runner_server_id
                || input.trust_level != first.trust_level
                || input.workflow_timeout_minutes != first.workflow_timeout_minutes
                || !(1..=jewel_core::MAX_WORKFLOW_MINUTES).contains(&input.timeout_minutes)
                || !(1..=10).contains(&input.max_attempts)
            {
                return Err(StoreError::InvalidValue("job fields".into()));
            }
            serde_json::from_str::<Vec<String>>(input.required_labels)
                .map_err(|_| StoreError::InvalidValue("job labels".into()))?;
            serde_json::from_str::<Vec<String>>(input.needs)
                .map_err(|_| StoreError::InvalidValue("job dependencies".into()))?;
            if input.skipped {
                if input.commands != "[]" || input.step_env != "[]" {
                    return Err(StoreError::InvalidValue(
                        "skipped job cannot contain steps".into(),
                    ));
                }
            } else {
                validate_job_commands(input.commands)?;
            }
            serde_json::from_str::<std::collections::HashMap<String, String>>(input.matrix)
                .map_err(|_| StoreError::InvalidValue("job matrix".into()))?;
            serde_json::from_str::<std::collections::HashMap<String, String>>(input.env)
                .map_err(|_| StoreError::InvalidValue("job environment".into()))?;
            serde_json::from_str::<Vec<std::collections::HashMap<String, String>>>(input.step_env)
                .map_err(|_| StoreError::InvalidValue("job step environment".into()))?;
        }
        Ok(())
    }

    async fn enqueue_workflow_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        jobs: &[(&str, CreateJobInput<'_>)],
        delegated_by: Option<&str>,
        source: Option<WorkflowSource<'_>>,
        run_oid: Option<&str>,
    ) -> Result<Vec<JobRecord>, StoreError> {
        let first = &jobs[0].1;
        if let Some(WorkflowSource::Manual {
            request,
            batch,
            session,
        }) = source
        {
            if let Some(items) = request
                .receipt_in(tx, first.run_id, delegated_by, session)
                .await?
            {
                return Ok(items);
            }
            request.record(tx, first, batch).await?;
        } else if let Some(user) = delegated_by {
            server_access::check_run_server(tx, first.run_id, user, first.runner_server_id, false)
                .await?;
        }
        if let Some(WorkflowSource::Check(check) | WorkflowSource::RequestedCheck { check, .. }) =
            source
        {
            check.validate(tx, first, delegated_by).await?;
        }
        if sqlx::query("SELECT 1 FROM switching_runs WHERE id=?")
            .bind(first.run_id)
            .fetch_optional(&mut **tx)
            .await?
            .is_some()
        {
            return Err(StoreError::Conflict);
        }
        if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM runs WHERE id=?) AND (? IS NULL OR EXISTS(SELECT 1 FROM servers WHERE id=? AND role='worker' AND status NOT IN ('revoking','revoked')))")
            .bind(first.run_id).bind(first.runner_server_id).bind(first.runner_server_id).fetch_one(&mut **tx).await? {
            return Err(StoreError::NotFound);
        }
        let mut created = Vec::with_capacity(jobs.len());
        let graph_id = uuid::Uuid::now_v7().to_string();
        let deadline: i64 = sqlx::query_scalar("SELECT unixepoch()+?")
            .bind(first.workflow_timeout_minutes * 60)
            .fetch_one(&mut **tx)
            .await?;
        for (id, input) in jobs {
            let mut job:JobRecord = sqlx::query_as("INSERT INTO jobs (id, run_id, workflow_name, job_key, needs, matrix, commands, env, step_env, required_labels, trust_level, runner_server_id, max_attempts, auto_assign, delegated_by, state, finished_at, timeout_minutes, workflow_deadline, run_oid, graph_id)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, CASE WHEN ? THEN CURRENT_TIMESTAMP END, ?, ?, ?, ?) ON CONFLICT DO NOTHING RETURNING *")
                .bind(*id).bind(input.run_id).bind(input.workflow_name).bind(input.job_key)
                .bind(input.needs).bind(input.matrix).bind(input.commands).bind(input.env)
                .bind(input.step_env).bind(input.required_labels).bind(input.trust_level)
                .bind(input.runner_server_id).bind(input.max_attempts).bind(input.runner_server_id.is_none())
                .bind(delegated_by).bind(if input.skipped {"skipped"} else {"queued"}).bind(input.skipped)
                .bind(input.timeout_minutes).bind(deadline).bind(run_oid).bind(&graph_id)
                .fetch_optional(&mut **tx).await?.ok_or(StoreError::Conflict)?;
            match source {
                Some(
                    WorkflowSource::Check(check) | WorkflowSource::RequestedCheck { check, .. },
                ) => {
                    check.attach(tx, id, input.job_key).await?;
                    job.merge_oid = check.merge.as_ref().map(|m| m.oid.clone());
                }
                Some(WorkflowSource::Manual { request, batch, .. }) => {
                    sqlx::query("INSERT INTO dispatched_jobs(job_id,batch) VALUES(?,?)")
                        .bind(*id)
                        .bind(batch)
                        .execute(&mut **tx)
                        .await?;
                    job.dispatch_oid = Some(request.revision.clone());
                }
                None | Some(WorkflowSource::Direct { .. }) => (),
            }
            created.push(job);
        }
        Ok(created)
    }

    pub async fn job(&self, id: &str) -> Result<JobRecord, StoreError> {
        sqlx::query_as("SELECT * FROM workflow_job_details WHERE id=?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    #[cfg(test)]
    async fn jobs_for_run(&self, run_id: &str) -> Result<Vec<JobRecord>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT * FROM workflow_job_details WHERE run_id=? ORDER BY created_at,job_key",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?)
    }

    // Filter before LIMIT: an unavailable label or blocked dependency must not stall other jobs.
    pub async fn queued_jobs(&self, limit: i64) -> Result<Vec<JobRecord>, StoreError> {
        let limit = limit.clamp(1, 100);
        if self.max_parallel_per_workflow != 0 {
            // Scan unfinished_job_deadlines once, including running jobs awaiting timeout cleanup.
            // Check capacity before dispatch, rank only eligible jobs, and load payloads last.
            return Ok(sqlx::query_as(
                "WITH unfinished AS MATERIALIZED (
                    SELECT rowid AS seq,id,created_at,state,workflow_deadline,nullif(graph_id,'') AS graph_id
                    FROM jobs WHERE state IN ('queued','running')
                 ), running AS (
                    SELECT graph_id,count(*) AS used FROM unfinished
                    WHERE state='running' AND graph_id IS NOT NULL GROUP BY graph_id
                 ), ranked AS (
                    SELECT u.seq,u.created_at,u.graph_id,?1-coalesce(r.used,0) AS slots,
                        row_number() OVER (PARTITION BY u.graph_id ORDER BY u.created_at,u.seq) AS position
                    FROM unfinished u LEFT JOIN running r ON r.graph_id=u.graph_id
                    CROSS JOIN job_dispatch_v10 d ON d.id=u.id
                    WHERE u.state='queued' AND u.workflow_deadline>unixepoch()
                      AND coalesce(r.used,0)<?1 AND NOT d.blocked AND d.worker IS NOT NULL
                 ), selected AS (
                    SELECT seq,created_at FROM ranked WHERE graph_id IS NULL OR position<=slots
                    ORDER BY created_at,seq LIMIT ?2
                 )
                 SELECT j.* FROM selected s JOIN jobs j ON j.rowid=s.seq ORDER BY s.created_at,s.seq",
            )
            .bind(i64::from(self.max_parallel_per_workflow))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?);
        }
        Ok(sqlx::query_as(
            "SELECT j.* FROM jobs j JOIN job_dispatch_v10 d ON d.id=j.id
             WHERE j.workflow_deadline>unixepoch() AND NOT d.blocked AND d.worker IS NOT NULL ORDER BY j.created_at,j.rowid LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn heartbeat_job(&self, id: &str, attempt: i64) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE jobs SET heartbeat_at = CURRENT_TIMESTAMP WHERE id = ? AND attempts=? AND EXISTS(SELECT 1 FROM active_job_attempts a WHERE a.id=jobs.id)",
        )
        .bind(id)
        .bind(attempt)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    pub async fn job_attempt_active(&self, id: &str, attempt: i64) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM active_job_attempts WHERE id=? AND attempts=?)",
        )
        .bind(id)
        .bind(attempt)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn issue_job_git_token(
        &self,
        job_id: &str,
        attempt: i64,
        ttl_seconds: i64,
    ) -> Result<String, StoreError> {
        if !(1..=3600).contains(&ttl_seconds) {
            return Err(StoreError::InvalidValue("job token lifetime".into()));
        }
        let token = random_token(32);
        let issued = sqlx::query(
            "INSERT INTO job_tokens (token_hash, job_id, expires_at) SELECT ?, id, datetime('now', ?) FROM active_job_attempts WHERE id=? AND attempts=?",
        )
        .bind(hash_token(&token))
        .bind(format!("+{ttl_seconds} seconds"))
        .bind(job_id)
        .bind(attempt)
        .execute(&self.pool)
        .await?;
        if issued.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(token)
    }

    pub async fn revoke_job_git_token(&self, token: &str) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM job_tokens WHERE token_hash=?")
            .bind(hash_token(token))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn job_git_token_allows(
        &self,
        token: &str,
        owner: &str,
        repository: &str,
    ) -> Result<bool, StoreError> {
        if token.is_empty() || owner.is_empty() || repository.is_empty() {
            return Ok(false);
        }
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM job_tokens jt JOIN active_job_attempts j ON j.id = jt.job_id JOIN runs ru ON ru.id = j.run_id JOIN tasks t ON t.id = ru.task_id JOIN active_repositories r ON r.id = t.repository_id WHERE jt.token_hash = ? AND jt.expires_at > CURRENT_TIMESTAMP AND r.owner = ? AND r.name = ?",
        )
        .bind(hash_token(token))
        .bind(owner)
        .bind(repository)
        .fetch_optional(&self.pool)
        .await?;
        Ok(found.is_some())
    }

    pub async fn gateway_token_is_valid(&self, token: &str) -> Result<bool, StoreError> {
        if token.is_empty() {
            return Ok(false);
        }
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM gateway_tokens WHERE token_hash = ? AND expires_at > CURRENT_TIMESTAMP AND revoked = 0",
        )
        .bind(hash_token(token))
        .fetch_optional(&self.pool)
        .await?;
        Ok(found.is_some())
    }

    /// Check both dimensions before reading provider settings. Reservation
    /// repeats authorization under the writer lock on every actual attempt.
    pub async fn gateway_profile(
        &self,
        token: &str,
        run: &str,
        model: &str,
    ) -> Result<ModelProfileRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let scoped = sqlx::query_scalar::<_, bool>(
            "SELECT run_id=? AND model_id=? FROM gateway_tokens
             WHERE token_hash=? AND expires_at>CURRENT_TIMESTAMP AND revoked=0",
        )
        .bind(run)
        .bind(model)
        .bind(hash_token(token))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        if !scoped {
            return Err(StoreError::Forbidden);
        }
        sqlx::query_as("SELECT d.* FROM model_profile_details d JOIN supported_model_profiles_v2 m USING(id) WHERE d.id=?")
            .bind(model)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::Forbidden)
    }

    async fn managed_model(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        model_id: &str,
        session: Option<&str>,
    ) -> Result<ModelProfileRecord, StoreError> {
        use job_control::Operator;
        let operator = Operator::resolve(tx, session).await?;
        if operator.member().is_some() {
            return Err(StoreError::Forbidden);
        }
        let profile: ModelProfileRecord =
            sqlx::query_as("SELECT * FROM model_profile_details WHERE id=?")
                .bind(model_id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        if matches!(operator, Operator::Automation) && profile.scope.starts_with("personal:") {
            return Err(StoreError::Forbidden);
        }
        Ok(profile)
    }

    pub async fn issue_model_token(
        &self,
        session: Option<&str>,
        input: &IssueGatewayTokenInput<'_>,
    ) -> Result<ModelTokenReceipt, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let profile = Self::managed_model(&mut tx, input.model_id, session).await?;
        // Only the worker can use a personal allocation, even for an administrator.
        if profile.scope.starts_with("personal:") {
            return Err(StoreError::Forbidden);
        }
        let token = random_token(32);
        let id = uuid::Uuid::now_v7().to_string();
        let record = Self::insert_gateway_token(&mut tx, &id, &token, input).await?;
        schedules::audit(
            &mut tx,
            serde_json::json!({
                "event":"gateway.token.issued", "actor":audit_actor(), "model_id":record.model_id,
                "run_id":record.run_id, "token_id":id, "expires_at":record.expires_at,
                "input_budget":record.input_budget, "output_budget":record.output_budget,
                "requests_per_minute":record.requests_per_minute, "max_cents":input.max_cents
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(ModelTokenReceipt {
            token,
            token_id: id,
            expires_at: record.expires_at,
            model: profile.model,
        })
    }

    /// Worker credentials use the attempt identity and pinned Run eligibility.
    pub async fn issue_gateway_token(
        &self,
        token_id: &str,
        token: &str,
        input: &IssueGatewayTokenInput<'_>,
    ) -> Result<GatewayTokenRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let issued = Self::insert_gateway_token(&mut tx, token_id, token, input).await?;
        tx.commit().await?;
        Ok(issued)
    }

    async fn insert_gateway_token(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        token_id: &str,
        token: &str,
        input: &IssueGatewayTokenInput<'_>,
    ) -> Result<GatewayTokenRecord, StoreError> {
        Self::run_in(tx, input.run_id).await?;
        if token_id.trim().is_empty()
            || token.is_empty()
            || !(1..=86_400).contains(&input.ttl_seconds)
            || input.input_budget <= 0
            || input.output_budget <= 0
            || !(1..=10_000).contains(&input.requests_per_minute)
        {
            return Err(StoreError::InvalidValue("gateway token limits".into()));
        }
        let issued = sqlx::query_as("INSERT INTO gateway_tokens (id, token_hash, model_id, run_id, expires_at, input_budget, output_budget, requests_per_minute)
            SELECT ?, ?, m.model_id, r.id, datetime('now', ?), ?, ?, ? FROM runs r
            JOIN run_gateway_models_v2 m ON m.run_id=r.id AND m.model_id=?
            WHERE r.id=? AND r.state IN (SELECT name FROM gateway_run_states)
            RETURNING id, model_id, run_id, expires_at, input_budget, output_budget, used_input, used_output, requests_per_minute, request_count, revoked, created_at")
            .bind(token_id)
            .bind(hash_token(token))
            .bind(format!("+{} seconds", input.ttl_seconds))
            .bind(input.input_budget)
            .bind(input.output_budget)
            .bind(input.requests_per_minute)
            .bind(input.model_id)
            .bind(input.run_id)
            .fetch_optional(&mut **tx)
            .await?.ok_or_else(|| StoreError::InvalidTransition(
                "run cannot receive gateway tokens".into(),
            ))?;
        if let Some(cap) = input.max_cents {
            gateway_budget::pin(tx, input.model_id, token_id, cap).await?;
        }
        Ok(issued)
    }

    pub async fn gateway_token(&self, id: &str) -> Result<GatewayTokenRecord, StoreError> {
        sqlx::query_as("SELECT id, model_id, run_id, expires_at, input_budget, output_budget, used_input, used_output, requests_per_minute, request_count, revoked, created_at FROM gateway_tokens WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// Authorize and reserve the serialized provider request before sending it.
    pub async fn reserve_gateway_request(
        &self,
        token: &str,
        run_id: &str,
        model_id: &str,
        input_bytes: i64,
        output_tokens: i64,
    ) -> Result<String, StoreError> {
        if token.is_empty()
            || run_id.is_empty()
            || model_id.is_empty()
            || input_bytes < 0
            || output_tokens < 0
        {
            return Err(StoreError::InvalidValue("gateway authorization".into()));
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current: GatewayTokenRecord = sqlx::query_as("SELECT id, model_id, run_id, expires_at, input_budget, output_budget, used_input, used_output, requests_per_minute, request_count, revoked, created_at FROM gateway_tokens WHERE token_hash = ? AND expires_at > CURRENT_TIMESTAMP AND revoked = 0")
            .bind(hash_token(token))
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(StoreError::NotFound)?;
        if current.run_id != run_id || current.model_id != model_id {
            return Err(StoreError::InvalidValue("gateway token scope".into()));
        }
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM run_gateway_models_v2 m JOIN runs r ON r.id=m.run_id
             WHERE m.run_id=? AND m.model_id=? AND r.state IN (SELECT name FROM gateway_run_states))",
        )
        .bind(run_id)
        .bind(model_id)
        .fetch_one(&mut *transaction)
        .await?
        {
            return Err(StoreError::Forbidden);
        }
        let gateway_budget::Admission {
            input_tokens,
            prices,
        } = gateway_budget::admit(&mut transaction, &current, input_bytes, output_tokens).await?;
        if input_tokens > current.input_budget - current.used_input
            || output_tokens > current.output_budget - current.used_output
        {
            return Err(StoreError::Conflict);
        }
        let requests: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM gateway_usage WHERE token_id = ? AND created_at >= datetime('now', '-60 seconds')")
            .bind(current.id.as_str())
            .fetch_one(&mut *transaction)
            .await?;
        if requests >= current.requests_per_minute {
            return Err(StoreError::Conflict);
        }
        sqlx::query("UPDATE gateway_tokens SET used_input = used_input + ?, used_output = used_output + ?, request_count = request_count + 1 WHERE id = ?")
            .bind(input_tokens)
            .bind(output_tokens)
            .bind(current.id.as_str())
            .execute(&mut *transaction)
            .await?;
        let usage_id = uuid::Uuid::now_v7().to_string();
        sqlx::query("INSERT INTO gateway_usage (id, token_id, run_id, model_id, input_tokens, output_tokens) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(&usage_id)
            .bind(current.id.as_str())
            .bind(run_id)
            .bind(model_id)
            .bind(input_tokens)
            .bind(output_tokens)
            .execute(&mut *transaction)
            .await?;
        if let Some(prices) = prices {
            sqlx::query(
                "INSERT INTO gateway_usage_prices(usage_id,input_cents_per_million,output_cents_per_million)
                 VALUES(?,?,?)",
            )
            .bind(&usage_id)
            .bind(prices.input_cents_per_million)
            .bind(prices.output_cents_per_million)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(usage_id)
    }

    /// Replace a reservation with provider usage. Replaying the same report has zero delta.
    pub async fn settle_gateway_usage(
        &self,
        usage_id: &str,
        input: u32,
        output: u32,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (token, old_input, old_output): (String, i64, i64) = sqlx::query_as(
            "SELECT token_id, input_tokens, output_tokens FROM gateway_usage WHERE id = ?",
        )
        .bind(usage_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        sqlx::query("UPDATE gateway_tokens SET used_input = used_input + ?, used_output = used_output + ? WHERE id = ?")
            .bind(i64::from(input)-old_input).bind(i64::from(output)-old_output).bind(token).execute(&mut *tx).await?;
        sqlx::query("UPDATE gateway_usage SET input_tokens = ?, output_tokens = ? WHERE id = ?")
            .bind(i64::from(input))
            .bind(i64::from(output))
            .bind(usage_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE gateway_usage_prices SET settled=1 WHERE usage_id=?")
            .bind(usage_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn revoke_model_token(
        &self,
        session: Option<&str>,
        model_id: &str,
        id: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::managed_model(&mut tx, model_id, session).await?;
        if let Some(run) = Self::revoke_token_in(&mut tx, model_id, id).await? {
            schedules::audit(
                &mut tx,
                serde_json::json!({
                    "event":"gateway.token.revoked", "actor":audit_actor(), "model_id":model_id,
                    "run_id":run, "token_id":id
                }),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn revoke_token_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        model_id: &str,
        id: &str,
    ) -> Result<Option<String>, StoreError> {
        let (run, revoked): (String, bool) =
            sqlx::query_as("SELECT run_id, revoked FROM gateway_tokens WHERE id=? AND model_id=?")
                .bind(id)
                .bind(model_id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        if revoked {
            return Ok(None);
        }
        sqlx::query("UPDATE gateway_tokens SET revoked=1 WHERE id=? AND model_id=?")
            .bind(id)
            .bind(model_id)
            .execute(&mut **tx)
            .await?;
        Ok(Some(run))
    }

    pub async fn revoke_gateway_token(&self, model_id: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::revoke_token_in(&mut tx, model_id, id).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn model_usage(
        &self,
        model_id: &str,
        session: Option<&str>,
    ) -> Result<ModelUsage, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::managed_model(&mut tx, model_id, session).await?;
        let items = sqlx::query_as("SELECT run_id, model_id, SUM(input_tokens) AS input_tokens, SUM(output_tokens) AS output_tokens, COUNT(*) AS requests FROM gateway_usage WHERE model_id = ? GROUP BY run_id, model_id ORDER BY run_id")
            .bind(model_id).fetch_all(&mut *tx).await?;
        let harness = Self::harness_usage(&mut tx, model_id).await?;
        Ok(ModelUsage { items, harness })
    }

    pub async fn gateway_usage(
        &self,
        run_id: &str,
    ) -> Result<Vec<GatewayUsageSummary>, StoreError> {
        self.run(run_id).await?;
        Ok(sqlx::query_as("SELECT run_id, model_id, SUM(input_tokens) AS input_tokens, SUM(output_tokens) AS output_tokens, COUNT(*) AS requests FROM gateway_usage WHERE run_id = ? GROUP BY run_id, model_id ORDER BY model_id")
            .bind(run_id)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn finish_job_attempt(
        &self,
        id: &str,
        attempt: i64,
        success: bool,
        error: Option<&str>,
    ) -> Result<JobRecord, StoreError> {
        let current = self.job(id).await?;
        if current.state == "cancelled" {
            return Ok(current);
        }
        let state = if success {
            "succeeded"
        } else if current.attempts < current.max_attempts
            && !matches!(error, Some("job timeout" | "workspace limit"))
        {
            "queued"
        } else {
            "failed"
        };
        let result = sqlx::query_as(
            "UPDATE jobs SET state = ?, state_version=state_version+1, error = ?, heartbeat_at = NULL, attempt_deadline=CASE WHEN ? <> 'queued' THEN attempt_deadline END,
                finished_at = CASE WHEN ? IN ('succeeded', 'failed') THEN CURRENT_TIMESTAMP ELSE NULL END
             WHERE id = ? AND attempts=? AND EXISTS(SELECT 1 FROM active_job_attempts a WHERE a.id=jobs.id) RETURNING *",
        )
        .bind(state)
        .bind(error)
        .bind(state)
        .bind(state)
        .bind(id)
        .bind(attempt)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(result) = result {
            return Ok(result);
        }
        // A result can cross the deadline while waiting for the SQLite writer.
        // It must never publish success or implicitly start another attempt.
        self.expire_jobs().await?;
        let current = self.job(id).await?;
        if current.attempts == attempt
            && (current.state == "cancelled"
                || (current.state == "failed"
                    && matches!(
                        current.error.as_deref(),
                        Some("workflow timeout" | "job timeout" | "trusted job interrupted")
                    )))
        {
            return Ok(current);
        }
        Err(StoreError::Conflict)
    }

    /// Expire even unclaimable jobs (no worker or blocked dependencies). A
    /// heartbeat does not extend either budget. Leaving running revokes checkout.
    pub async fn expire_jobs(&self) -> Result<u64, StoreError> {
        let revoked=sqlx::query("UPDATE jobs SET state='cancelled',heartbeat_at=NULL,finished_at=CURRENT_TIMESTAMP,error='workflow grant revoked'
            WHERE state IN ('queued','running') AND EXISTS(SELECT 1 FROM trusted_jobs x WHERE x.job_id=jobs.id)
            AND NOT EXISTS(SELECT 1 FROM live_trusted_jobs l WHERE l.job_id=jobs.id)")
            .execute(&self.pool).await?.rows_affected();
        // A lost capability fences the current attempt, not the grant. A later
        // explicit retry must qualify again and can use a different trusted host.
        let interrupted=sqlx::query("UPDATE jobs SET state='failed',heartbeat_at=NULL,finished_at=CURRENT_TIMESTAMP,error='trusted job interrupted'
            WHERE state='running' AND workflow_deadline>unixepoch() AND attempt_deadline>unixepoch()
            AND EXISTS(SELECT 1 FROM trusted_jobs x WHERE x.job_id=jobs.id)
            AND NOT EXISTS(SELECT 1 FROM trusted_nodes n WHERE n.id=jobs.runner_server_id)")
            .execute(&self.pool).await?.rows_affected();
        Ok(revoked + interrupted + sqlx::query("UPDATE jobs SET state='failed', heartbeat_at=NULL, finished_at=CURRENT_TIMESTAMP,
                error=CASE WHEN workflow_deadline<=unixepoch() THEN 'workflow timeout' ELSE 'job timeout' END
             WHERE state IN ('queued','running') AND (workflow_deadline<=unixepoch() OR (state='running' AND attempt_deadline<=unixepoch()))")
            .execute(&self.pool).await?.rows_affected())
    }

    pub async fn recover_orphaned_jobs(&self, older_than_seconds: i64) -> Result<u64, StoreError> {
        // Before persisted commands and leases, a running row did not prove that
        // any particular attempt was claimed. Never replay such work implicitly.
        let cutoff = format!("-{} seconds", older_than_seconds.max(1));
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let legacy = sqlx::query_as::<_, (String, String, String)>(
            "UPDATE jobs SET state=CASE state WHEN 'queued' THEN 'cancelled' ELSE 'failed' END,
                error=CASE WHEN commands='[]' THEN 'job has no commands' ELSE 'job has no heartbeat' END,
                finished_at=CURRENT_TIMESTAMP, heartbeat_at=NULL
             WHERE (state='queued' AND commands='[]') OR
                (state='running' AND (heartbeat_at IS NULL OR commands='[]')
                 AND coalesce(heartbeat_at,started_at,created_at)<datetime('now',?))
             RETURNING id,state,error",
        ).bind(&cutoff).fetch_all(&mut *tx).await?;
        for (id, state, reason) in &legacy {
            let event = serde_json::json!({"kind":"job.legacy_recovered", "job_id":id, "state":state, "reason":reason});
            sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
                .bind(event.to_string())
                .execute(&mut *tx)
                .await?;
        }
        let result = sqlx::query(
            "UPDATE jobs SET state = CASE WHEN attempts < max_attempts THEN 'queued' ELSE 'failed' END,
                attempt_deadline=CASE WHEN attempts >= max_attempts THEN attempt_deadline END, error = 'dispatcher heartbeat expired',
                finished_at = CASE WHEN attempts >= max_attempts THEN CURRENT_TIMESTAMP ELSE NULL END, heartbeat_at = NULL
             WHERE state = 'running' AND heartbeat_at < datetime('now', ?) AND attempt_deadline>unixepoch() AND workflow_deadline>unixepoch()",
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() + legacy.len() as u64)
    }

    pub async fn append_job_log(
        &self,
        job_id: &str,
        attempt: i64,
        stream: &str,
        content: &str,
    ) -> Result<JobLogRecord, StoreError> {
        if !matches!(stream, "stdout" | "stderr" | "system") || content.len() > 1_048_576 {
            return Err(StoreError::InvalidValue("job log segment".into()));
        }
        let sequence: i64 = sqlx::query_scalar(
            "INSERT INTO job_logs (job_id, sequence, attempt, stream, content)
             SELECT id, (SELECT COALESCE(MAX(sequence), -1) + 1 FROM job_logs WHERE job_id=?1), attempts, ?3, ?4
             FROM active_job_attempts WHERE id=?1 AND attempts=?2 AND attempts>0 RETURNING sequence",
        )
        .bind(job_id)
        .bind(attempt)
        .bind(stream)
        .bind(content)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::Conflict)?;
        self.job_log(job_id, sequence).await
    }

    pub async fn job_log(&self, job_id: &str, sequence: i64) -> Result<JobLogRecord, StoreError> {
        sqlx::query_as(
            "SELECT job_id, sequence, attempt, stream, content, created_at FROM job_logs WHERE job_id=?1 AND sequence=?2
             AND sequence>=coalesce((SELECT purge_before FROM job_log_retention WHERE job_id=?1),0)",
        )
        .bind(job_id)
        .bind(sequence)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    #[cfg(test)]
    async fn job_logs(&self, job_id: &str, after: i64) -> Result<Vec<JobLogRecord>, StoreError> {
        self.job_log_page(job_id, after, -1, &ReplayReader::capture(None)?)
            .await
    }

    pub async fn job_log_page(
        &self,
        job_id: &str,
        after: i64,
        limit: i64,
        reader: &ReplayReader,
    ) -> Result<Vec<JobLogRecord>, StoreError> {
        let mut tx = self.pool.begin().await?;
        reader.check_job(&mut tx, job_id).await?;
        let logs = sqlx::query_as(
            "SELECT job_id, sequence, attempt, stream, content, created_at FROM job_logs WHERE job_id=?1
             AND sequence>max(?2,coalesce((SELECT purge_before-1 FROM job_log_retention WHERE job_id=?1),-1))
             ORDER BY sequence LIMIT ?3",
        )
        .bind(job_id)
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(logs)
    }

    pub async fn artifact(&self, digest: &str) -> Result<ArtifactRecord, StoreError> {
        sqlx::query_as("SELECT digest, size, media_type, retention_until, created_at FROM artifacts WHERE digest = ?")
            .bind(digest.to_ascii_lowercase())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub fn validate_artifact_name(name: &str) -> Result<(), StoreError> {
        if name.trim().is_empty() || name.len() > 255 || name.contains(['/', '\\', '\0']) {
            return Err(StoreError::InvalidValue("artifact name".into()));
        }
        Ok(())
    }

    #[cfg(test)]
    async fn artifacts_for_job(&self, job_id: &str) -> Result<Vec<ArtifactRecord>, StoreError> {
        self.job_artifacts(job_id, &ReplayReader::capture(None)?)
            .await
    }

    pub async fn job_artifacts(
        &self,
        job_id: &str,
        reader: &ReplayReader,
    ) -> Result<Vec<ArtifactRecord>, StoreError> {
        Ok(self.job_artifact_page(job_id, reader).await?.items)
    }

    pub async fn job_artifact_page(
        &self,
        job_id: &str,
        reader: &ReplayReader,
    ) -> Result<JobArtifactPage, StoreError> {
        let mut tx = self.pool.begin().await?;
        let operator = reader.check_job(&mut tx, job_id).await?;
        // Multiple names may refer to the same content. This view exposes only digests.
        let items = sqlx::query_as("SELECT a.digest, a.size, a.media_type, a.retention_until, a.created_at FROM artifacts a JOIN job_artifacts ja ON ja.digest = a.digest WHERE ja.job_id = ? GROUP BY a.digest ORDER BY MIN(ja.created_at), a.digest")
            .bind(job_id)
            .fetch_all(&mut *tx)
            .await?;
        // Graph totals may include jobs the reader cannot see individually.
        let workflow_usage = if matches!(operator, job_control::Operator::Admin) {
            self.workflow_usage(&mut tx, job_id).await?
        } else {
            None
        };
        tx.commit().await?;
        Ok(JobArtifactPage {
            items,
            workflow_usage,
        })
    }

    pub async fn acquire_scheduler_lease(
        &self,
        name: &str,
        holder: &str,
        lease_seconds: i64,
    ) -> Result<bool, StoreError> {
        if name.trim().is_empty()
            || holder.trim().is_empty()
            || lease_seconds <= 0
            || lease_seconds > 86_400
        {
            return Err(StoreError::InvalidValue("scheduler lease".into()));
        }
        sqlx::query(
            "INSERT INTO scheduler_leases (name, holder, expires_at) VALUES (?, ?, datetime('now', ?)) ON CONFLICT(name) DO UPDATE SET holder = excluded.holder, expires_at = excluded.expires_at WHERE scheduler_leases.expires_at <= CURRENT_TIMESTAMP OR scheduler_leases.holder = excluded.holder",
        )
        .bind(name)
        .bind(holder)
        .bind(format!("+{lease_seconds} seconds"))
        .execute(&self.pool)
        .await?;
        let current: Option<String> = sqlx::query_scalar(
            "SELECT holder FROM scheduler_leases WHERE name = ? AND expires_at > CURRENT_TIMESTAMP",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(current.as_deref() == Some(holder))
    }

    pub async fn update_job_state(
        &self,
        id: &str,
        state: &str,
        error: Option<&str>,
    ) -> Result<JobRecord, StoreError> {
        if !matches!(
            state,
            "queued" | "running" | "succeeded" | "failed" | "cancelled"
        ) {
            return Err(StoreError::InvalidValue("job state".into()));
        }
        let current = self.job(id).await?;
        if current.state == "cancelled" && state != "cancelled" {
            return Ok(current);
        }
        if current.state == "queued" && state == "running" {
            return self.claim_job(id).await;
        }
        let allowed = match (current.state.as_str(), state) {
            (from, to) if from == to => true,
            ("queued", "cancelled") => true,
            ("running", "succeeded" | "failed" | "cancelled") => true,
            _ => false,
        };
        if !allowed {
            return Err(StoreError::InvalidTransition(
                "job state change not allowed".into(),
            ));
        }
        if !matches!(current.state.as_str(), "queued" | "running") {
            return Ok(current);
        }
        sqlx::query_as(
            "UPDATE jobs SET state_version=state_version+(state<>?), state = ?, error = ?, heartbeat_at = CASE WHEN ? = 'running' THEN CURRENT_TIMESTAMP END,
                finished_at = CASE WHEN ? IN ('succeeded', 'failed', 'cancelled') THEN CURRENT_TIMESTAMP END
             WHERE id = ? AND state=? AND attempts=? AND workflow_deadline>unixepoch()
                AND (state='queued' OR EXISTS(SELECT 1 FROM active_job_attempts a WHERE a.id=jobs.id)) RETURNING *",
        )
        .bind(state)
        .bind(state)
        .bind(error)
        .bind(state)
        .bind(state)
        .bind(id)
        .bind(&current.state)
        .bind(current.attempts)
        .fetch_optional(&self.pool)
        .await?.ok_or(StoreError::Conflict)
    }

    pub async fn run(&self, id: &str) -> Result<RunRecord, StoreError> {
        Self::run_in(&mut *self.pool.acquire().await?, id).await
    }

    async fn run_in(db: &mut sqlx::SqliteConnection, id: &str) -> Result<RunRecord, StoreError> {
        // Reject non-text states before decoding (including byte-identical
        // BLOBs and invalid UTF-8). Only this field is eligible for isolation.
        let run: RunRecord = sqlx::query_as(
            "SELECT id,task_id,state_version,rework_count,created_at,updated_at,
            CASE WHEN state IN (SELECT name FROM run_state_names) THEN state ELSE '' END AS state
            FROM runs WHERE id=?",
        )
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(StoreError::NotFound)?;
        parse_run_state(&run.state)?;
        Ok(run)
    }

    pub async fn task_for_run(&self, id: &str) -> Result<TaskRecord, StoreError> {
        Self::task_for_run_in(&mut *self.pool.acquire().await?, id).await
    }

    async fn task_for_run_in(
        db: &mut sqlx::SqliteConnection,
        id: &str,
    ) -> Result<TaskRecord, StoreError> {
        sqlx::query_as(
            "SELECT t.id, t.repository_id, r.owner AS repository_owner, r.name AS repository_name, t.title, t.description, t.mode, t.merge_policy, t.max_rework, t.created_at FROM tasks t JOIN repositories r ON r.id = t.repository_id JOIN runs run ON run.task_id = t.id WHERE run.id = ?",
        )
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(StoreError::NotFound)
    }

    #[cfg(test)]
    async fn runs(&self) -> Result<Vec<RunRecord>, StoreError> {
        Ok(self.dashboard(None).await?.runs().await?.items)
    }

    #[cfg(test)]
    async fn run_events(&self, id: &str) -> Result<Vec<RunEventRecord>, StoreError> {
        self.run_event_page(id, -1, -1, &ReplayReader::capture(None)?)
            .await
    }

    pub async fn run_event_page(
        &self,
        id: &str,
        after: i64,
        limit: i64,
        reader: &ReplayReader,
    ) -> Result<Vec<RunEventRecord>, StoreError> {
        let mut tx = self.pool.begin().await?;
        reader.check_run(&mut tx, id).await?;
        let events = sqlx::query_as("SELECT sequence, state, message, created_at FROM run_events WHERE run_id = ? AND sequence > ? ORDER BY sequence LIMIT ?")
            .bind(id).bind(after).bind(limit).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(events)
    }

    #[cfg(test)]
    async fn run_allows_control(&self, run: &RunRecord) -> Result<bool, StoreError> {
        Self::allows_control_in(&mut *self.pool.acquire().await?, run).await
    }

    async fn allows_control_in(
        db: &mut sqlx::SqliteConnection,
        run: &RunRecord,
    ) -> Result<bool, StoreError> {
        if jewel_core::transition(
            parse_run_state(&run.state)?,
            jewel_core::RunState::Cancelled,
        )
        .is_err()
        {
            return Ok(false);
        }
        Ok(sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM run_releases WHERE run_id=?1 AND deployment_id IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM merge_intents WHERE run_id=?1) AND NOT EXISTS(SELECT 1 FROM publication_intents WHERE run_id=?1)
            AND NOT EXISTS(SELECT 1 FROM agent_dispatch WHERE run_id=?1 AND phase='quarantined')")
            .bind(&run.id).fetch_one(db).await?)
    }

    pub async fn run_takeover(
        &self,
        run_id: &str,
    ) -> Result<Option<RunTakeoverRecord>, StoreError> {
        self.run(run_id).await?;
        Self::takeover_in(&mut *self.pool.acquire().await?, run_id).await
    }

    async fn takeover_in(
        db: &mut sqlx::SqliteConnection,
        run_id: &str,
    ) -> Result<Option<RunTakeoverRecord>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT id, run_id, holder, CASE WHEN status='active' AND expires_at<=CURRENT_TIMESTAMP THEN 'expired' ELSE status END status,
             expires_at, acquired_at, returned_at, note, commit_id, diff_summary, workspace_attempt FROM run_takeovers WHERE run_id = ? ORDER BY rowid DESC LIMIT 1",
        )
        .bind(run_id)
        .fetch_optional(db)
        .await?)
    }

    pub async fn takeover_detail(
        &self,
        run: &str,
        session: Option<&str>,
    ) -> Result<(Option<RunTakeoverRecord>, Option<String>), StoreError> {
        let reader = ReplayReader::capture(session)?;
        let mut tx = self.pool.begin().await?;
        reader.check_run(&mut tx, run).await?;
        let lease = Self::takeover_in(&mut tx, run).await?;
        let attempt = match &lease {
            Some(l) if session.is_some() && l.status == "active" => {
                Self::workspace_attempt_in(&mut tx, run, &l.id, reader.actor()).await?
            }
            _ => None,
        };
        tx.commit().await?;
        Ok((lease, attempt))
    }

    // Lease changes on an already paused Run are events, not Paused → Paused
    // transitions. Keep the attempt, pending review and rework counter intact.
    async fn lease_event(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        run: &str,
        message: &serde_json::Value,
        actor: &str,
    ) -> Result<(), StoreError> {
        Self::run_in(tx, run).await?;
        let sequence: i64 = sqlx::query_scalar("INSERT INTO run_events(run_id,sequence,state,message)
            SELECT id,(SELECT coalesce(max(sequence),-1)+1 FROM run_events WHERE run_id=r.id),state,?
            FROM runs r WHERE id=? RETURNING sequence")
            .bind(message.to_string()).bind(run).fetch_one(&mut **tx).await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(
                serde_json::json!({"event":message["kind"],"actor":actor,"run_id":run,
                "takeover_id":message["takeover_id"],"sequence":sequence})
                .to_string(),
            )
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn expire_takeover(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        run: &str,
    ) -> Result<(), StoreError> {
        let expired: Option<(String, String)> = sqlx::query_as(
            "UPDATE run_takeovers SET status='expired'
            WHERE run_id=? AND status='active' AND expires_at<=CURRENT_TIMESTAMP
            AND EXISTS(SELECT 1 FROM runs r WHERE r.id=run_takeovers.run_id
                       AND r.state IN (SELECT name FROM run_state_names)) RETURNING id,holder",
        )
        .bind(run)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((id, holder)) = expired {
            let message =
                serde_json::json!({"kind":"takeover.expired","takeover_id":id,"holder":holder});
            Self::lease_event(tx, run, &message, "system").await?;
        }
        Ok(())
    }

    pub async fn force_release_takeover(
        &self,
        run: &str,
        id: &str,
        reason: &str,
        session: &str,
    ) -> Result<RunTakeoverRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let username = Self::username_in(&mut tx, &actor).await?;
        let reason = reason.trim();
        if reason.is_empty() || reason.len() > 2000 {
            return Err(StoreError::InvalidValue("takeover reason".into()));
        }
        let lease: RunTakeoverRecord = sqlx::query_as(
            "UPDATE run_takeovers SET status='released',returned_at=CURRENT_TIMESTAMP
            WHERE run_id=? AND id=? AND status='active' AND expires_at>CURRENT_TIMESTAMP
            AND EXISTS(SELECT 1 FROM runs WHERE id=run_id AND state='Paused') RETURNING *",
        )
        .bind(run)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        let message = serde_json::json!({"kind":"takeover.released","takeover_id":id,"holder":lease.holder,
            "reason":reason,"by":username});
        Self::lease_event(&mut tx, run, &message, &actor).await?;
        tx.commit().await?;
        Ok(lease)
    }

    async fn username_in(
        db: &mut sqlx::SqliteConnection,
        actor: &str,
    ) -> Result<String, StoreError> {
        sqlx::query_scalar("SELECT username FROM users WHERE id=?")
            .bind(actor)
            .fetch_optional(db)
            .await?
            .ok_or(StoreError::Forbidden)
    }

    async fn takeover_holder(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        run: &str,
        session: &str,
        supplied: Option<&str>,
    ) -> Result<String, StoreError> {
        let reader = ReplayReader::capture(Some(session))?;
        reader.controller(tx, run).await?;
        let holder = Self::username_in(tx, reader.actor()).await?;
        if supplied.is_some_and(|name| name != holder) {
            return Err(StoreError::Forbidden);
        }
        Ok(holder)
    }

    pub async fn request_takeover(
        &self,
        run: &str,
        session: &str,
        supplied: Option<&str>,
        seconds: u64,
        expected: Option<&TakeoverPreview>,
    ) -> Result<RunTakeoverRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let holder = Self::takeover_holder(&mut tx, run, session, supplied).await?;
        Self::acquire_in(
            tx,
            &uuid::Uuid::now_v7().to_string(),
            run,
            &holder,
            seconds,
            expected,
        )
        .await
    }

    #[cfg(test)]
    async fn acquire_run_takeover(
        &self,
        takeover_id: &str,
        run_id: &str,
        holder: &str,
        lease_seconds: u64,
    ) -> Result<RunTakeoverRecord, StoreError> {
        self.acquire_checked_takeover(takeover_id, run_id, holder, lease_seconds, None)
            .await
    }

    #[cfg(test)]
    async fn takeover_preview(&self, run: &str) -> Result<Option<TakeoverPreview>, StoreError> {
        let mut db = self.pool.acquire().await?;
        TakeoverPreview::read(&mut db, run).await
    }

    #[cfg(test)]
    async fn acquire_checked_takeover(
        &self,
        takeover_id: &str,
        run_id: &str,
        holder: &str,
        lease_seconds: u64,
        expected: Option<&TakeoverPreview>,
    ) -> Result<RunTakeoverRecord, StoreError> {
        let tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::acquire_in(tx, takeover_id, run_id, holder, lease_seconds, expected).await
    }

    async fn acquire_in(
        mut transaction: sqlx::Transaction<'_, sqlx::Sqlite>,
        takeover_id: &str,
        run_id: &str,
        holder: &str,
        lease_seconds: u64,
        expected: Option<&TakeoverPreview>,
    ) -> Result<RunTakeoverRecord, StoreError> {
        if holder.trim().is_empty()
            || holder.len() > 200
            || lease_seconds == 0
            || lease_seconds > 86_400
        {
            return Err(StoreError::InvalidValue("takeover lease or holder".into()));
        }
        Self::expire_takeover(&mut transaction, run_id).await?;
        if let Some(expected) = expected {
            expected.verify(&mut transaction, run_id).await?;
        }
        let current = Self::run_in(&mut transaction, run_id).await?;
        if parse_run_state(&current.state)?.is_terminal() {
            return Err(StoreError::InvalidTransition(
                "terminal run cannot be taken over".into(),
            ));
        }
        let active: Option<String> = sqlx::query_scalar(
            "SELECT id FROM run_takeovers WHERE run_id = ? AND status = 'active' AND expires_at > CURRENT_TIMESTAMP LIMIT 1",
        )
        .bind(run_id)
        .fetch_optional(&mut *transaction)
        .await?;
        if active.is_some() || sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM run_releases WHERE run_id=? AND deployment_id IS NOT NULL)")
            .bind(run_id).fetch_one(&mut *transaction).await? {
            return Err(StoreError::Conflict);
        }
        let message = serde_json::json!({"kind":"takeover.acquired","holder":holder,"takeover_id":takeover_id});
        // Only a checked takeover of the running attempt can inherit a checkout.
        // Reacquiring an already paused Run must never adopt a draining worker.
        let attempt = expected.and_then(|p| p.attempt.as_deref());
        if current.state == "Paused" {
            Self::lease_event(&mut transaction, run_id, &message, &audit_actor()).await?;
        } else {
            Self::transition_in(
                &mut transaction,
                run_id,
                jewel_core::RunState::Paused,
                &message.to_string(),
            )
            .await?;
        }
        let lease = sqlx::query_as("INSERT INTO run_takeovers (id, run_id, holder, actor, expires_at) VALUES (?, ?, ?, ?, datetime('now', '+' || ? || ' seconds')) RETURNING *")
            .bind(takeover_id)
            .bind(run_id)
            .bind(holder)
            .bind(audit_actor())
            .bind(i64::try_from(lease_seconds).map_err(|_| StoreError::InvalidValue("takeover lease".into()))?)
            .fetch_one(&mut *transaction)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") => StoreError::Conflict,
                other => StoreError::Database(other),
            })?;
        if let Some(attempt) = attempt {
            Self::bind_workspace(&mut transaction, takeover_id, attempt).await?;
        }
        transaction.commit().await?;
        Ok(lease)
    }

    pub async fn request_return(
        &self,
        run: &str,
        session: &str,
        request: &TakeoverReturn,
    ) -> Result<RunTakeoverRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let holder =
            Self::takeover_holder(&mut tx, run, session, request.holder.as_deref()).await?;
        if let Some(expected) = &request.expected {
            expected.verify(&mut tx, run).await?;
        }
        let receipt = Self::return_in(
            &mut tx,
            run,
            &request.takeover_id,
            &holder,
            &request.note,
            request.commit_id.as_deref(),
            &request.diff_summary,
        )
        .await?;
        tx.commit().await?;
        Ok(receipt)
    }

    #[cfg(test)]
    async fn return_run_takeover(
        &self,
        run_id: &str,
        takeover_id: &str,
        holder: &str,
        note: &str,
        commit_id: Option<&str>,
        diff_summary: &str,
    ) -> Result<RunTakeoverRecord, StoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let takeover = Self::return_in(
            &mut transaction,
            run_id,
            takeover_id,
            holder,
            note,
            commit_id,
            diff_summary,
        )
        .await?;
        transaction.commit().await?;
        Ok(takeover)
    }

    async fn return_in(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        run_id: &str,
        takeover_id: &str,
        holder: &str,
        note: &str,
        commit_id: Option<&str>,
        diff_summary: &str,
    ) -> Result<RunTakeoverRecord, StoreError> {
        if holder.trim().is_empty() || note.len() > 20_000 || diff_summary.len() > 20_000 {
            return Err(StoreError::InvalidValue("takeover return fields".into()));
        }
        let takeover: RunTakeoverRecord = sqlx::query_as("UPDATE run_takeovers SET status = 'returned', returned_at = CURRENT_TIMESTAMP, note = ?, commit_id = ?, diff_summary = ?
            WHERE id=? AND run_id=? AND holder=? AND actor=? AND status='active' AND expires_at>CURRENT_TIMESTAMP
            AND EXISTS(SELECT 1 FROM runs WHERE id=run_id AND state='Paused') RETURNING *")
            .bind(note)
            .bind(commit_id)
            .bind(diff_summary)
            .bind(takeover_id).bind(run_id).bind(holder).bind(audit_actor())
            .fetch_optional(&mut **transaction).await?.ok_or(StoreError::Conflict)?;
        let message=serde_json::json!({"kind":"takeover.returned","holder":holder,"takeover_id":takeover.id}).to_string();
        if !Self::resume_agent(transaction, run_id, &message, true).await? {
            Self::transition_in(transaction, run_id, jewel_core::RunState::Working, &message)
                .await?;
        }
        Ok(takeover)
    }

    #[cfg(test)]
    async fn transition_run(
        &self,
        id: &str,
        next: jewel_core::RunState,
        message: &str,
    ) -> Result<RunRecord, StoreError> {
        self.request_transition(id, next, message, None, None).await
    }

    async fn apply_transition(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
        next: jewel_core::RunState,
        message: &str,
    ) -> Result<RunRecord, StoreError> {
        if next == jewel_core::RunState::Queued
            && Self::resume_agent(transaction, id, message, false).await?
        {
            return Self::run_in(transaction, id).await;
        }
        if !matches!(
            next,
            jewel_core::RunState::Paused
                | jewel_core::RunState::Cancelled
                | jewel_core::RunState::NeedsHuman
        ) && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM agent_dispatch WHERE run_id=?)",
        )
        .bind(id)
        .fetch_one(&mut **transaction)
        .await?
        {
            return Err(StoreError::Conflict);
        }
        if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM run_releases WHERE run_id = ? AND (deployment_id IS NOT NULL OR ?))")
            .bind(id).bind(matches!(next, jewel_core::RunState::Approved | jewel_core::RunState::Merging | jewel_core::RunState::Merged))
            .fetch_one(&mut **transaction).await? {
            return Err(StoreError::InvalidTransition("managed release requires PR merge and node verification".into()));
        }
        Self::transition_in(transaction, id, next, message).await?;
        Self::run_in(transaction, id).await
    }

    async fn transition_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
        next: jewel_core::RunState,
        message: &str,
    ) -> Result<(), StoreError> {
        if Self::merge_pending(tx, id).await?
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM publication_intents WHERE run_id=?1)
                 OR EXISTS(SELECT 1 FROM agent_dispatch WHERE run_id=?1 AND phase='quarantined'
                           AND (worker IS NOT NULL OR NOT ?2))",
            )
            .bind(id)
            .bind(next == jewel_core::RunState::NeedsHuman)
            .fetch_one(&mut **tx)
            .await?
        {
            return Err(StoreError::Conflict);
        }
        Self::expire_takeover(tx, id).await?;
        let transaction = &mut **tx;
        let current = Self::run_in(transaction, id).await?;
        let takeover_active: Option<String> = sqlx::query_scalar(
            "SELECT id FROM run_takeovers WHERE run_id = ? AND status = 'active' AND expires_at > CURRENT_TIMESTAMP LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?;
        if takeover_active.is_some() {
            return Err(StoreError::Conflict);
        }
        let current_state = parse_run_state(&current.state)?;
        jewel_core::transition(current_state, next)
            .map_err(|error| StoreError::InvalidTransition(error.to_string()))?;
        let exhausted = next == jewel_core::RunState::Rework
            && current.rework_count
                >= sqlx::query_scalar::<_, i64>("SELECT max_rework FROM tasks WHERE id=?")
                    .bind(&current.task_id)
                    .fetch_one(&mut *transaction)
                    .await?;
        let next = if exhausted {
            jewel_core::transition(current_state, jewel_core::RunState::NeedsHuman)
                .map_err(|error| StoreError::InvalidTransition(error.to_string()))?
        } else {
            next
        };
        let message = if exhausted {
            serde_json::json!({"kind":"rework_limit_exceeded", "reason":message}).to_string()
        } else if message.trim().is_empty() {
            serde_json::json!({"kind":"ui.transition", "state":next}).to_string()
        } else {
            message.to_owned()
        };
        let state = next.as_str();
        let sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence), -1) + 1 FROM run_events WHERE run_id = ?",
        )
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        sqlx::query("UPDATE runs SET state = ?, rework_count = rework_count + CASE WHEN ? = 'Rework' THEN 1 ELSE 0 END, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
            .bind(state)
            .bind(state)
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        // A paused review has released its attempt but still owns the pending slot.
        if current_state == jewel_core::RunState::Paused
            && matches!(
                next,
                jewel_core::RunState::Cancelled | jewel_core::RunState::NeedsHuman
            )
        {
            sqlx::query(
                "UPDATE agent_reviews SET phase='obsolete' WHERE run_id=? AND phase='pending'",
            )
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query(
            "INSERT INTO run_events (run_id, sequence, state, message) VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(sequence)
        .bind(state)
        .bind(message)
        .execute(&mut *transaction)
        .await?;
        // Keep the reason once, in the event identified by (run_id, sequence).
        sqlx::query("INSERT INTO audit_log (event) VALUES (?)")
            .bind(serde_json::json!({"event":"run.transition", "actor":audit_actor(), "run_id":id, "sequence":sequence, "from":current.state, "to":state}).to_string())
            .execute(&mut *transaction).await?;
        if matches!(
            state,
            "Queued" | "Planning" | "Working" | "Rework" | "Paused" | "NeedsHuman" | "Cancelled"
        ) {
            let child_state = match state {
                "Working" => "Planning",
                other => other,
            };
            sqlx::query("UPDATE run_children SET state = ?,role=CASE role WHEN 'planner' THEN 'tester' ELSE role END WHERE run_id = ? AND (state!='Succeeded' OR ? IN ('Rework','Planning'))")
                .bind(child_state)
                .bind(id)
                .bind(child_state)
                .execute(&mut *transaction)
                .await?;
        }
        Ok(())
    }
}

fn parse_run_state(value: &str) -> Result<jewel_core::RunState, StoreError> {
    jewel_core::RunState::from_name(value).ok_or(StoreError::CorruptRunState)
}

#[cfg(test)]
fn empty_paths() -> MergePaths {
    MergePaths {
        paths: vec![],
        target_rules: String::new(),
        merged_rules: String::new(),
    }
}

fn validate_name(value: &str, field: &str) -> Result<(), StoreError> {
    if value.is_empty()
        || value.len() > 100
        || value == "."
        || value == ".."
        || value.chars().any(|character| {
            !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
        })
    {
        return Err(StoreError::InvalidValue(field.into()));
    }
    Ok(())
}

fn hash_password(password: &str) -> Result<String, StoreError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|_| StoreError::InvalidValue("password hash failed".into()))
}

fn verify_password(password_hash: &str, password: &str) -> Result<(), StoreError> {
    let parsed = PasswordHash::new(password_hash)
        .map_err(|_| StoreError::InvalidValue("invalid credentials".into()))?;
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .map_err(|_| StoreError::InvalidValue("invalid credentials".into()))
}

// Check within the same write transaction, including the first registry save
// on an older volume where only another subsystem can attest to the key.
async fn check_volume_key(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    key: &MasterKey,
) -> Result<(), StoreError> {
    if Store::volume_key_samples(tx, key).await?.is_some() {
        Ok(())
    } else {
        Err(StoreError::InvalidMasterKey)
    }
}

async fn admin_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    session: &str,
) -> Result<String, StoreError> {
    human_session(tx, session, true).await
}

async fn human_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    session: &str,
    require_admin: bool,
) -> Result<String, StoreError> {
    let actor = audit_actor();
    if !session_admin(tx, &actor, &hash_token(session)).await? && require_admin {
        return Err(StoreError::Forbidden);
    }
    Ok(actor)
}

// Invalid sessions never resolve to an ordinary member.
async fn session_admin(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    actor: &str,
    token_hash: &str,
) -> Result<bool, StoreError> {
    sqlx::query_scalar(
        "SELECT u.is_superadmin FROM auth_sessions s JOIN auth_accounts a USING(user_id)
        JOIN users u ON u.id=s.user_id WHERE s.user_id=? AND s.token_hash=?
        AND s.expires_at>CURRENT_TIMESTAMP AND NOT a.must_change_password
        AND u.kind='human'",
    )
    .bind(actor)
    .bind(token_hash)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::Forbidden)
}

fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    hex::encode(digest)
}

fn random_token(bytes: usize) -> String {
    let mut value = vec![0_u8; bytes];
    rand::fill(&mut value);
    URL_SAFE_NO_PAD.encode(value)
}

fn validate_harness_name(value: &str) -> Result<(), StoreError> {
    if value.is_empty()
        || value.len() > 100
        || value == "."
        || value == ".."
        || value.chars().any(|character| {
            !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '@'))
        })
    {
        return Err(StoreError::InvalidValue("harness".into()));
    }
    Ok(())
}

#[derive(Clone)]
pub struct MasterKey([u8; 32]);
impl MasterKey {
    pub fn from_base64(value: &str) -> Result<Self, StoreError> {
        BASE64
            .decode(value)
            .map_err(|_| StoreError::InvalidMasterKey)?
            .try_into()
            .map(Self)
            .map_err(|_| StoreError::InvalidMasterKey)
    }
    pub fn generate() -> Self {
        Self(rand::random())
    }
    pub fn to_base64(&self) -> String {
        BASE64.encode(self.0)
    }
    pub fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, StoreError> {
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        let nonce: [u8; 24] = rand::random();
        let encrypted = cipher
            .encrypt(
                &XNonce::from(nonce),
                chacha20poly1305::aead::Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| StoreError::Encryption)?;
        Ok([nonce.as_slice(), encrypted.as_slice()].concat())
    }
    pub fn open(&self, ciphertext: &[u8], aad: &[u8]) -> Result<Vec<u8>, StoreError> {
        let (nonce, encrypted) = ciphertext
            .split_first_chunk::<24>()
            .ok_or(StoreError::Encryption)?;
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        cipher
            .decrypt(
                nonce.into(),
                chacha20poly1305::aead::Payload {
                    msg: encrypted,
                    aad,
                },
            )
            .map_err(|_| StoreError::Encryption)
    }
}

fn validate_job_commands(commands: &str) -> Result<(), StoreError> {
    let commands = serde_json::from_str::<Vec<Vec<String>>>(commands)
        .map_err(|_| StoreError::InvalidValue("job commands".into()))?;
    if commands.is_empty()
        || commands
            .iter()
            .any(|argv| argv.first().is_none_or(|program| program.trim().is_empty()))
    {
        return Err(StoreError::InvalidValue("job commands".into()));
    }
    Ok(())
}

// Only for private, disposable test databases after all pools have closed.
// SQLite may leave WAL files after the last close (e.g. read-only snapshots).
#[cfg(test)]
fn remove_fixture_files(path: impl AsRef<Path>) {
    let path = path.as_ref();
    std::fs::remove_file(path).unwrap_or_else(|e| panic!("remove {}: {e}", path.display()));
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let sidecar = Path::new(&name);
        if let Err(e) = std::fs::remove_file(sidecar) {
            if e.kind() != std::io::ErrorKind::NotFound {
                panic!("remove {}: {e}", sidecar.display());
            }
        }
        assert!(!sidecar.try_exists().unwrap(), "{}", sidecar.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Dropping a pool does not wait for the SQLite workers to release their
    // file handles. On Windows an early unlink can silently leave the whole DB.
    async fn remove_fixture(store: Store, path: std::path::PathBuf) {
        store.pool.close().await;
        remove_fixture_files(path);
    }

    #[tokio::test]
    async fn sqlite_is_repeatable() {
        let path = std::env::temp_dir().join(format!("jewel-store-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store.append_audit("test").await.unwrap();
        store.pool.close().await;
        let store = Store::connect(&path).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 1);
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn scheduler_lease_is_exclusive_and_renewable() {
        let path = std::env::temp_dir().join(format!("jewel-lease-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        assert!(store
            .acquire_scheduler_lease("jobs", "holder-a", 30)
            .await
            .unwrap());
        assert!(!store
            .acquire_scheduler_lease("jobs", "holder-b", 30)
            .await
            .unwrap());
        assert!(store
            .acquire_scheduler_lease("jobs", "holder-a", 30)
            .await
            .unwrap());
        sqlx::query(
            "UPDATE scheduler_leases SET expires_at = datetime('now', '-1 second') WHERE name = 'jobs'",
        )
        .execute(store.pool())
        .await
        .unwrap();
        assert!(store
            .acquire_scheduler_lease("jobs", "holder-b", 30)
            .await
            .unwrap());
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn repository_task_run_records_are_replayable() {
        let path = std::env::temp_dir().join(format!("jewel-records-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        let repository = store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        assert_eq!(repository.name, "api");
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "Add health version",
                    description: "Expose a version from healthz",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        assert_eq!(run.state, "Created");
        store
            .transition_run("run-1", jewel_core::RunState::Queued, "queued")
            .await
            .unwrap();
        let events = store.run_events("run-1").await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].state, "Queued");
        assert!(store
            .transition_run("run-1", jewel_core::RunState::Succeeded, "invalid")
            .await
            .is_err());
        let mut writers = tokio::task::JoinSet::new();
        for i in 0..32 {
            let writer = store.clone();
            writers.spawn(async move {
                writer
                    .append_run_event("run-1", "Agent", &format!("event-{i}"))
                    .await
            });
        }
        store
            .transition_run("run-1", jewel_core::RunState::Planning, "planning")
            .await
            .unwrap();
        while let Some(result) = writers.join_next().await {
            result.unwrap().unwrap();
        }
        let replay = store.run_events("run-1").await.unwrap();
        assert_eq!(replay.len(), 35);
        assert!(replay
            .iter()
            .enumerate()
            .all(|(i, event)| event.sequence == i as i64));
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE json_extract(event, '$.run_id') = 'run-1'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(count, 3);
        store
            .transition_run("run-1", jewel_core::RunState::Cancelled, "stop")
            .await
            .unwrap();
        assert!(matches!(
            store
                .transition_run("run-1", jewel_core::RunState::NeedsHuman, "late failure")
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert_eq!(store.run("run-1").await.unwrap().state, "Cancelled");
        assert_eq!(store.run_events("run-1").await.unwrap().len(), 36);
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn run_takeover_pauses_and_returns_with_a_summary() {
        let path = std::env::temp_dir().join(format!("jewel-takeover-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "takeover",
                    description: "human edit",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        let acquired = store
            .acquire_run_takeover("takeover-1", &run.id, "alice", 600)
            .await
            .unwrap();
        assert_eq!(acquired.status, "active");
        assert_eq!(store.run(&run.id).await.unwrap().state, "Paused");
        assert!(matches!(
            store
                .acquire_run_takeover("takeover-2", &run.id, "bob", 600)
                .await,
            Err(StoreError::Conflict)
        ));
        let returned = store
            .return_run_takeover(
                &run.id,
                "takeover-1",
                "alice",
                "reviewed",
                Some("abc123"),
                "README updated",
            )
            .await
            .unwrap();
        assert_eq!(returned.status, "returned");
        assert_eq!(returned.note.as_deref(), Some("reviewed"));
        assert_eq!(returned.commit_id.as_deref(), Some("abc123"));
        assert!(returned.workspace_attempt.is_none());
        assert_eq!(
            store.run_takeover(&run.id).await.unwrap().unwrap(),
            returned
        );
        assert_eq!(store.run(&run.id).await.unwrap().state, "Working");
        let events = store.run_events(&run.id).await.unwrap();
        assert_eq!(events.last().unwrap().state, "Working");
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn request_audits_are_isolated_from_each_other_and_spawned_tasks(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let background = store.clone();
        let (first, second) = tokio::join!(
            with_request_actor("alice".into(), async {
                let scheduler =
                    tokio::spawn(async move { background.create_run("job", "task").await });
                store.create_run("first", "task").await?;
                scheduler.await.unwrap()
            }),
            with_request_actor("bob".into(), store.create_run("second", "task"))
        );
        first?;
        second?;
        let actors:Vec<String> = sqlx::query_scalar("SELECT event->>'$.actor' FROM audit_log WHERE event->>'$.event'='run.created' ORDER BY event->>'$.run_id'")
            .fetch_all(store.pool()).await?;
        assert_eq!(actors, ["alice", "system", "bob"]);
        with_request_actor(
            "alice".into(),
            store.acquire_run_takeover("lease", "first", "same-name", 60),
        )
        .await?;
        assert!(matches!(
            with_request_actor(
                "bob".into(),
                store.return_run_takeover("first", "lease", "same-name", "", None, "")
            )
            .await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.run("first").await?.state, "Paused");
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn corrupt_runs_do_not_starve_expiry_or_reactivate_tokens() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        ready_worker(&store, "worker", 1).await;
        store.create_run("agent", "task").await?;
        store.enqueue_agent("agent", "admin").await?;
        let claim = store.claim_agent().await?.unwrap();
        let input = IssueGatewayTokenInput {
            model_id: "model",
            run_id: "agent",
            ttl_seconds: 600,
            input_budget: 100,
            output_budget: 20,
            requests_per_minute: 5,
            max_cents: None,
        };
        store.issue_gateway_token("old", "old", &input).await?;
        for run in ["broken", "healthy"] {
            store.create_run(run, "task").await?;
            store.acquire_run_takeover(run, run, "alice", 60).await?;
        }
        sqlx::raw_sql(
            "UPDATE run_takeovers SET expires_at=CURRENT_TIMESTAMP;
             UPDATE runs SET state='unknown' WHERE id='agent';
             UPDATE runs SET state=CAST('Paused' AS BLOB) WHERE id='broken';",
        )
        .execute(store.pool())
        .await?;
        assert!(!store.gateway_token_is_valid("old").await?);
        assert!(store.agent_heartbeat(&claim).await.is_err());
        assert!(store.agent_event(&claim, "invalid").await.is_err());
        assert!(matches!(
            store.takeover_preview("agent").await,
            Err(StoreError::CorruptRunState)
        ));
        store.create_run("waiting", "task").await?;
        store.enqueue_agent("waiting", "admin").await?;
        store.recover_agents().await?;
        assert!(store.claim_agent().await?.is_none());
        assert!(matches!(
            store
                .transition_run("agent", jewel_core::RunState::Queued, "")
                .await,
            Err(StoreError::CorruptRunState)
        ));
        sqlx::query("UPDATE agent_dispatch SET expires=CURRENT_TIMESTAMP")
            .execute(store.pool())
            .await?;
        store.recover_agents().await?;
        let waiting = store.claim_agent().await?.unwrap();
        assert_eq!(waiting.run_id, "waiting");
        assert_eq!(waiting.worker, claim.worker);
        let leases = || {
            sqlx::query_as::<_, (String, String)>("SELECT id,status FROM run_takeovers ORDER BY id")
                .fetch_all(store.pool())
        };
        assert_eq!(
            leases().await?,
            [
                ("broken".into(), "active".into()),
                ("healthy".into(), "expired".into())
            ]
        );
        sqlx::raw_sql(
            "UPDATE runs SET state='Working' WHERE id='agent';
             UPDATE runs SET state='Paused' WHERE id='broken';",
        )
        .execute(store.pool())
        .await?;
        assert!(!store.gateway_token_is_valid("old").await?);
        assert!(store.agent_heartbeat(&claim).await.is_err());
        store.recover_agents().await?;
        store.agent_heartbeat(&waiting).await?;
        assert!(leases().await?.iter().all(|(_, state)| state == "expired"));
        assert_eq!(store.run("agent").await?.state, "NeedsHuman");
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn expired_takeovers_are_retired_once_and_cannot_release_a_new_lease(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        store
            .acquire_run_takeover("first", "run", "alice", 60)
            .await?;
        sqlx::query("UPDATE run_takeovers SET expires_at=CURRENT_TIMESTAMP WHERE id='first'")
            .execute(store.pool())
            .await?;
        assert_eq!(store.run_takeover("run").await?.unwrap().status, "expired");
        let (a, b) = tokio::join!(
            store.recover_agents(),
            store.acquire_run_takeover("second", "run", "alice", 60)
        );
        a?;
        assert_eq!(b?.id, "second");
        store.recover_agents().await?;
        assert!(matches!(
            store
                .return_run_takeover("run", "first", "alice", "late", None, "")
                .await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.run_takeover("run").await?.unwrap().status, "active");
        assert_eq!(store.run("run").await?.state, "Paused");
        let events = store.run_events("run").await?;
        let kinds: Vec<_> = events
            .iter()
            .filter_map(|e| serde_json::from_str::<serde_json::Value>(&e.message).ok())
            .filter_map(|e| {
                e["kind"]
                    .as_str()
                    .filter(|s| s.starts_with("takeover."))
                    .map(str::to_owned)
            })
            .collect();
        assert_eq!(
            kinds,
            ["takeover.acquired", "takeover.expired", "takeover.acquired"]
        );
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn review_and_conflict_share_the_run_rework_budget() -> Result<(), StoreError> {
        use jewel_core::RunState::*;
        let path = std::env::temp_dir().join(format!("jewel-rework-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        store
            .create_repository("repo", "acme", "api", "main", "private")
            .await?;
        store
            .create_user(
                "human",
                &CreateUserInput {
                    username: "reviewer",
                    display_name: "Reviewer",
                    kind: "human",
                },
            )
            .await?;
        store
            .create_task(
                "task",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "Edit",
                    description: "",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 1,
                },
            )
            .await?;
        store.create_run("r", "task").await?;
        for state in [Queued, Planning, Working, PrCreated, Reviewing] {
            store.transition_run("r", state, "start").await?;
        }
        store
            .create_pull_request(
                "pr",
                None,
                &CreatePullRequestInput {
                    owner: "acme",
                    repository: "api",
                    title: "Change",
                    body: "",
                    source_branch: "agent/r",
                    target_branch: None,
                },
            )
            .await?;
        let review = CreateReviewInput {
            pull_request_id: "pr",
            reviewer_id: "human",
            decision: "request_changes",
            source_oid: "old",
            target_oid: "base",
            body: "add tests",
        };
        let (a, b) = tokio::join!(
            store.create_review("a", &review),
            store.create_review("b", &review)
        );
        a?;
        b?;
        assert_eq!(store.run("r").await?.state, "Rework");
        assert_eq!(store.run("r").await?.rework_count, 1);
        for state in [Working, PrCreated, Reviewing] {
            store.transition_run("r", state, "retry").await?;
        }
        store
            .create_review(
                "c",
                &CreateReviewInput {
                    decision: "approve",
                    source_oid: "new",
                    ..review
                },
            )
            .await?;
        assert!(matches!(
            store
                .merge_pull_request("pr", "new", "base", || Err(StoreError::MergeConflict(
                    vec!["a.txt".into()]
                )))
                .await,
            Err(StoreError::MergeConflict(_))
        ));
        assert_eq!(store.pull_request("pr").await?.state, "open");
        assert_eq!(store.run("r").await?.state, "NeedsHuman");
        assert_eq!(store.run("r").await?.rework_count, 1);
        let events = store.run_events("r").await?;
        let conflict = &events[events.len() - 2];
        assert_eq!(conflict.state, "MergeConflict");
        assert!(conflict.message.contains("a.txt"));
        assert!(store
            .merge_pull_request("pr", "new", "base", || panic!("must not publish twice"))
            .await
            .is_err());
        assert_eq!(store.run_events("r").await?, events);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn pull_request_merge_requires_an_approval() {
        let path = std::env::temp_dir().join(format!("jewel-pr-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let pull_request = store
            .create_pull_request(
                "pr-1",
                None,
                &CreatePullRequestInput {
                    owner: "acme",
                    repository: "api",
                    title: "Add health version",
                    body: "Expose a version from healthz",
                    source_branch: "feature/health",
                    target_branch: Some("main"),
                },
            )
            .await
            .unwrap();
        for (username, kind) in [
            ("maintainer", "human"),
            ("other", "human"),
            ("bot", "agent"),
        ] {
            store
                .create_user(
                    username,
                    &CreateUserInput {
                        username,
                        display_name: username,
                        kind,
                    },
                )
                .await
                .unwrap();
        }
        let id = &pull_request.id;
        let review = CreateReviewInput {
            pull_request_id: id,
            reviewer_id: "maintainer",
            decision: "approve",
            body: "looks good",
            source_oid: "source",
            target_oid: "target",
        };
        let forbidden = || panic!("must not update Git without approval");
        assert!(matches!(
            store
                .merge_pull_request(id, "source", "target", forbidden)
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert!(store
            .create_review(
                "bot-review",
                &CreateReviewInput {
                    reviewer_id: "bot",
                    ..review
                }
            )
            .await
            .is_err());
        store.create_review("review-1", &review).await.unwrap();
        for (source, target) in [("new", "target"), ("source", "new")] {
            assert!(store
                .merge_pull_request(id, source, target, forbidden)
                .await
                .is_err());
        }
        store
            .create_review(
                "review-2",
                &CreateReviewInput {
                    decision: "request_changes",
                    ..review
                },
            )
            .await
            .unwrap();
        store
            .create_review(
                "review-3",
                &CreateReviewInput {
                    reviewer_id: "other",
                    ..review
                },
            )
            .await
            .unwrap();
        assert!(store
            .merge_pull_request(id, "source", "target", forbidden)
            .await
            .is_err());
        store.create_review("review-4", &review).await.unwrap();
        assert!(store
            .merge_pull_request(id, "source", "target", || Err(StoreError::Conflict))
            .await
            .is_err());
        assert_eq!(store.pull_request(id).await.unwrap().state, "open");
        assert!(store.merged_revisions(id).await.unwrap().is_none());
        let merged = store
            .merge_pull_request(id, "source", "target", || Ok("merged-oid".into()))
            .await
            .unwrap();
        assert_eq!(merged.state, "merged");
        assert!(store
            .merge_pull_request(id, "source", "target", forbidden)
            .await
            .is_err());
        assert_eq!(store.reviews(id).await.unwrap().len(), 4);
        let revisions = Some((
            "source".into(),
            "target".into(),
            "merged-oid".into(),
            "merge".into(),
        ));
        assert_eq!(store.merged_revisions(id).await.unwrap(), revisions);
        // Upgrade an existing four-column history and an in-flight reservation
        // made by the previous binary. Neither may acquire a linear method.
        sqlx::raw_sql("ALTER TABLE merge_revisions DROP COLUMN method;
            ALTER TABLE merge_intents DROP COLUMN method;
            INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch)
                SELECT 'legacy-pending',repository_id,'Pending','','next','main' FROM merge_revisions
                JOIN pull_requests ON id=pr_id;
            INSERT INTO merge_intents(attempt,pr_id,repository_id,target_branch,actor,source_oid,target_oid,tree_oid,merge_oid,approvals)
                SELECT 'legacy',id,repository_id,target_branch,'owner','s','t','tree','merged','[]'
                FROM pull_requests WHERE id='legacy-pending';")
            .execute(store.pool()).await.unwrap();
        store.pool().close().await;
        let store = Store::connect(&path).await.unwrap();
        assert_eq!(store.merged_revisions(id).await.unwrap(), revisions);
        assert!(!store
            .resolve_merge("legacy", true, |intent| {
                assert_eq!(intent.method, jewel_core::MergeMethod::Merge);
                Ok(false)
            })
            .await
            .unwrap());
        sqlx::raw_sql(
            "DROP TABLE merge_revisions;
            DROP TRIGGER audit_no_update;
            UPDATE audit_log SET event=json_remove(event,'$.method') WHERE json_valid(event);",
        )
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO audit_log(event) VALUES ('legacy pull_request.merged')")
            .execute(store.pool())
            .await
            .unwrap();
        store.pool().close().await;
        let store = Store::connect(&path).await.unwrap();
        assert_eq!(store.merged_revisions(id).await.unwrap(), revisions);
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn issues_are_persisted_and_scoped_to_repository() {
        let path = std::env::temp_dir().join(format!("jewel-issues-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let session = issue_owner(&store).await;
        let issue = with_request_actor(
            "owner".into(),
            store.create_issue(
                "issue-1",
                &CreateIssueInput {
                    owner: "acme",
                    repository: "api",
                    title: "Handle empty payload",
                    body: "Add a regression test.",
                    session: &session,
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(issue.state, "open");
        assert_eq!(issue.repository_name, "api");
        assert_eq!(
            store.issue("issue-1").await.unwrap().title,
            "Handle empty payload"
        );
        assert_eq!(
            store
                .issues_for_repository("acme", "api")
                .await
                .unwrap()
                .len(),
            1
        );
        remove_fixture(store, path).await;
    }

    async fn issue_owner(store: &Store) -> String {
        sqlx::raw_sql("INSERT INTO users(id,username,display_name) VALUES('owner','acme','Alice');
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('owner','fixture',0);")
            .execute(&store.pool).await.unwrap();
        store
            .issue_password_session("owner", "fixture")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn admin_reports_require_the_original_live_human_session() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        sqlx::raw_sql("UPDATE users SET is_superadmin=1 WHERE id='owner';
            INSERT INTO users(id,username,display_name,is_superadmin) VALUES('other','other','Other',1);")
            .execute(store.pool()).await?;
        store
            .append_audit(r#"{"event":"test.admin","actor":"owner"}"#)
            .await?;
        let audit = || {
            store.search_audit(
                &session,
                AuditSearch {
                    q: None,
                    before: None,
                },
            )
        };
        assert!(!with_request_actor("owner".into(), audit())
            .await?
            .items
            .is_empty());
        with_request_actor("owner".into(), store.check_admin_session(&session)).await?;
        for (actor, change) in [
            ("other", "SELECT 1"),
            ("owner", "UPDATE users SET is_superadmin=0 WHERE id='owner'"),
            ("owner", "UPDATE users SET is_superadmin=1,kind='agent' WHERE id='owner'"),
            ("owner", "UPDATE users SET kind='human' WHERE id='owner'; UPDATE auth_accounts SET must_change_password=1 WHERE user_id='owner'"),
            ("owner", "UPDATE auth_accounts SET must_change_password=0 WHERE user_id='owner'; DELETE FROM auth_sessions WHERE user_id='owner'"),
        ] {
            sqlx::raw_sql(change).execute(store.pool()).await?;
            assert!(matches!(with_request_actor(actor.into(), audit()).await, Err(StoreError::Forbidden)));
            assert!(matches!(with_request_actor(actor.into(), store.check_admin_session(&session)).await, Err(StoreError::Forbidden)));
            assert!(matches!(with_request_actor(actor.into(), store.admin_usage(&session)).await, Err(StoreError::Forbidden)));
            assert!(matches!(with_request_actor(actor.into(), store.model_usage("model", Some(&session))).await, Err(StoreError::Forbidden)));
            assert!(matches!(with_request_actor(actor.into(), store.submit_audit(Some(&session), serde_json::Value::Null)).await, Err(StoreError::Forbidden)));
            assert!(matches!(with_request_actor(actor.into(), store.gateway_budget(&session,"model")).await, Err(StoreError::Forbidden)));
            assert!(matches!(with_request_actor(actor.into(), store.admit_model_probe(&session,"model")).await, Err(StoreError::Forbidden)));
            let change = GatewayBudgetChange {expected_revision: "0".into(),enabled:false,rates:None};
            assert!(matches!(with_request_actor(actor.into(), store.set_gateway_budget(&session,"model",change)).await, Err(StoreError::Forbidden)));
        }
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn issue_upgrade_links_and_receipts_require_a_live_session() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        // Restore the previous schema with an existing issue, then run the actual upgrade.
        sqlx::raw_sql("DROP TRIGGER issue_legacy_revision; DROP VIEW issue_details; DROP TABLE issue_links;
            ALTER TABLE issues DROP COLUMN edit_revision;
            INSERT INTO issues(id,repository_id,title,body,author) VALUES('old','repo','Before','Context','acme');")
            .execute(&store.pool).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let old = store.issue("old").await?;
        assert_eq!(
            (old.edit_revision, old.task_ids.len(), old.comment_count),
            (0, 0, 0)
        );
        sqlx::query("UPDATE issues SET title='Legacy write' WHERE id='old'")
            .execute(&store.pool)
            .await?;
        let link = |expected_revision, linked| IssueLink {
            expected_revision,
            linked,
            target: issues::LinkTarget::Task("task".into()),
        };
        let exercise = async {
            assert!(matches!(
                store
                    .change_issue_link(&session, "old", link(0, true))
                    .await,
                Err(StoreError::Conflict)
            ));
            let (a, b) = tokio::join!(
                store.change_issue_link(&session, "old", link(1, true)),
                store.change_issue_link(&session, "old", link(1, true))
            );
            assert!(matches!(
                (a, b),
                (Ok(_), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(_))
            ));
            assert!(matches!(
                store
                    .change_issue_link(&session, "old", link(2, true))
                    .await,
                Err(StoreError::Conflict)
            ));
            let input = CreateTaskInput {
                owner: "acme",
                repository: "api",
                title: "Explicit task",
                description: "",
                mode: "single",
                merge_policy: "human_required",
                max_rework: 0,
            };
            let preview = TaskPreview {
                role_harnesses: None,
                coder_choice: None,
                repository_id: "repo".into(),
                default_branch: "main".into(),
                models: vec![],
                tester_harness: None,
                issue: Some(IssuePin {
                    id: "old".into(),
                    expected_revision: 2,
                }),
            };
            let key = "1234567890abcdef1234567890abcdef";
            assert!(matches!(
                store.create_task_run(None, key, &input, &preview).await,
                Err(StoreError::Forbidden)
            ));
            let run = store
                .create_task_run(Some(&session), key, &input, &preview)
                .await?;
            assert!(store.issue("old").await?.task_ids.contains(&run.task_id));
            store.revoke_session(&session).await?;
            assert!(matches!(
                store
                    .create_task_run(Some(&session), key, &input, &preview)
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .change_issue_link(&session, "old", link(3, false))
                    .await,
                Err(StoreError::Forbidden)
            ));
            let fresh = store.issue_password_session("owner", "fixture").await?;
            assert_eq!(
                store
                    .create_task_run(Some(&fresh), key, &input, &preview)
                    .await?
                    .id,
                run.id
            );
            sqlx::raw_sql("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<62)
                INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                SELECT 'extra-'||i,'repo','extra','','single','human_required',0 FROM n;
                INSERT INTO issue_links(issue_id,task_id) SELECT 'old',id FROM tasks WHERE id LIKE 'extra-%';")
                .execute(&store.pool).await?;
            let mut next = preview;
            next.issue.as_mut().unwrap().expected_revision = 3;
            assert!(matches!(
                store
                    .create_task_run(
                        Some(&fresh),
                        "0123456789abcdef0123456789abcdef",
                        &input,
                        &next
                    )
                    .await,
                Err(StoreError::Conflict)
            ));
            assert_eq!(store.issue("old").await?.task_ids.len(), 64);
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tasks")
                    .fetch_one(&store.pool)
                    .await?,
                64
            );
            assert_eq!(
                store
                    .change_issue_link(&fresh, "old", link(3, false))
                    .await?
                    .task_ids
                    .len(),
                63
            );
            Ok::<_, StoreError>(())
        };
        with_request_actor("owner".into(), exercise).await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn issues_support_updates_state_and_comments() {
        let path =
            std::env::temp_dir().join(format!("jewel-issue-lifecycle-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let session = issue_owner(&store).await;
        with_request_actor("owner".into(), async {
            let issue = store
                .create_issue(
                    "issue-1",
                    &CreateIssueInput {
                        owner: "acme",
                        repository: "api",
                        title: "Initial title",
                        body: "Initial body",
                        session: &session,
                    },
                )
                .await
                .unwrap();
            let updated = store
                .update_issue(
                    &issue.id,
                    &UpdateIssueInput {
                        session: &session,
                        expected_revision: 0,
                        title: "Updated title",
                        body: "Updated body",
                        state: "closed",
                    },
                )
                .await
                .unwrap();
            assert_eq!(updated.title, "Updated title");
            assert_eq!(updated.state, "closed");
            store
                .create_issue_comment(
                    "comment-1",
                    &CreateIssueCommentInput {
                        issue_id: &issue.id,
                        session: &session,
                        body: "Confirmed fixed.",
                    },
                )
                .await
                .unwrap();
            let comments = store.issue_comments(&issue.id).await.unwrap();
            assert_eq!(comments.len(), 1);
            assert_eq!(comments[0].body, "Confirmed fixed.");
            assert_eq!(comments[0].author, "acme");
            assert_eq!(store.issue(&issue.id).await.unwrap().edit_revision, 1);
            assert!(matches!(
                store
                    .update_issue(
                        &issue.id,
                        &UpdateIssueInput {
                            session: &session,
                            expected_revision: 1,
                            title: "Updated title",
                            body: "Updated body",
                            state: "invalid",
                        },
                    )
                    .await,
                Err(StoreError::InvalidValue(_))
            ));
        })
        .await;
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn group_runs_create_children_and_deployments_are_persisted() {
        let path = std::env::temp_dir().join(format!("jewel-group-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "group task",
                    description: "split work",
                    mode: "group",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        assert_eq!(store.run_children(&run.id).await.unwrap().len(), 2);
        let server = store
            .create_server(
                "server-1",
                &CreateServerInput {
                    name: "deploy-b",
                    host: "127.0.0.1",
                    port: 22,
                    user: "jewel",
                    role: "deploy",
                    region: "test",
                    host_key_confirmed: true,
                    host_key_fingerprint: "SHA256:test",
                    labels: "[\"linux\"]",
                    capacity: 1,
                },
            )
            .await
            .unwrap();
        let deployment = store
            .create_deployment(
                "deployment-1",
                &CreateDeploymentInput {
                    run_id: &run.id,
                    server_id: &server.id,
                    revision: "abc123",
                    health: "failed",
                    rollback_revision: Some("old123"),
                },
            )
            .await
            .unwrap();
        assert_eq!(deployment.state, "queued");
        assert_eq!(
            store
                .update_deployment_state(&deployment.id, "rolled_back")
                .await
                .unwrap()
                .state,
            "rolled_back"
        );
        remove_fixture(store, path).await;
    }

    async fn unprobed_worker(store: &Store, name: &str, capacity: i64) {
        store
            .create_server(
                name,
                &CreateServerInput {
                    name,
                    host: "localhost",
                    port: 22,
                    user: "jewel",
                    role: "worker",
                    region: "test",
                    host_key_confirmed: true,
                    host_key_fingerprint: "SHA256:test",
                    labels: r#"["linux"]"#,
                    capacity,
                },
            )
            .await
            .unwrap();
        store.update_server_status(name, "ready").await.unwrap();
    }

    async fn isolated_worker(store: &Store, name: &str) {
        let node = serde_json::json!({"job_sandbox": 1, "job_deadline": 1, "agent_sandbox": 1});
        store
            .record_server_probe(
                &store.server(name).await.unwrap(),
                None,
                Ok((&node, &serde_json::Value::Null)),
            )
            .await
            .unwrap();
    }

    async fn ready_worker(store: &Store, name: &str, capacity: i64) {
        unprobed_worker(store, name, capacity).await;
        isolated_worker(store, name).await;
    }

    #[tokio::test]
    async fn server_edit_rechecks_manager_and_counts_running_jobs_with_agents(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        ready_worker(&store, "worker", 2).await;
        let grant = "INSERT INTO server_grants VALUES('worker','owner',1,0,0,0)";
        sqlx::query(grant).execute(store.pool()).await?;
        let settings = |capacity| ServerSettings {
            name: "worker".into(),
            region: "test".into(),
            labels: vec!["linux".into()],
            capacity,
        };
        let shrink = || {
            with_request_actor(
                "owner".into(),
                store.edit_server(
                    &session,
                    "worker",
                    ServerSettingsChange {
                        expected: settings(2),
                        settings: settings(1),
                    },
                ),
            )
        };
        // Management is still visible to the request while the revoking writer
        // holds the lock. It must be rechecked after acquiring the write slot.
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM server_grants WHERE server_id='worker'")
            .execute(&mut *tx)
            .await?;
        assert!(store.server_grant("worker", "owner").await?.manage);
        {
            let pending = shrink();
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
        }
        sqlx::query(grant).execute(store.pool()).await?;
        store
            .set_repository_models("acme", "api", "model", None, "owner")
            .await?;
        store.create_run("run", "task").await?;
        store.enqueue_agent("run", "owner").await?;
        assert_eq!(store.claim_agent().await?.unwrap().worker, "worker");
        store
            .create_job(
                "test",
                &CreateJobInput {
                    skipped: false,
                    timeout_minutes: 2,
                    workflow_timeout_minutes: 5,
                    run_id: "run",
                    workflow_name: "CI",
                    job_key: "test",
                    needs: "[]",
                    matrix: "{}",
                    commands: r#"[["echo","ok"]]"#,
                    env: "{}",
                    step_env: "[]",
                    trust_level: "presubmit",
                    runner_server_id: None,
                    max_attempts: 1,
                    required_labels: "[]",
                },
            )
            .await?;
        let job = store.claim_job("test").await?;
        assert_eq!(job.runner_server_id.as_deref(), Some("worker"));
        assert!(
            matches!(shrink().await, Err(StoreError::InvalidTransition(code)) if code == "server_capacity_busy")
        );
        assert_eq!(store.server("worker").await?.capacity, 2);
        store
            .finish_job_attempt("test", job.attempts, true, None)
            .await?;
        assert_eq!(shrink().await?, settings(1));
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn server_action_admission_rechecks_login_grants_and_pinned_identity(
    ) -> Result<(), StoreError> {
        use ServerAccess::{Manage, Operate, Probe};
        let (store, path) = dispatch_fixture().await?;
        let first = issue_owner(&store).await;
        let other = store.issue_password_session("owner", "fixture").await?;
        ready_worker(&store, "host", 1).await;
        let row = store.server("host").await?;
        let admit = async |token: &str, access| {
            with_request_actor(
                "owner".into(),
                store.admit_server_action(token, &row, access, r#"{"event":"admission"}"#),
            )
            .await
        };
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='owner'")
            .execute(store.pool())
            .await?;
        with_request_actor("owner".into(), store.check_server_identity(&first, None)).await?;
        admit(&first, Manage).await?;
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(hash_token(&first))
            .execute(&mut *tx)
            .await?;
        {
            let pending = admit(&first, Manage);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
        }
        assert!(matches!(
            with_request_actor("owner".into(), store.check_server_identity(&first, None)).await,
            Err(StoreError::Forbidden)
        ));
        admit(&other, Operate).await?;
        sqlx::raw_sql("UPDATE users SET is_superadmin=0 WHERE id='owner'; INSERT INTO server_grants VALUES('host','owner',0,1,0,0)").execute(store.pool()).await?;
        assert!(matches!(
            admit(&other, Manage).await,
            Err(StoreError::Forbidden)
        ));
        admit(&other, Operate).await?;
        let probe = || {
            with_request_actor(
                "owner".into(),
                store.check_server_access(&other, "host", Probe),
            )
        };
        probe().await?;
        sqlx::query("UPDATE server_grants SET manage=1,operate=0")
            .execute(store.pool())
            .await?;
        probe().await?;
        assert!(matches!(
            admit(&other, Operate).await,
            Err(StoreError::Forbidden)
        ));
        admit(&other, Manage).await?;
        sqlx::query("UPDATE servers SET host_key_fingerprint='changed' WHERE id='host'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            admit(&other, Manage).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("UPDATE server_grants SET manage=0,can_use=1,deploy=1")
            .execute(store.pool())
            .await?;
        assert!(matches!(probe().await, Err(StoreError::Forbidden)));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event->>'$.event'='admission'"
            )
            .fetch_one(store.pool())
            .await?,
            4
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn grant_writes_recheck_the_session_after_waiting_for_the_writer(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "host", 1).await;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('admin','admin','Admin',1),('u','user','User',0);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('admin','unused',0),('u','unused',0);")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("admin", "unused").await?;
        let other = store.issue_password_session("admin", "unused").await?;
        let grant = ServerGrant {
            user_id: "u".into(),
            can_use: true,
            ..Default::default()
        };
        let assign = async |token: &str| {
            with_request_actor(
                "admin".into(),
                store.set_server_grant("host", token, &grant, None),
            )
            .await
        };
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(hash_token(&session))
            .execute(&mut *tx)
            .await?;
        let roster = async |token: &str| {
            with_request_actor("admin".into(), store.server_grants("host", token)).await
        };
        assert!(roster(&session).await?.items.is_empty());
        {
            let pending = assign(&session);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
        }
        assert!(matches!(roster(&session).await, Err(StoreError::Forbidden)));
        assert!(roster(&other).await?.items.is_empty());
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(assign(&other).await, Err(StoreError::Forbidden)));
        assert!(matches!(
            with_request_actor("admin".into(), store.create_member(&other, "newuser")).await,
            Err(StoreError::Forbidden)
        ));
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE event->>'$.kind' IN ('member.created','server.grant')").fetch_one(store.pool()).await?, 0);
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn trusted_host_is_exclusive_and_not_a_general_worker() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('admin','admin','Admin',1),('user','user','User',0);
          INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('user','unused',1),('admin','unused',0);").execute(store.pool()).await?;
        let admin = store.issue_password_session("admin", "unused").await?;
        let dedicated = CreateServerInput {
            name: "dedicated",
            host: "trusted.example",
            port: 22,
            user: "runner",
            role: "trusted",
            region: "west",
            host_key_confirmed: true,
            host_key_fingerprint: "SHA256:dedicated",
            labels: "[]",
            capacity: 1,
        };
        let register =
            || store.register_server("dedicated", &dedicated, Some((b"ciphertext", "admin")));
        assert!(store.create_server("dedicated", &dedicated).await.is_err());
        assert!(matches!(
            with_request_actor("user".into(), register()).await,
            Err(StoreError::Forbidden)
        ));
        with_request_actor("admin".into(), register()).await?;
        for role in ["worker", "deploy"] {
            for (host, host_key_fingerprint) in [
                ("TRUSTED.EXAMPLE.", "SHA256:other"),
                ("alias.example", dedicated.host_key_fingerprint),
            ] {
                let alias = CreateServerInput {
                    name: "other",
                    user: "other",
                    host,
                    port: 2222,
                    role,
                    host_key_fingerprint,
                    ..dedicated
                };
                assert!(matches!(
                    store.create_server("other", &alias).await,
                    Err(StoreError::InvalidTransition(_))
                ));
            }
        }
        for rights in [
            ServerGrant {
                manage: true,
                ..Default::default()
            },
            ServerGrant {
                operate: true,
                ..Default::default()
            },
            ServerGrant {
                can_use: true,
                ..Default::default()
            },
            ServerGrant {
                deploy: true,
                ..Default::default()
            },
        ] {
            let grant = ServerGrant {
                user_id: "user".into(),
                ..rights
            };
            assert!(matches!(
                with_request_actor(
                    "admin".into(),
                    store.set_server_grant("dedicated", &admin, &grant, None)
                )
                .await,
                Err(StoreError::Forbidden)
            ));
        }
        isolated_worker(&store, "dedicated").await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_workers_v1")
                .fetch_one(store.pool())
                .await?,
            0
        );
        store.create_run("run", "task").await?;
        let job = CreateJobInput {
            run_id: "run",
            workflow_name: "test",
            job_key: "fake",
            trust_level: "postsubmit",
            commands: r#"[["true"]]"#,
            needs: "[]",
            matrix: "{}",
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            runner_server_id: Some("dedicated"),
            skipped: false,
            max_attempts: 1,
            timeout_minutes: 10,
            workflow_timeout_minutes: 30,
        };
        assert!(store.create_job("fake", &job).await.is_err());
        assert!(matches!(
            store
                .create_deployment(
                    "deploy",
                    &CreateDeploymentInput {
                        run_id: "run",
                        server_id: "dedicated",
                        revision: "abc123",
                        health: "pending",
                        rollback_revision: None
                    }
                )
                .await,
            Err(StoreError::InvalidValue(_))
        ));
        store
            .create_job(
                "fake",
                &CreateJobInput {
                    runner_server_id: None,
                    ..job
                },
            )
            .await?;
        assert!(store.queued_jobs(10).await?.is_empty());
        assert!(store.claim_job("fake").await.is_err());
        ready_worker(&store, "ordinary", 1).await;
        assert_eq!(
            store.claim_job("fake").await?.runner_server_id.as_deref(),
            Some("ordinary")
        );
        let alias = CreateServerInput {
            name: "another",
            host: "localhost",
            host_key_fingerprint: "SHA256:third",
            ..dedicated
        };
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.register_server("another", &alias, Some((b"ciphertext", "admin")))
            )
            .await,
            Err(StoreError::InvalidTransition(_))
        ));
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn disk_alerts_use_only_the_latest_ready_probe() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-disk-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let gib = 1_i64 << 30;
        for (id, free, total, cleanup) in [
            ("critical", 0, None, serde_json::json!({"failed":true})),
            ("warning", gib, None, serde_json::json!({"errors":3})),
            (
                "ratio",
                2 * gib,
                Some(20 * gib + 1),
                serde_json::json!({"errors":0}),
            ),
            ("boundary", 2 * gib, Some(20 * gib), serde_json::Value::Null),
        ] {
            unprobed_worker(&store, id, 1).await;
            let node = serde_json::json!({"disk_available_bytes":free,"disk_total_bytes":total,
                "workspace_cleanup":cleanup});
            store
                .record_server_probe(
                    &store.server(id).await?,
                    None,
                    Ok((&node, &serde_json::Value::Null)),
                )
                .await?;
        }
        unprobed_worker(&store, "missing", 1).await;
        let s = store.activity_counts().await?;
        assert_eq!(
            (
                s.ready,
                s.disk_unknown,
                s.disk_low,
                s.disk_critical,
                s.cleanup_errors
            ),
            (5, 1, 3, 1, 2)
        );
        store
            .record_server_probe(
                &store.server("critical").await?,
                None,
                Err(ProbeFailure::Timeout),
            )
            .await?;
        isolated_worker(&store, "warning").await;
        let s = store.activity_counts().await?;
        assert_eq!(
            (
                s.ready,
                s.disk_unknown,
                s.disk_low,
                s.disk_critical,
                s.cleanup_errors
            ),
            (4, 2, 1, 0, 0)
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn idle_cache_alerts_require_positive_recovery_evidence() -> Result<(), StoreError> {
        use serde_json::{json, Value};
        let path = std::env::temp_dir().join(format!("jewel-cache-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        unprobed_worker(&store, "worker", 1).await;
        sqlx::query("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('u','admin','Admin',1)")
            .execute(store.pool()).await?;
        let mut host = store.server("worker").await?;
        let mut first = None;
        let limit = 8_i64 << 30;
        for (node, high, unknown) in [
            (
                json!({"build_cache":{"bytes":limit*3,"idle_bytes":limit-1}}),
                0,
                0,
            ),
            (
                json!({"build_cache":{"bytes":limit,"idle_bytes":limit}}),
                1,
                0,
            ),
            (json!({"build_cache":{"unknown":true}}), 0, 1),
            (json!({"build_cache":{"bytes":0,"idle_bytes":limit}}), 0, 1),
            (json!({}), 0, 0),
            (Value::Null, 0, 0),
            (
                json!({"build_cache":{"bytes":limit*2,"idle_bytes":limit+1}}),
                1,
                0,
            ),
            (json!({"build_cache":{"bytes":limit,"idle_bytes":0}}), 0, 0),
        ] {
            let outcome = if node.is_null() {
                Err(ProbeFailure::Timeout)
            } else {
                Ok((&node, &Value::Null))
            };
            host = store.record_server_probe(&host, None, outcome).await?;
            let counts = store.activity_counts().await?;
            assert_eq!((counts.cache_high, counts.cache_unknown), (high, unknown));
            assert_eq!(
                store.probe_history("worker").await?[0].build_cache.as_ref(),
                node.get("build_cache")
            );
            let inbox = store.notifications("u", 1, 10, false).await?;
            assert_eq!(inbox.total, high);
            if let Some(item) = inbox.items.first() {
                assert_eq!(item.state, "cache_high");
                if let Some(id) = &first {
                    assert_eq!(id, &item.id);
                    assert!(!item.unread);
                } else {
                    assert!(item.unread);
                    first = Some(item.id.clone());
                    assert_eq!(
                        store
                            .read_notifications("u", std::slice::from_ref(&item.id))
                            .await?,
                        1
                    );
                }
            }
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM notification_items WHERE kind='cache_high'"
            )
            .fetch_one(store.pool())
            .await?,
            0
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn quota_alerts_distinguish_busy_legacy_full_and_recovered() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-quota-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        unprobed_worker(&store, "worker", 1).await;
        sqlx::query("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('u','admin','Admin',1)")
            .execute(&store.pool).await?;
        let mut host = store.server("worker").await?;
        let mut receipt = Vec::new();
        for (used, expected) in [
            (Some(89), "ok"),
            (Some(90), "artifact_low"),
            (None, "unknown"),
            (Some(91), "artifact_low"),
            (Some(100), "artifact_full"),
            (Some(101), "artifact_full"),
            (Some(0), "ok"),
        ] {
            let quota = serde_json::json!({"used_bytes":used,"limit_bytes":100});
            let node = serde_json::json!({"artifact_quota":quota});
            host = store
                .record_server_probe(&host, None, Ok((&node, &serde_json::Value::Null)))
                .await?;
            assert_eq!(
                store.probe_history("worker").await?[0]
                    .artifact_quota
                    .as_ref(),
                Some(&quota)
            );
            let counts = store.activity_counts().await?;
            assert_eq!(counts.artifact_unknown, i64::from(expected == "unknown"));
            assert_eq!(
                counts.artifact_low,
                i64::from(expected.starts_with("artifact_"))
            );
            assert_eq!(counts.artifact_full, i64::from(expected == "artifact_full"));
            let inbox = store.notifications("u", 1, 10, false).await?;
            if expected.starts_with("artifact_") {
                assert_eq!(inbox.total, 1);
                let item = &inbox.items[0];
                assert_eq!(item.state, expected);
                if matches!(used, Some(90 | 100)) {
                    assert!(item.unread && !receipt.contains(&item.id));
                    receipt.push(item.id.clone());
                    assert_eq!(store.read_notifications("u", &receipt).await?, 1);
                } else {
                    assert!(!item.unread && receipt.last() == Some(&item.id));
                }
            } else {
                assert_eq!(inbox.total, 0);
            }
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM notification_reads")
                .fetch_one(&store.pool)
                .await?,
            0
        );
        host = store
            .record_server_probe(
                &host,
                None,
                Ok((&serde_json::json!({}), &serde_json::Value::Null)),
            )
            .await?;
        assert_eq!(store.activity_counts().await?.artifact_unknown, 1);
        store
            .record_server_probe(&host, None, Err(ProbeFailure::Timeout))
            .await?;
        assert_eq!(store.activity_counts().await?.artifact_unknown, 0);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn storage_notifications_follow_probe_episodes_and_live_grants() -> Result<(), StoreError>
    {
        let path = std::env::temp_dir().join(format!("jewel-alert-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        unprobed_worker(&store, "host", 1).await;
        sqlx::raw_sql(
            "INSERT INTO users(id,username,display_name,is_superadmin) VALUES
            ('admin','admin','Admin',1),('user','user','User',0);
            INSERT INTO server_grants VALUES('host','user',0,0,1,1);
            DROP TRIGGER notify_storage_v1;",
        )
        .execute(&store.pool)
        .await?;
        let warn =
            serde_json::json!({"disk_available_bytes":3_i64<<30,"disk_total_bytes":40_i64<<30});
        let link = serde_json::Value::Null;
        store
            .record_server_probe(&store.server("host").await?, None, Ok((&warn, &link)))
            .await?;
        // Backfill the old probe once, then carry its read receipt over a restart.
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.notifications("user", 1, 10, false).await?.total, 0);
        sqlx::query("UPDATE server_grants SET operate=1")
            .execute(&store.pool)
            .await?;
        let mut inbox = store.notifications("user", 1, 10, false).await?;
        assert_eq!(inbox.unread, 1);
        let item = inbox.items.pop().unwrap();
        assert_eq!(item.kind, "server");
        assert_eq!(item.state, "disk_low");
        assert_eq!(item.resource, "host");
        assert_eq!(item.context, "worker");
        assert!(item.run_id.is_none());
        let receipt = [item.id];
        assert_eq!(store.read_notifications("user", &receipt).await?, 1);
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let host = store.server("host").await?;
        let offline = store
            .record_server_probe(&host, None, Err(ProbeFailure::Timeout))
            .await?;
        assert_eq!(store.notifications("admin", 1, 10, false).await?.total, 0);
        let mut node = warn.clone();
        node["workspace_cleanup"] = serde_json::json!({"failed":true});
        store
            .record_server_probe(&offline, None, Ok((&node, &link)))
            .await?;
        let inbox = store.notifications("user", 1, 10, true).await?;
        assert_eq!((inbox.total, inbox.unread), (2, 1));
        assert_eq!(inbox.items[0].state, "cleanup_error");
        let cleanup = [inbox.items[0].id.clone()];
        assert_eq!(store.notifications("admin", 1, 10, false).await?.unread, 2);
        sqlx::query("UPDATE server_grants SET operate=0")
            .execute(&store.pool)
            .await?;
        assert_eq!(store.read_notifications("user", &cleanup).await?, 0);
        sqlx::query("UPDATE server_grants SET manage=1")
            .execute(&store.pool)
            .await?;
        assert_eq!(store.read_notifications("user", &cleanup).await?, 1);
        node["disk_available_bytes"] = 0.into();
        node["workspace_cleanup"] = serde_json::json!({"errors":7});
        for _ in 0..2 {
            store
                .record_server_probe(&host, None, Ok((&node, &link)))
                .await?;
        }
        let inbox = store.notifications("user", 1, 10, true).await?;
        assert_eq!((inbox.total, inbox.unread), (2, 1));
        assert_eq!(inbox.items[0].state, "disk_critical");
        assert_eq!(store.read_notifications("admin", &receipt).await?, 0);
        sqlx::query("UPDATE servers SET role='trusted'")
            .execute(&store.pool)
            .await?;
        assert_eq!(store.notifications("user", 1, 10, false).await?.total, 0);
        assert_eq!(store.notifications("admin", 1, 10, false).await?.total, 2);
        node =
            serde_json::json!({"disk_available_bytes":4_i64<<30,"workspace_cleanup":{"errors":0}});
        store
            .record_server_probe(&host, None, Ok((&node, &link)))
            .await?;
        assert_eq!(store.notifications("admin", 1, 10, false).await?.total, 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM notification_reads")
                .fetch_one(&store.pool)
                .await?,
            0
        );
        store
            .record_server_probe(&host, None, Ok((&warn, &link)))
            .await?;
        assert_ne!(
            store.notifications("admin", 1, 10, false).await?.items[0].id,
            receipt[0]
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn one_early_recheck_per_handshake_outage_survives_restart() -> Result<(), StoreError> {
        use ProbeFailure::*;
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        ready_worker(&store, "worker", 1).await;
        sqlx::raw_sql(
            "INSERT INTO server_keys VALUES('worker',x'01');
            INSERT INTO server_grants VALUES('worker','owner',0,1,0,0)",
        )
        .execute(store.pool())
        .await?;
        let age = "UPDATE probe_history SET checked_at=datetime('now','-40 seconds') WHERE server_id='worker'";
        for (actor, failure) in [
            (None, Credentials),
            (None, Identity),
            (None, Handshake),
            (None, Timeout),
            (None, LoginIncomplete),
            (Some("owner"), HandshakeInterruptedTwice),
        ] {
            store
                .record_server_probe(&store.server("worker").await?, actor, Err(failure))
                .await?;
            sqlx::query(age).execute(store.pool()).await?;
            assert!(store.due_probes(300).await?.is_empty());
            isolated_worker(&store, "worker").await;
        }
        let down = store
            .record_server_probe(
                &store.server("worker").await?,
                None,
                Err(HandshakeInterruptedTwice),
            )
            .await?;
        assert_eq!(down.status, "offline");
        assert!(!store.probe_still_due("worker", 300).await?);
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let history = |seconds| {
            with_request_actor(
                "owner".into(),
                store.visible_probe_history(&session, "worker", seconds),
            )
        };
        let page = history(300).await?;
        assert_eq!(page.interval_seconds, 300);
        assert_eq!(page.recheck_after_seconds, Some(30));
        assert_eq!(
            page.items[0].error.as_deref(),
            Some(HandshakeInterruptedTwice.code())
        );
        assert!(history(30).await?.recheck_after_seconds.is_none());
        assert!(history(0).await?.recheck_after_seconds.is_none());
        sqlx::query(age).execute(store.pool()).await?;
        assert!(store.due_probes(0).await?.is_empty());
        assert_eq!(store.due_probes(300).await?, ["worker"]);
        assert!(store.probe_still_due("worker", 300).await?);
        store
            .record_server_probe(&down, None, Err(HandshakeInterruptedTwice))
            .await?;
        sqlx::query(age).execute(store.pool()).await?;
        assert!(!store.probe_still_due("worker", 300).await?);
        assert!(history(300).await?.recheck_after_seconds.is_none());
        assert_eq!(store.due_probes(30).await?, ["worker"]);
        isolated_worker(&store, "worker").await;
        assert!(!store.probe_still_due("worker", 30).await?);
        sqlx::query("DELETE FROM server_keys")
            .execute(store.pool())
            .await?;
        assert_eq!(history(300).await?.interval_seconds, 0);
        sqlx::query("DELETE FROM server_grants")
            .execute(store.pool())
            .await?;
        assert!(matches!(history(300).await, Err(StoreError::Forbidden)));
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn scheduled_probes_require_managed_verified_hosts_and_keep_bounded_history(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-history-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        for id in ["managed", "legacy", "unverified", "untested"] {
            unprobed_worker(&store, id, 1).await;
            if id != "untested" {
                store
                    .record_server_probe(
                        &store.server(id).await?,
                        Some("admin"),
                        Ok((
                            &serde_json::json!({"disk_available_bytes":1000}),
                            &serde_json::Value::Null,
                        )),
                    )
                    .await?;
            }
        }
        sqlx::query("INSERT INTO server_keys SELECT id,x'00' FROM servers WHERE id<>'legacy'")
            .execute(store.pool())
            .await?;
        sqlx::query("UPDATE servers SET host_key_confirmed=0 WHERE id='unverified'")
            .execute(store.pool())
            .await?;
        sqlx::query("UPDATE probe_history SET checked_at=datetime('now','-10 minutes')")
            .execute(store.pool())
            .await?;
        assert!(store.due_probes(0).await?.is_empty());
        assert_eq!(store.due_probes(300).await?, ["managed"]);
        let original = store.server("managed").await?;
        let mut row = store
            .record_server_probe(&original, None, Err(ProbeFailure::Timeout))
            .await?;
        assert!(store.due_probes(300).await?.is_empty());
        assert!(matches!(
            store
                .record_server_probe(&original, None, Err(ProbeFailure::Invalid))
                .await,
            Err(StoreError::Conflict)
        ));
        for _ in 0..96 {
            row = store
                .record_server_probe(&row, None, Err(ProbeFailure::Channel))
                .await?;
        }
        assert_eq!(row.last_probe, original.last_probe);
        assert_eq!(row.status, "degraded");
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM probe_history WHERE server_id='managed'")
                .fetch_one(store.pool())
                .await?;
        assert_eq!(count, 96);
        assert_eq!(
            store.probe_history("legacy").await?[0].disk_available_bytes,
            Some(1000)
        );
        let ready = store
            .record_server_probe(
                &row,
                None,
                Ok((&serde_json::json!({"git":true}), &serde_json::Value::Null)),
            )
            .await?;
        assert_eq!(ready.status, "ready");
        let samples = store.probe_history("managed").await?;
        assert!(samples[0].automatic && samples[0].error.is_none());
        assert_eq!(samples[1].status, "degraded");
        for report in [
            serde_json::json!({"removed":1,"errors":0,"pressure":false}),
            serde_json::json!({"removed":0,"errors":0,"pressure":true}),
            serde_json::json!({"failed":true}),
        ] {
            let node = serde_json::json!({"workspace_cleanup":report,"disk_available_bytes":10,"disk_total_bytes":250});
            store
                .record_server_probe(&ready, None, Ok((&node, &serde_json::Value::Null)))
                .await?;
            let event: String =
                sqlx::query_scalar("SELECT event FROM audit_log ORDER BY rowid DESC LIMIT 1")
                    .fetch_one(store.pool())
                    .await?;
            let event: serde_json::Value = serde_json::from_str(&event).unwrap();
            assert_eq!(event["workspace_cleanup"], report);
            assert_eq!(event["automatic"], true);
            let samples = store.probe_history("managed").await?;
            assert_eq!(samples.len(), 96);
            assert_eq!(samples[0].disk_available_bytes, Some(10));
            assert_eq!(samples[0].disk_total_bytes, Some(250));
            assert_eq!(samples[0].workspace_cleanup.as_ref(), Some(&report));
            assert!(samples.last().unwrap().workspace_cleanup.is_none());
        }
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn probe_survives_reopen_and_failed_audit_cannot_mark_a_node_ready(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-probe-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        unprobed_worker(&store, "a", 1).await;
        unprobed_worker(&store, "b", 1).await;
        // Reopen a pre-capacity database with real history and migrate it in place.
        sqlx::raw_sql("DROP TRIGGER notify_storage_v1; DROP VIEW storage_alerts_v1; DROP VIEW server_storage_v1;
            DROP TRIGGER notify_artifacts_v1; DROP VIEW artifact_pressure_v1;
            DROP TRIGGER notify_build_cache_v1; DROP VIEW build_cache_pressure_v1;
            ALTER TABLE probe_history DROP COLUMN build_cache;
            ALTER TABLE probe_history DROP COLUMN artifact_quota;
            ALTER TABLE probe_history DROP COLUMN disk_total_bytes;
            ALTER TABLE probe_history DROP COLUMN workspace_cleanup;
            INSERT INTO probe_history(server_id,automatic,status,disk_available_bytes) VALUES('a',1,'ready',1024);")
            .execute(store.pool()).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let node = serde_json::json!({"os":"linux","arch":"aarch64","git":true,"disk_total_bytes":4096,"workspace_cleanup":{"failed":true}});
        let link = serde_json::json!({"rtt_us":181,"bytes_per_second":80521});
        let a = store.server("a").await?;
        let server = store
            .record_server_probe(&a, Some("admin"), Ok((&node, &link)))
            .await?;
        assert!(server.probed_at.is_some());
        assert_eq!(
            server.last_probe,
            Some(serde_json::json!({"node":node,"link":link}))
        );
        store
            .record_server_probe(&server, None, Err(ProbeFailure::Connection))
            .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let list = store.servers().await?;
        assert_eq!(list[0].last_probe, server.last_probe);
        assert_eq!(list[0].status, "offline");
        assert!(list[1].last_probe.is_none());
        sqlx::query("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'audit unavailable'); END").execute(store.pool()).await?;
        assert!(store
            .record_server_probe(&list[0], None, Ok((&node, &serde_json::Value::Null)))
            .await
            .is_err());
        assert_eq!(store.server("a").await?, list[0]);
        let history = store.probe_history("a").await?;
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].status, "offline");
        assert_eq!(history[0].rtt_us, None);
        assert!(history[0].workspace_cleanup.is_none());
        assert_eq!(history[1].rtt_us, Some(181));
        assert_eq!(
            history[1].workspace_cleanup.as_ref(),
            node.get("workspace_cleanup")
        );
        assert_eq!(history[1].disk_total_bytes, Some(4096));
        assert_eq!(history[2].disk_available_bytes, Some(1024));
        assert!(history[2].build_cache.is_none());
        assert!(history[2].disk_total_bytes.is_none() && history[2].workspace_cleanup.is_none());
        assert!(store.probe_history("b").await?.is_empty());
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    async fn publish_fixture(
        store: &Store,
        claim: &super::AgentClaim,
        revision: &str,
        checkpoint: &str,
    ) -> Result<(), StoreError> {
        store
            .prepare_publication(
                claim,
                "base",
                claim.pr_id.as_ref().map(|_| "prior"),
                revision,
                checkpoint,
                0,
            )
            .await?;
        assert!(
            store
                .resolve_publication(&claim.attempt, false, |_| Ok(true))
                .await?
        );
        Ok(())
    }

    fn choose_coder(choice: &str) -> RunOptions {
        RunOptions {
            coder_choice: Some(choice.into()),
            ..Default::default()
        }
    }

    async fn dispatch_fixture() -> Result<(Store, std::path::PathBuf), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-dispatch-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        store
            .create_repository("repo", "acme", "api", "main", "private")
            .await?;
        store
            .create_task(
                "task",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "Version",
                    description: "",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 1,
                },
            )
            .await?;
        for id in ["model", "critic"] {
            store
                .create_model_profile(
                    id,
                    &CreateModelProfileInput {
                        name: id,
                        base_url: "http://localhost",
                        model: "coder",
                        protocol: "openai_compatible",
                        scope: "instance",
                        harness: "minimal@1",
                        adaptation_status: "unadapted",
                        api_key_last4: "",
                        api_key_ciphertext: "",
                    },
                )
                .await?;
        }
        Ok((store, path))
    }

    #[tokio::test]
    async fn git_keys_recheck_the_original_session_under_the_write_lock() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        let owner = issue_owner(&store).await;
        let other = trigger_admin(&store).await?;
        let live = store.issue_password_session("owner", "fixture").await?;
        with_request_actor("owner".into(), async {
            assert!(matches!(
                store.git_keys(&other).await,
                Err(StoreError::Forbidden)
            ));
            store.add_git_key(&owner, "keep", "fp1").await?;
            let (_, id) = store.git_key_registration("fp1").await?.unwrap();
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&owner))
                .execute(&mut *lock)
                .await?;
            let writes = async {
                tokio::join!(
                    store.add_git_key(&owner, "late", "fp2"),
                    store.remove_git_key(&owner, &id)
                )
            };
            tokio::pin!(writes);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut writes)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(
                writes.await,
                (Err(StoreError::Forbidden), Err(StoreError::Forbidden))
            ));
            assert!(matches!(
                store.git_keys(&owner).await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(store.git_keys(&live).await?.len(), 1);
            assert!(store.git_key_registration("fp2").await?.is_none());
            store.remove_git_key(&live, &id).await?;
            assert!(store.git_key_registration("fp1").await?.is_none());
            Ok::<_, StoreError>(())
        })
        .await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn dashboard_rechecks_the_original_session_and_uses_one_snapshot(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let admin = trigger_admin(&store).await?;
        let owner = issue_owner(&store).await;
        store.create_run("r", "task").await?;
        ready_worker(&store, "target", 1).await;
        sqlx::raw_sql("UPDATE servers SET role='deploy' WHERE id='target';
            INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES('d','r','target','head','queued','pending');
            UPDATE deployments SET state='failed' WHERE id='d';
            INSERT INTO server_grants VALUES('target','owner',0,1,0,0);")
            .execute(store.pool()).await?;
        with_request_actor("admin".into(), async {
            for bad in [None, Some(owner.as_str())] {
                assert!(matches!(
                    store.dashboard(bad).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.read_children("r", bad).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.visible_deployment("d", bad).await,
                    Err(StoreError::Forbidden)
                ));
            }
            let session = Some(admin.as_str());
            let mut before = store.dashboard(session).await?;
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                .execute(store.pool())
                .await?;
            assert!(before.identity().await?.unwrap().is_superadmin);
            assert_eq!(before.users().await?.len(), 2);
            assert_eq!(before.inbox(1, 5, false).await?.unread, 1);
            assert_eq!(before.servers().await?.len(), 1);
            drop(before);
            let mut view = store.dashboard(session).await?;
            assert!(!view.identity().await?.unwrap().is_superadmin);
            assert!(matches!(view.users().await, Err(StoreError::Forbidden)));
            assert!(matches!(
                view.organizations().await,
                Err(StoreError::Forbidden)
            ));
            assert!(view.repositories().await?.is_empty());
            assert!(view.tasks().await?.is_empty());
            assert!(view.runs().await?.items.is_empty());
            assert!(view.servers().await?.is_empty());
            assert!(view.deployments().await?.is_empty());
            assert_eq!(view.inbox(1, 5, false).await?.total, 0);
            assert_eq!(
                view.deployment_history(&DeploymentQuery::default())
                    .await?
                    .counts
                    .total,
                0
            );
            assert!(matches!(
                view.task("task").await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.visible_deployment("d", session).await,
                Err(StoreError::NotFound)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        with_request_actor("owner".into(), async {
            let session = Some(owner.as_str());
            let mut view = store.dashboard(session).await?;
            assert_eq!(view.task("task").await?.id, "task");
            assert_eq!(view.deployments().await?[0].run_id.as_deref(), Some("r"));
            drop(view);
            sqlx::query("INSERT INTO organizations(id,slug,name) VALUES('org','acme','Team')")
                .execute(store.pool())
                .await?;
            let mut view = store.dashboard(session).await?;
            assert!(view.runs().await?.items.is_empty());
            assert!(matches!(
                view.task("task").await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.read_children("r", session).await,
                Err(StoreError::Forbidden)
            ));
            assert!(view
                .deployment_history(&DeploymentQuery::default())
                .await?
                .items[0]
                .run_id
                .is_none());
            assert!(store
                .visible_deployment("d", session)
                .await?
                .record
                .run_id
                .is_none());
            let item = view.inbox(1, 5, true).await?.items.remove(0);
            assert!(item.run_id.is_none());
            drop(view);
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&owner))
                .execute(&mut *lock)
                .await?;
            let receipt = store.mark_notifications_read(&owner, std::slice::from_ref(&item.id));
            tokio::pin!(receipt);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut receipt)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(receipt.await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store.dashboard(session).await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(store.notifications("owner", 1, 5, true).await?.unread, 1);
            Ok::<_, StoreError>(())
        })
        .await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn run_controls_recheck_identity_and_delegation_after_waiting() -> Result<(), StoreError>
    {
        use jewel_core::RunState::*;
        let (store, path) = dispatch_fixture().await?;
        let old = trigger_admin(&store).await?;
        let live = store.issue_password_session("admin", "unused").await?;
        let owner = issue_owner(&store).await;
        let before = store.create_run("r", "task").await?;
        with_request_actor("admin".into(), async {
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&old))
                .execute(&mut *lock)
                .await?;
            let pending = store.request_transition("r", Queued, "", Some(0), Some(&old));
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store.run_detail("r", Some(&old)).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .request_workflow("r", WorkflowAction::Advance, false, false, None, Some(&old))
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.request_transition("r", Queued, "", None, None).await,
                Err(StoreError::Forbidden)
            ));
            assert!(store.run_detail("r", Some(&live)).await?.can_control);
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                store
                    .request_workflow(
                        "r",
                        WorkflowAction::Advance,
                        false,
                        false,
                        None,
                        Some(&live)
                    )
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .request_transition("r", Queued, "", None, Some(&live))
                    .await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        assert_eq!(store.run("r").await?, before);
        store.transition_run("r", Queued, "queue").await?;
        with_request_actor("owner".into(), async {
            let change = |state, version| store.request_transition("r", state, "", Some(version), Some(&owner));
            assert!(!store.run_detail("r", Some(&owner)).await?.can_control);
            assert!(matches!(change(Paused,1).await, Err(StoreError::Forbidden)));
            sqlx::query("INSERT INTO agent_dispatch(run_id,phase,delegated_by) VALUES('r','queued','owner')").execute(store.pool()).await?;
            assert!(matches!(change(NeedsHuman,1).await, Err(StoreError::Forbidden)));
            assert_eq!(change(Paused,1).await?.state_version,2);
            assert_eq!(store.run_detail("r", Some(&owner)).await?.can_resume, Some(true));
            sqlx::query("CREATE TRIGGER no_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
            assert!(matches!(change(Queued,2).await, Err(StoreError::Database(_))));
            assert_eq!(store.run_detail("r", Some(&owner)).await?.can_resume, Some(true));
            sqlx::query("DROP TRIGGER no_audit").execute(store.pool()).await?;
            assert_eq!(change(Queued,2).await?.state_version,3);
            assert!(matches!(change(Paused,1).await, Err(StoreError::RunChanged)));
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES('org','Shadow','acme')").execute(store.pool()).await?;
            assert!(matches!(store.run_detail("r", Some(&owner)).await, Err(StoreError::Forbidden)));
            assert!(matches!(change(Cancelled,3).await, Err(StoreError::Forbidden)));
            Ok::<_,StoreError>(())
        }).await?;
        assert_eq!(store.run_events("r").await?.len(), 4);
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn takeover_mutations_require_live_authority_and_the_confirmed_lease(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let admin = trigger_admin(&store).await?;
        let old = issue_owner(&store).await;
        let live = store.issue_password_session("owner", "fixture").await?;
        store.create_run("r", "task").await?;
        store
            .transition_run("r", jewel_core::RunState::Queued, "queue")
            .await?;
        sqlx::query(
            "INSERT INTO agent_dispatch(run_id,phase,delegated_by) VALUES('r','queued','owner')",
        )
        .execute(store.pool())
        .await?;
        let request = with_request_actor("owner".into(), async {
            let preview = store.takeover_preview("r").await?.unwrap();
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&old))
                .execute(&mut *lock)
                .await?;
            let pending = store.request_takeover("r", &old, None, 60, Some(&preview));
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store.takeover_detail("r", Some(&old)).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.request_takeover("r", &admin, None, 60, None).await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(store.takeover_detail("r", Some(&live)).await?, (None, None));
            let take = || store.request_takeover("r", &live, None, 60, Some(&preview));
            let (a, b) = tokio::join!(take(), take());
            let lease = match (a, b) {
                (Ok(l), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(l)) => l,
                _ => panic!("expected exactly one lease"),
            };
            assert_eq!(lease.holder, "acme");
            let request = TakeoverReturn {
                takeover_id: lease.id.clone(),
                expected: store.takeover_preview("r").await?,
                ..Default::default()
            };
            assert!(matches!(
                store.request_return("r", &old, &request).await,
                Err(StoreError::Forbidden)
            ));
            sqlx::query("UPDATE agent_dispatch SET delegated_by=NULL WHERE run_id='r'")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                store.request_return("r", &live, &request).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.request_takeover("r", &live, None, 60, None).await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(
                store.takeover_detail("r", Some(&live)).await?,
                (Some(lease), None)
            );
            Ok::<_, StoreError>(request)
        })
        .await?;
        with_request_actor("admin".into(), async {
            let release = || store.force_release_takeover("r", &request.takeover_id,"reason", &admin);
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'").execute(store.pool()).await?;
            assert!(matches!(release().await, Err(StoreError::Forbidden)));
            sqlx::raw_sql("UPDATE users SET is_superadmin=1 WHERE id='admin'; CREATE TRIGGER deny_release BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
            assert!(matches!(release().await, Err(StoreError::Database(_))));
            assert_eq!(store.run_takeover("r").await?.unwrap().status, "active");
            sqlx::query("DROP TRIGGER deny_release").execute(store.pool()).await?;
            assert_eq!(release().await?.status,"released");
            assert_eq!(store.run("r").await?.state_version,2);
            Ok::<_, StoreError>(())
        }).await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn workflow_advance_is_versioned_and_rollback_creates_exactly_one_task(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("r", "task").await?;
        let advance = |version| {
            store.request_workflow(
                "r",
                WorkflowAction::Advance,
                false,
                false,
                Some(version),
                None,
            )
        };
        let (a, b) = tokio::join!(advance(0), advance(0));
        assert!(matches!(
            (a, b),
            (
                Ok(RunWorkflowReceipt::Advanced(_)),
                Err(StoreError::RunChanged)
            ) | (
                Err(StoreError::RunChanged),
                Ok(RunWorkflowReceipt::Advanced(_))
            )
        ));
        assert_eq!(store.run("r").await?.state, "Queued");
        sqlx::raw_sql("UPDATE runs SET state='RollingBack' WHERE id='r';
           CREATE TRIGGER reject_task BEFORE INSERT ON tasks BEGIN SELECT RAISE(ABORT,'interrupted'); END;").execute(store.pool()).await?;
        assert!(matches!(advance(2).await, Err(StoreError::Database(_))));
        assert_eq!(store.run("r").await?.state, "RollingBack");
        assert_eq!(store.run_events("r").await?.len(), 2);
        sqlx::query("DROP TRIGGER reject_task")
            .execute(store.pool())
            .await?;
        let RunWorkflowReceipt::RolledBack {
            run,
            follow_up_task,
        } = advance(2).await?
        else {
            panic!("missing rollback receipt")
        };
        assert_eq!(run.state_version, 3);
        assert_eq!(run.state, "RolledBack");
        assert_eq!(*follow_up_task, store.task(&follow_up_task.id).await?);
        assert!(matches!(advance(2).await, Err(StoreError::RunChanged)));
        assert_eq!(store.tasks().await?.len(), 2);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event->>'$.event'='run.transition'"
            )
            .fetch_one(store.pool())
            .await?,
            2
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn webhook_receives_are_bounded_and_consume_only_accepted_updates(
    ) -> Result<(), StoreError> {
        use webhooks::{Event, PushBatch};
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='owner'")
            .execute(store.pool())
            .await?;
        let key = MasterKey::generate();
        let hook = with_request_actor(
            "owner".into(),
            store.add_webhook(
                &session,
                "repo",
                "example.org",
                "https://example.org/",
                vec![Event::Push],
                &key,
            ),
        )
        .await?;
        let ids = serde_json::json!([hook.id]).to_string();
        let batch = |range: std::ops::Range<usize>| {
            let mut batch = PushBatch::default();
            for i in range {
                batch.add(&format!("refs/tags/t{i}"), &"0".repeat(40), &"a".repeat(40));
            }
            batch
        };
        let receipt = uuid::Uuid::now_v7();
        batch(0..3).reserve(&path, receipt).await?;
        batch(3..4).confirm(&path, &ids, receipt, false).await?;
        assert_eq!(store.activity_counts().await?.webhook_pending, 0);
        sqlx::query("CREATE TRIGGER fail_delivery BEFORE INSERT ON webhook_deliveries BEGIN SELECT RAISE(ABORT,'fixture'); END").execute(store.pool()).await?;
        assert!(batch(0..1)
            .confirm(&path, &ids, receipt, false)
            .await
            .is_err());
        sqlx::query("DROP TRIGGER fail_delivery")
            .execute(store.pool())
            .await?;
        batch(0..1).confirm(&path, &ids, receipt, false).await?;
        assert_eq!(store.activity_counts().await?.webhook_pending, 1);
        batch(0..2).confirm(&path, &ids, receipt, true).await?;
        batch(0..3).confirm(&path, &ids, receipt, true).await?;
        assert_eq!(store.activity_counts().await?.webhook_pending, 2);
        let large = uuid::Uuid::now_v7();
        batch(0..1030).reserve(&path, large).await?;
        batch(1..2).confirm(&path, &ids, large, false).await?;
        assert_eq!(store.activity_counts().await?.webhook_pending, 2);
        batch(1..1030).confirm(&path, &ids, large, true).await?;
        batch(1..1030).confirm(&path, &ids, large, true).await?;
        let stats = store.activity_counts().await?;
        assert_eq!((stats.webhook_pending, stats.webhook_dropped), (1024, 7));
        let lost = uuid::Uuid::now_v7();
        batch(0..1).reserve(&path, lost).await?;
        sqlx::query("UPDATE webhook_receives SET expires=0")
            .execute(store.pool())
            .await?;
        store.prune_push_receipts().await?;
        batch(0..1).confirm(&path, &ids, lost, true).await?;
        assert_eq!(store.activity_counts().await?.webhook_dropped, 7);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM webhook_receives")
                .fetch_one(store.pool())
                .await?,
            0
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn webhook_transactions_leases_retries_and_bounds() -> Result<(), StoreError> {
        use webhooks::Event;
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        let key = MasterKey::generate();
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='owner'")
            .execute(store.pool())
            .await?;
        store.create_run("r", "task").await?;
        unprobed_worker(&store, "target", 1).await;
        with_request_actor("owner".into(),async {
            let add=||store.add_webhook(&session,"repo","example.org","https://example.org/hook",
                vec![Event::Deploy,Event::Pr,Event::Review],&key);
            let first=add().await?;
            sqlx::raw_sql("INSERT INTO import_origins(local_id,repository_id,kind,source_id,source_provider,original_number,source_url,original_login)
                VALUES('foreign','repo','pr','42','github','42','https://example.org/42','someone');
                INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch) VALUES('foreign','repo','title','body','topic','main');
                UPDATE pull_requests SET state='closed' WHERE id='foreign';
                INSERT INTO reviews(id,pull_request_id,reviewer,decision,body) VALUES('note','foreign','someone','comment','private');")
                .execute(store.pool()).await?;
            let mut tx=store.pool().begin().await?;
            sqlx::query("INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES('d','r','target','head','queued','private')")
                .execute(&mut *tx).await?;
            tx.rollback().await?;
            assert!(store.due_webhook().await?.is_none());
            sqlx::query("INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES('d','r','target','head','queued','private')")
                .execute(store.pool()).await?;
            let (a,b)=tokio::try_join!(store.due_webhook(),store.due_webhook())?;
            assert_ne!(a.is_some(),b.is_some());
            let stale=a.or(b).unwrap();
            assert_eq!(stale.event,"deploy");
            assert_eq!(serde_json::from_str::<serde_json::Value>(&stale.payload).unwrap(),serde_json::json!({"id":"d","run_id":"r","state":"queued"}));
            assert_eq!(stale.destination(&key)?.1,first.secret);
            assert!(stale.destination(&MasterKey::generate()).is_err());
            store.finish_webhook(&stale,Err("timeout")).await?;
            assert!(!store.webhook_active(&stale).await?);
            store.finish_webhook(&stale,Ok(204)).await?;
            let delay=|| sqlx::query_scalar::<_,i64>("SELECT due-unixepoch() FROM webhook_deliveries").fetch_one(store.pool());
            assert!((4..=5).contains(&delay().await?));
            for attempt in 2..=5 {
                sqlx::query("UPDATE webhook_deliveries SET due=0").execute(store.pool()).await?;
                store.finish_webhook(&stale,Ok(204)).await?;
                let claim=store.due_webhook().await?.unwrap();
                assert_eq!((claim.id.as_str(),claim.attempts),(stale.id.as_str(),attempt));
                store.finish_webhook(&stale,Ok(204)).await?;
                assert!(store.webhook_active(&claim).await?);
                store.finish_webhook(&claim,Ok(503)).await?;
                let expected = [30,120,600,0][(attempt-2) as usize];
                assert!((expected-1..=expected).contains(&delay().await?));
                assert!(store.due_webhook().await?.is_none());
            }
            let rows=store.webhooks(&session,"repo").await?;
            let row=&rows[0].recent[0];
            assert_eq!((row.state.as_str(),row.attempts,row.status),("failed",5,Some(503)));
            sqlx::query("UPDATE deployments SET state='succeeded' WHERE id='d'").execute(store.pool()).await?;
            let next=store.due_webhook().await?.unwrap();
            assert!(next.payload.contains("succeeded"));
            store.finish_webhook(&next,Ok(204)).await?;
            store.webhook_action(&session,"repo",&first.id,"test").await?;
            sqlx::query("UPDATE webhook_deliveries SET attempts=4 WHERE event='ping'")
                .execute(store.pool()).await?;
            let last=store.due_webhook().await?.unwrap();
            assert_eq!(last.attempts,5);
            sqlx::query("UPDATE webhook_deliveries SET due=0 WHERE event='ping'")
                .execute(store.pool()).await?;
            store.finish_webhook(&last,Ok(204)).await?;
            assert!(store.due_webhook().await?.is_none());
            let rows=store.webhooks(&session,"repo").await?;
            let interrupted=&rows[0].recent[0];
            assert_eq!((interrupted.state.as_str(),interrupted.attempts,interrupted.error.as_deref()),
                       ("failed",5,Some("interrupted")));
            sqlx::raw_sql("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1024)
                INSERT INTO webhook_deliveries(hook,event,payload) SELECT id,'deploy','{}' FROM webhooks,n;")
                .execute(store.pool()).await?;
            let second=add().await?;
            sqlx::query("UPDATE deployments SET state='rolled_back' WHERE id='d'").execute(store.pool()).await?;
            let rows=store.webhooks(&session,"repo").await?;
            assert_eq!((rows[0].pending,rows[1].pending,rows[1].dropped),(1,1024,1));
            assert_eq!(rows[1].recent.len(),20);
            let stats=store.activity_counts().await?;
            assert_eq!((stats.webhook_pending,stats.webhook_failed,stats.webhook_dropped),(1025,2,1));
            let claimed=store.due_webhook().await?.unwrap();
            assert_eq!(claimed.hook,second.id);
            sqlx::query("UPDATE webhook_deliveries SET state='delivered' WHERE hook=? AND state='pending'")
                .bind(&first.id).execute(store.pool()).await?;
            assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM webhook_deliveries WHERE hook=?")
                .bind(&first.id).fetch_one(store.pool()).await?,100);
            store.webhook_action(&session,"repo",&second.id,"remove").await?;
            assert!(!store.webhook_active(&claimed).await?);
            store.revoke_session(&session).await?;
            assert!(matches!(store.webhook_action(&session,"repo",&first.id,"remove").await,Err(StoreError::Forbidden)));
            Ok::<_,StoreError>(())
        }).await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn deployment_pages_keep_totals_and_stable_time_ties() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("r", "task").await?;
        unprobed_worker(&store, "target", 1).await;
        sqlx::raw_sql("UPDATE servers SET role='deploy' WHERE id='target';
            WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<1005)
            INSERT INTO deployments(id,run_id,server_id,revision,state,health,created_at)
            SELECT printf('%04d',n),'r','target','head',CASE n WHEN 1 THEN 'succeeded' WHEN 2 THEN 'failed'
                WHEN 3 THEN 'rolled_back' WHEN 4 THEN 'rejected' ELSE 'queued' END,'pending','2026-01-01' FROM ids;")
            .execute(store.pool()).await?;
        let query = DeploymentQuery::default();
        let first = store
            .dashboard(None)
            .await?
            .deployment_history(&query)
            .await?;
        assert_eq!(
            (
                first.counts.total,
                first.counts.finished,
                first.counts.succeeded
            ),
            (1005, 3, 1)
        );
        assert!(first.older && !first.newer && !first.missing);
        assert_eq!(first.items.len(), 25);
        assert_eq!(first.items[24].id, "0981");
        let next = DeploymentQuery {
            before: Some("0981".into()),
            ..Default::default()
        };
        let second = store
            .dashboard(None)
            .await?
            .deployment_history(&next)
            .await?;
        assert!(second.older && second.newer && !second.missing);
        assert_eq!(second.items[0].id, "0980");
        sqlx::query("INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES('latest','r','target','new','succeeded','healthy')")
            .execute(store.pool()).await?;
        let back = DeploymentQuery {
            after: Some("0980".into()),
            ..Default::default()
        };
        let earlier = store
            .dashboard(None)
            .await?
            .deployment_history(&back)
            .await?;
        assert_eq!(earlier.items, first.items);
        assert!(earlier.newer && earlier.older);
        assert_eq!(earlier.counts.succeeded, 2);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn job_history_cursors_keep_equal_timestamps_stable() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("r", "task").await?;
        store.create_run("other", "task").await?;
        sqlx::query(
            "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<9)
            INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,created_at)
            SELECT n,CASE WHEN n=9 THEN 'other' ELSE 'r' END,'CI',n,
            CASE WHEN n%2 THEN 'periodic' ELSE 'presubmit' END,'2026-01-01 00:00:00' FROM ids",
        )
        .execute(store.pool())
        .await?;
        let mut q = JobQuery {
            limit: Some(2),
            level: Some("periodic".into()),
            ..Default::default()
        };
        let page = store.job_history("r", None, &q).await?;
        assert_eq!(page.counts["periodic"], 4);
        assert_eq!(page.counts["presubmit"], 4);
        assert!(page.queued && page.older && !page.newer && !page.missing);
        assert_eq!(page.items[0].id, "7");
        assert_eq!(page.items[1].id, "5");
        assert!(serde_json::to_value(&page).unwrap()["items"][0]
            .get("commands")
            .is_none());
        q.before = Some("5".into());
        sqlx::query("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level) VALUES('new','r','CI','new','periodic')").execute(store.pool()).await?;
        let next = store.job_history("r", None, &q).await?;
        assert!(next.newer && !next.older);
        assert_eq!(next.items[0].id, "3");
        assert_eq!(next.items[1].id, "1");
        q.after = Some("3".into());
        assert!(store.job_history("r", None, &q).await.is_err());
        q.before = None;
        let previous = store.job_history("r", None, &q).await?;
        assert!(previous.newer && previous.older);
        assert_eq!(previous.items[0].id, "7");
        assert_eq!(previous.items[1].id, "5");
        q.after = None;
        for id in ["9", "8", "absent"] {
            q.focus = Some(id.into());
            let missing = store.job_history("r", None, &q).await?;
            assert!(missing.missing && !missing.newer);
            assert_eq!(missing.items[0].id, "new");
        }
        q.focus = Some("3".into());
        let focused = store.job_history("r", None, &q).await?;
        assert!(focused.newer && !focused.older && !focused.missing);
        assert_eq!(focused.items[0].id, "3");
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn role_harnesses_require_live_admin_and_a_capable_worker() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        let task = CreateTaskInput {
            owner: "acme",
            repository: "api",
            title: "Parallel",
            description: "",
            mode: "group",
            merge_policy: "agent_plus_human",
            max_rework: 1,
        };
        let mut preview = TaskPreview {
            repository_id: "repo".into(),
            default_branch: "main".into(),
            models: store
                .set_repository_models("acme", "api", "model", Some("critic"), "owner")
                .await?,
            tester_harness: None,
            issue: None,
            coder_choice: None,
            role_harnesses: Some(RoleHarnesses {
                planner: Some("jewel-native@1".into()),
                coder: Some("text-tools@1".into()),
                reviewer: Some("jewel-native@1".into()),
            }),
        };
        let key = "00000000000000000000000000000001";
        let create = async |preview: &TaskPreview| {
            with_request_actor(
                "owner".into(),
                store.create_task_run(Some(&session), key, &task, preview),
            )
            .await
        };
        assert!(matches!(create(&preview).await, Err(StoreError::Forbidden)));
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='owner'")
            .execute(store.pool())
            .await?;
        preview.models[0].harness = "text-tools@1".into();
        assert!(matches!(create(&preview).await, Err(StoreError::Conflict)));
        preview.models[0].harness = "minimal@1".into();
        let run = create(&preview).await?;
        let models = store.run_models(&run.id).await?;
        assert_eq!(
            models
                .iter()
                .map(|m| (m.role.as_str(), m.harness.as_str()))
                .collect::<Vec<_>>(),
            [
                ("coder", "text-tools@1"),
                ("planner", "jewel-native@1"),
                ("reviewer", "jewel-native@1"),
                ("tester", "text-tools@1")
            ]
        );
        assert_eq!(create(&preview).await?, run);
        let roles = preview.role_harnesses.take();
        assert!(matches!(create(&preview).await, Err(StoreError::Conflict)));
        preview.role_harnesses = roles;
        sqlx::query("UPDATE auth_sessions SET expires_at=CURRENT_TIMESTAMP WHERE user_id='owner'")
            .execute(store.pool())
            .await?;
        assert!(matches!(create(&preview).await, Err(StoreError::Forbidden)));
        let options = RunOptions {
            role_harnesses: preview.role_harnesses.clone(),
            ..Default::default()
        };
        let replay = with_request_actor(
            "owner".into(),
            store.create_selected_run("expired", &run.task_id, Some(&session), &options),
        )
        .await;
        assert!(matches!(replay, Err(StoreError::Forbidden)));
        store.enqueue_agent(&run.id, "owner").await?;
        ready_worker(&store, "worker", 2).await;
        assert!(store.claim_agent().await?.is_none());
        for version in [
            serde_json::json!("1"),
            serde_json::json!(true),
            serde_json::json!(1),
        ] {
            let node = serde_json::json!({"agent_sandbox":1,"planner_harness":version});
            store
                .record_server_probe(
                    &store.server("worker").await?,
                    None,
                    Ok((&node, &serde_json::Value::Null)),
                )
                .await?;
            if !version.is_number() {
                assert!(store.claim_agent().await?.is_none());
            }
        }
        let claim = store.claim_agent().await?.unwrap();
        let metrics = |harness: &str| {
            serde_json::json!({"kind":"harness.metrics","data":{"role":"planner","harness":harness,"steps":2,"tool_parse_failures":0,"edit_failures":0,"loops":0}}).to_string()
        };
        assert!(matches!(
            store.agent_event(&claim, &metrics("text-tools@1")).await,
            Err(StoreError::Conflict)
        ));
        store
            .agent_event(&claim, &metrics("jewel-native@1"))
            .await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn checkpoint_publication_rechecks_writer_and_pins_the_event_actor(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let admin = trigger_admin(&store).await?;
        let revoked = store.issue_password_session("admin", "unused").await?;
        let owner = issue_owner(&store).await;
        store.create_run("run", "task").await?;
        let reader = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&revoked))
        })
        .await?;
        let task = store.checkpoint_task(&reader, "run", true).await?;
        let intent = CheckpointIntent {
            run_id: "run".into(),
            repository_id: task.repository_id.clone(),
            business_commit: "a".repeat(40),
            previous_commit: None,
            checkpoint: "b".repeat(40),
            redactions: 1,
        };
        let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(hash_token(&revoked))
            .execute(&mut *lock)
            .await?;
        {
            let pending = store.reserve_checkpoint(&reader, &task, &intent);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
        }
        assert!(matches!(
            store.checkpoint_task(&reader, "run", false).await,
            Err(StoreError::Forbidden)
        ));
        assert!(store.pending_checkpoints(true).await?.is_empty());
        let member = with_request_actor("owner".into(), async {
            ReplayReader::capture(Some(&owner))
        })
        .await?;
        assert_eq!(store.checkpoint_task(&member, "run", false).await?, task);
        assert!(matches!(
            store.reserve_checkpoint(&member, &task, &intent).await,
            Err(StoreError::Forbidden)
        ));
        let valid = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&admin))
        })
        .await?;
        let mut stale = task.clone();
        stale.repository_name = "renamed".into();
        assert!(matches!(
            store.reserve_checkpoint(&valid, &stale, &intent).await,
            Err(StoreError::RunChanged)
        ));
        let attempt = store.reserve_checkpoint(&valid, &task, &intent).await?;
        assert!(matches!(
            store.reserve_checkpoint(&valid, &task, &intent).await,
            Err(StoreError::RunChanged)
        ));
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.checkpoint_task(&valid, "run", true).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("UPDATE runs SET state='unknown' WHERE id='run'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.resolve_checkpoint(&attempt, |_, _| Ok(true)).await,
            Err(StoreError::CorruptRunState)
        ));
        assert_eq!(store.pending_checkpoints(true).await?, [attempt.as_str()]);
        sqlx::query("UPDATE runs SET state='Created' WHERE id='run'")
            .execute(store.pool())
            .await?;
        store.resolve_checkpoint(&attempt, |_, _| Ok(true)).await?;
        store
            .resolve_checkpoint(&attempt, |_, _| panic!("duplicate reconciliation"))
            .await?;
        let actors: Vec<String> = sqlx::query_scalar(
            "SELECT event->>'$.actor' FROM audit_log WHERE event->>'$.kind'='checkpoint.appended'",
        )
        .fetch_all(store.pool())
        .await?;
        assert_eq!(actors, ["admin"]);
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn model_bindings_recheck_actor_generation_and_pinned_roles() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let admin = trigger_admin(&store).await?;
        let revoked = store.issue_password_session("admin", "unused").await?;
        let owner = issue_owner(&store).await;
        let items = store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        store.create_run("run", "task").await?;
        with_request_actor("admin".into(), async {
            let read = || store.repository_models("acme", "api", Some(&admin));
            let before = read().await?;
            let update = RepositoryModels::Reviewed {
                expected_revision: before.revision.clone(),
                items: vec![items[0].clone()],
            };
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&revoked))
                .execute(&mut *lock)
                .await?;
            let pending = store.bind_repository_models("acme", "api", &update, &revoked);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            for bad in [Some(revoked.as_str()), Some(owner.as_str()), None] {
                assert!(matches!(
                    store.child_diff("run", 1, bad).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.edit_snapshot("run", 1, bad).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.visible_models(bad).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.repository_models("acme", "api", bad).await,
                    Err(StoreError::Forbidden)
                ));
                if let Ok(reader) = ReplayReader::capture(bad) {
                    assert!(matches!(
                        store.read_run_models("run", &reader).await,
                        Err(StoreError::Forbidden)
                    ));
                }
            }
            assert_eq!(read().await?.revision, before.revision);
            let (first, second) = tokio::join!(
                store.bind_repository_models("acme", "api", &update, &admin),
                store.bind_repository_models("acme", "api", &update, &admin)
            );
            assert!(matches!(
                (first, second),
                (Ok(_), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(_))
            ));
            store
                .set_repository_models("acme", "api", "model", Some("critic"), "admin")
                .await?;
            let restored = read().await?;
            assert_eq!(restored.items, items);
            assert_ne!(restored.revision, before.revision);
            assert!(matches!(
                store
                    .bind_repository_models("acme", "api", &update, &admin)
                    .await,
                Err(StoreError::Conflict)
            ));
            sqlx::query("UPDATE model_profiles SET harness='text-tools@1' WHERE id='critic'")
                .execute(store.pool())
                .await?;
            assert_ne!(read().await?.revision, restored.revision);
            let reader = ReplayReader::capture(Some(&admin))?;
            assert_eq!(store.read_run_models("run", &reader).await?, items);
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                .execute(store.pool())
                .await?;
            assert!(store.visible_models(Some(&admin)).await?.is_empty());
            assert!(matches!(read().await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store.read_run_models("run", &reader).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .bind_repository_models("acme", "api", &update, &admin)
                    .await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        with_request_actor("owner".into(), async {
            let reader = ReplayReader::capture(Some(&owner))?;
            assert_eq!(store.read_run_models("run", &reader).await?, items);
            assert!(matches!(
                store.child_diff("run", 1, Some(&owner)).await,
                Err(StoreError::NotFound)
            ));
            assert!(matches!(
                store.edit_snapshot("run", 1, Some(&owner)).await,
                Err(StoreError::NotFound)
            ));
            let read = || store.repository_models("acme", "api", Some(&owner));
            assert_eq!(read().await?.items[1].harness, "text-tools@1");
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES('shadow','Shadow','acme')")
                .execute(store.pool())
                .await?;
            assert!(matches!(read().await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store.child_diff("run", 1, Some(&owner)).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.edit_snapshot("run", 1, Some(&owner)).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.read_run_models("run", &reader).await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn task_run_rejects_stale_previews_and_replays_after_rebinding() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        let input = CreateTaskInput {
            owner: "acme",
            repository: "api",
            title: "Test version",
            description: "",
            mode: "group",
            merge_policy: "agent_plus_human",
            max_rework: 0,
        };
        let key = "1234567890abcdef1234567890abcdef";
        let mut preview = TaskPreview {
            role_harnesses: None,
            coder_choice: None,
            issue: None,
            repository_id: "repo".into(),
            default_branch: "main".into(),
            models: store
                .set_repository_models("acme", "api", "model", None, "admin")
                .await?,
            tester_harness: Some("jewel-native@1".into()),
        };
        assert!(matches!(
            store.create_task_run(None, key, &input, &preview).await,
            Err(StoreError::InvalidValue(_))
        ));
        let bindings = store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        assert!(matches!(
            store.create_task_run(None, key, &input, &preview).await,
            Err(StoreError::Conflict)
        ));
        preview.models = bindings;
        preview.default_branch = "moved".into();
        assert!(matches!(
            store.create_task_run(None, key, &input, &preview).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.tasks().await?.len(), 1);
        assert!(store.runs().await?.is_empty());
        preview.default_branch = "main".into();
        let (a, b) = tokio::join!(
            store.create_task_run(None, key, &input, &preview),
            store.create_task_run(None, key, &input, &preview)
        );
        let run = a?;
        assert_eq!(run, b?);
        store
            .set_repository_models("acme", "api", "critic", None, "admin")
            .await?;
        assert_eq!(
            run,
            store.create_task_run(None, key, &input, &preview).await?
        );
        assert_eq!(store.task_for_run(&run.id).await?.max_rework, 0);
        assert_eq!(store.run_children(&run.id).await?.len(), 2);
        assert_eq!(store.run_events(&run.id).await?.len(), 2);
        assert_eq!(
            store.run_models(&run.id).await?[2].harness,
            "jewel-native@1"
        );
        assert!(matches!(
            store
                .create_task_run(
                    None,
                    key,
                    &CreateTaskInput {
                        max_rework: 1,
                        ..input.clone()
                    },
                    &preview
                )
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            with_request_actor(
                "another".into(),
                store.create_task_run(None, key, &input, &preview)
            )
            .await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.tasks().await?.len(), 2);
        assert_eq!(store.runs().await?.len(), 1);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn handoffs_survive_repeated_interruptions_and_only_publish_once(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        let session = trigger_admin(&store).await?;
        let actor = String::from("admin");
        let reader = with_request_actor(actor.clone(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        store
            .set_repository_models("acme", "api", "model", None, &actor)
            .await?;
        store.create_run("live", "task").await?;
        store.enqueue_agent("live", &actor).await?;
        for (lease, base, revision) in [("one", "start", "human1"), ("two", "human1", "human2")] {
            let claim = store.claim_agent().await?.unwrap();
            let preview = store.takeover_preview("live").await?.unwrap();
            with_request_actor(
                actor.clone(),
                store.acquire_checked_takeover(lease, "live", "admin", 60, Some(&preview)),
            )
            .await?;
            let input = || WorkspaceReturn {
                lease,
                holder: "admin",
                note: "keep",
                base,
                revision,
                summary: "file +1 -1",
            };
            let other = store.issue_password_session(&actor, "unused").await?;
            let queued =
                with_request_actor(actor.clone(), async { ReplayReader::capture(Some(&other)) })
                    .await?;
            store
                .check_workspace("live", lease, &claim.attempt, &queued)
                .await?;
            assert_eq!(
                with_request_actor(actor.clone(), store.takeover_detail("live", Some(&other)))
                    .await?
                    .1
                    .as_ref(),
                Some(&claim.attempt)
            );
            store.revoke_session(&other).await?;
            assert!(matches!(
                store
                    .check_workspace("live", lease, &claim.attempt, &queued)
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                with_request_actor(
                    actor.clone(),
                    store.return_workspace(&claim, &queued, input(), |_, _| panic!("expired pin"))
                )
                .await,
                Err(StoreError::Forbidden)
            ));
            store
                .check_workspace("live", lease, &claim.attempt, &reader)
                .await?;
            assert!(with_request_actor(
                "other".into(),
                store.return_workspace(&claim, &reader, input(), |_, _| panic!())
            )
            .await
            .is_err());
            assert!(with_request_actor(
                actor.clone(),
                store.return_workspace(&claim, &reader, input(), |_, _| Err(StoreError::Conflict))
            )
            .await
            .is_err());
            assert_eq!(store.run_takeover("live").await?.unwrap().status, "active");
            let result = with_request_actor(
                actor.clone(),
                store.return_workspace(&claim, &reader, input(), |branch, original| {
                    assert_eq!((branch, original), ("main", "start"));
                    Ok(())
                }),
            )
            .await?;
            assert_eq!(result.commit_id.as_deref(), Some(revision));
            assert_eq!(result.workspace_attempt.as_ref(), Some(&claim.attempt));
            store.check_handoff_receipt(&claim, &reader, lease).await?;
            assert!(matches!(
                store.check_handoff_receipt(&claim, &queued, lease).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.check_handoff_receipt(&claim, &reader, "other").await,
                Err(StoreError::Conflict)
            ));
            assert_eq!(store.run_takeover("live").await?.unwrap(), result);
            assert!(with_request_actor(
                actor.clone(),
                store.return_workspace(&claim, &reader, input(), |_, _| panic!())
            )
            .await
            .is_err());
            assert!(store.claim_agent().await?.is_none());
            assert!(store.agent_event(&claim, "late").await.is_err());
            store.fail_agent(&claim, "detached").await?;
            assert_eq!(
                store.pending_handoff("live").await?.unwrap().revision,
                revision
            );
        }
        let claim = store.claim_agent().await?.unwrap();
        assert!(store
            .prepare_publication(&claim, "human1", None, "wrong", "checkpoint", 0)
            .await
            .is_err());
        store
            .prepare_publication(&claim, "human2", None, "final", "checkpoint", 0)
            .await?;
        assert!(
            store
                .resolve_publication(&claim.attempt, true, |_| Ok(true))
                .await?
        );
        assert!(
            !store
                .resolve_publication(&claim.attempt, true, |_| panic!())
                .await?
        );
        assert!(store.pending_handoff("live").await?.is_none());
        assert_eq!(
            store
                .run_takeover("live")
                .await?
                .unwrap()
                .commit_id
                .as_deref(),
            Some("human2")
        );
        assert!(store
            .run_takeover("live")
            .await?
            .unwrap()
            .workspace_attempt
            .is_some());
        let run = store.run("live").await?;
        assert_eq!((run.state.as_str(), run.rework_count), ("Reviewing", 0));
        assert_eq!(store.pull_requests().await?.len(), 1);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn delegated_claims_require_live_grants_and_personal_ownership() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "a", 3).await;
        ready_worker(&store, "b", 3).await;
        ready_worker(&store, "target", 1).await;
        sqlx::query("UPDATE servers SET role='deploy' WHERE id='target'")
            .execute(store.pool())
            .await?;
        for name in ["admin", "acme", "other"] {
            store
                .create_user(
                    name,
                    &CreateUserInput {
                        username: name,
                        display_name: name,
                        kind: "human",
                    },
                )
                .await?;
            sqlx::query("INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES(?,'unused',0)").bind(name).execute(store.pool()).await?;
        }
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        let session = store.issue_password_session("admin", "unused").await?;
        let assign = async |store: &Store, id: &str, grant: &ServerGrant| {
            with_request_actor(
                "admin".into(),
                store.set_server_grant(id, &session, grant, None),
            )
            .await
        };
        let member_session = store.issue_password_session("acme", "unused").await?;
        let servers = async |store: &Store| {
            with_request_actor("acme".into(), async {
                store
                    .dashboard(Some(&member_session))
                    .await?
                    .servers()
                    .await
            })
            .await
        };
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        store.create_run("run", "task").await?;
        let none = ServerGrant {
            user_id: "acme".into(),
            ..Default::default()
        };
        let use_b = ServerGrant {
            can_use: true,
            ..none.clone()
        };
        let deploy = ServerGrant {
            deploy: true,
            ..none.clone()
        };
        assert!(servers(&store).await?.is_empty());
        assert!(assign(&store, "target", &use_b).await.is_err());
        assign(&store, "b", &use_b).await?;
        assign(&store, "target", &deploy).await?;
        assign(
            &store,
            "target",
            &ServerGrant {
                user_id: "other".into(),
                ..deploy.clone()
            },
        )
        .await?;
        assert!(matches!(
            store
                .bind_release_for("run", "target", "digest", "other", true, false)
                .await,
            Err(StoreError::Forbidden)
        ));
        store
            .bind_release_for("run", "target", "digest", "acme", true, false)
            .await?;
        assign(&store, "target", &none).await?;
        assert!(matches!(
            store.release("run").await,
            Err(StoreError::NotFound)
        ));
        let job = CreateJobInput {
            skipped: false,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
            run_id: "run",
            workflow_name: "CI",
            job_key: "build",
            needs: "[]",
            matrix: "{}",
            commands: r#"[["echo","ok"]]"#,
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            trust_level: "presubmit",
            runner_server_id: Some("a"),
            max_attempts: 2,
        };
        assert!(matches!(
            store.create_job_for("bad", &job, Some("acme")).await,
            Err(StoreError::Forbidden)
        ));
        let reader = with_request_actor("acme".into(), async {
            assert!(matches!(
                ReplayReader::capture(None),
                Err(StoreError::Forbidden)
            ));
            ReplayReader::capture(Some(&member_session))
        })
        .await?;
        let direct = WorkflowSource::Direct {
            session: Some(&member_session),
        };
        let graph = [(
            "job",
            CreateJobInput {
                runner_server_id: None,
                ..job
            },
        )];
        with_request_actor("acme".into(), async {
            assert!(matches!(
                store.enqueue_workflow(&graph, None, direct).await,
                Err(StoreError::Forbidden)
            ));
            store.enqueue_workflow(&graph, Some("acme"), direct).await?;
            let full = store.visible_jobs("run", Some(&member_session)).await?;
            assert_eq!(full.items[0].id, "job");
            let page = store
                .job_history("run", Some(&member_session), &JobQuery::default())
                .await?;
            assert_eq!(page.counts["presubmit"], 1);
            Ok::<_, StoreError>(())
        })
        .await?;
        store.enqueue_agent_for("run", "acme", true).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert!(
            servers(&store).await?[0]
                .permissions
                .as_ref()
                .unwrap()
                .can_use
        );
        assert_eq!(store.queued_jobs(1).await?.len(), 1);
        assert!(store.job_log_page("job", -1, 16, &reader).await?.is_empty());
        assert!(store.job_artifacts("job", &reader).await?.is_empty());
        assign(&store, "b", &none).await?;
        assert!(matches!(
            store.job_artifacts("job", &reader).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.job_log_page("job", -1, 16, &reader).await,
            Err(StoreError::Forbidden)
        ));
        assert!(!store
            .run_event_page("run", -1, 16, &reader)
            .await?
            .is_empty());
        assert!(store.queued_jobs(1).await?.is_empty());
        assert!(store.claim_job("job").await.is_err());
        assert!(matches!(
            store.claim_manual_job("job", Some(0), &reader).await,
            Err(StoreError::Forbidden)
        ));
        assert!(store.claim_agent().await?.is_none());
        assert!(store.check_job_owner("job", "acme").await.is_err());
        with_request_actor("acme".into(), async {
            assert!(store
                .visible_jobs("run", Some(&member_session))
                .await?
                .items
                .is_empty());
            let q = JobQuery {
                focus: Some("job".into()),
                ..Default::default()
            };
            let page = store.job_history("run", Some(&member_session), &q).await?;
            assert!(page.items.is_empty() && page.counts.is_empty() && page.missing);
            assert!(matches!(
                store.enqueue_workflow(&graph, Some("acme"), direct).await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        assert!(matches!(
            with_request_actor(
                "acme".into(),
                store.control_job("job", JobAction::Cancel, 0, Some(&member_session))
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            with_request_actor(
                "acme".into(),
                store.job_detail("job", Some(&member_session))
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        assign(&store, "b", &use_b).await?;
        assert_eq!(
            with_request_actor(
                "acme".into(),
                store.job_detail("job", Some(&member_session))
            )
            .await?
            .id,
            "job"
        );
        assert_eq!(
            store
                .claim_manual_job("job", Some(store.job("job").await?.state_version), &reader)
                .await?
                .runner_server_id
                .as_deref(),
            Some("b")
        );
        let claim = store.claim_agent().await?.unwrap();
        assert_eq!(claim.worker, "b");
        store.agent_heartbeat(&claim).await?;
        assert!(store.job_attempt_active("job", 1).await?);
        let token = store.issue_job_git_token("job", 1, 60).await?;
        assert!(store.job_git_token_allows(&token, "acme", "api").await?);
        let mut guide = Guidance {
            attempt: claim.attempt.clone(),
            role: "tester".into(),
            request_id: uuid::Uuid::now_v7().to_string(),
            text: "Check the boundary".into(),
        };
        assert!(store.guide_agent("run", &reader, &guide).await.is_err());
        guide.role = "coder".into();
        store.guide_agent("run", &reader, &guide).await?;
        assign(&store, "b", &none).await?;
        guide.request_id = uuid::Uuid::now_v7().to_string();
        assert!(store.guide_agent("run", &reader, &guide).await.is_err());
        assert!(store
            .model_guidance("run", &claim.attempt, "coder")
            .await?
            .is_empty());
        assert!(store.agent_heartbeat(&claim).await.is_err());
        assert!(!store.job_attempt_active("job", 1).await?);
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        assign(&store, "b", &use_b).await?;
        assert_eq!(store.run("run").await?.state, "NeedsHuman");
        assert!(store
            .prepare_publication(&claim, "base", None, "revision", "snapshot", 0)
            .await
            .is_err());
        assert_eq!(store.job("job").await?.state, "cancelled");
        store.retry_job("job").await?;
        assert_eq!(store.claim_job("job").await?.attempts, 2);
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        assert!(!store.job_attempt_active("job", 1).await?);
        assert!(store.job_attempt_active("job", 2).await?);
        sqlx::query("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'unavailable'); END").execute(store.pool()).await?;
        assert!(assign(&store, "b", &none).await.is_err());
        assert_eq!(store.server_grant("b", "acme").await?, use_b);
        assert!(store.job_attempt_active("job", 2).await?);
        sqlx::query("DROP TRIGGER fail_audit")
            .execute(store.pool())
            .await?;
        store.fail_agent(&claim, "drained").await?;
        store.create_run("damaged", "task").await?;
        store.enqueue_agent_for("damaged", "acme", true).await?;
        let damaged = store.claim_agent().await?.unwrap();
        sqlx::query("UPDATE runs SET state=CAST('Working' AS BLOB) WHERE id='damaged'")
            .execute(store.pool())
            .await?;
        assign(&store, "b", &none).await?;
        assert!(!store.job_attempt_active("job", 2).await?);
        assign(&store, "b", &use_b).await?;
        sqlx::query("UPDATE runs SET state='Working' WHERE id='damaged'")
            .execute(store.pool())
            .await?;
        assert!(store.agent_heartbeat(&damaged).await.is_err());
        assert!(
            !store
                .run_allows_control(&store.run("damaged").await?)
                .await?
        );
        assert!(store
            .acquire_run_takeover("race", "damaged", "acme", 60)
            .await
            .is_err());
        store.fail_agent(&damaged, "drained").await?;
        store.recover_agents().await?;
        assert_eq!(store.run("damaged").await?.state, "NeedsHuman");
        store.create_run("pending", "task").await?;
        store.enqueue_agent_for("pending", "acme", true).await?;
        let next = store.claim_agent().await?.unwrap();
        store
            .prepare_publication(&next, "base", None, "revision", "checkpoint", 0)
            .await?;
        assign(&store, "b", &none).await?;
        assign(&store, "b", &use_b).await?;
        assert_eq!(
            store.pending_publications(false).await?,
            [next.attempt.as_str()]
        );
        assert!(store
            .resolve_publication(&next.attempt, false, |_| panic!("revoked publisher"))
            .await
            .is_err());
        assert!(
            !store
                .resolve_publication(&next.attempt, true, |_| Ok(false))
                .await?
        );
        assert_eq!(store.run("pending").await?.state, "NeedsHuman");
        store.create_run("live", "task").await?;
        store.enqueue_agent_for("live", "acme", true).await?;
        let live = store.claim_agent().await?.unwrap();
        let preview = store.takeover_preview("live").await?.unwrap();
        with_request_actor(
            "acme".into(),
            store.acquire_checked_takeover("held", "live", "acme", 60, Some(&preview)),
        )
        .await?;
        assert!(store.agent_heartbeat(&live).await.is_err());
        assert_eq!(
            store.retain_workspace(&live).await?.as_deref(),
            Some("held")
        );
        assert_eq!(
            store
                .workspace_attempt("live", "held", "acme")
                .await?
                .as_ref(),
            Some(&live.attempt)
        );
        assert!(store
            .workspace_attempt("live", "held", "other")
            .await?
            .is_none());
        assert!(store
            .workspace_attempt("live", "stale", "acme")
            .await?
            .is_none());
        let event = serde_json::json!({"kind":"workspace.ready","attempt":live.attempt,"takeover_id":"held"});
        store.workspace_event(&live, "held", None, &event).await?;
        assign(&store, "b", &none).await?;
        assign(&store, "b", &use_b).await?;
        assert!(store.retain_workspace(&live).await?.is_none());
        assert!(store
            .workspace_event(&live, "held", None, &event)
            .await
            .is_err());
        with_request_actor(
            "admin".into(),
            store.force_release_takeover("live", "held", "changed worker rights", &session),
        )
        .await?;
        let paused = store.takeover_preview("live").await?.unwrap();
        with_request_actor(
            "acme".into(),
            store.acquire_checked_takeover("new", "live", "acme", 60, Some(&paused)),
        )
        .await?;
        assert!(store.retain_workspace(&live).await?.is_none());
        store.fail_agent(&live, "closed").await?;
        let second = store.issue_password_session("acme", "unused").await?;
        let other = with_request_actor("acme".into(), async {
            ReplayReader::capture(Some(&second))
        })
        .await?;
        store.revoke_session(&member_session).await?;
        assert!(matches!(
            store.run_event_page("run", -1, 16, &reader).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.job_log_page("job", -1, 16, &reader).await,
            Err(StoreError::Forbidden)
        ));
        store.run_event_page("run", -1, 16, &other).await?;
        store.job_log_page("job", -1, 16, &other).await?;
        let elevated = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        store.run_event_page("run", -1, 16, &elevated).await?;
        store.job_log_page("job", -1, 16, &elevated).await?;
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.run_event_page("run", -1, 16, &elevated).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.job_log_page("job", -1, 16, &elevated).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES('shadow','Shadow','acme')")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.run_event_page("run", -1, 16, &other).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.job_artifacts("job", &other).await,
            Err(StoreError::Forbidden)
        ));
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn merge_pool_rechecks_the_queue_job_and_base_at_publication() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        let admin = String::from("admin");
        let session = trigger_admin(&store).await?;
        let expired = store.issue_password_session(&admin, "unused").await?;
        sqlx::query("UPDATE tasks SET merge_policy='auto' WHERE id='task'")
            .execute(store.pool())
            .await?;
        store
            .set_repository_models("acme", "api", "model", Some("critic"), &admin)
            .await?;
        let check = vec!["python3".into(), "test.py".into()];
        let verdict = serde_json::json!({"verdict":"approve","findings":[],"confidence":0.95});
        let mut prs = Vec::new();
        for id in ["one", "two"] {
            store.create_run(id, "task").await?;
            assert!(store.enqueue_agent(id, &admin).await.is_err());
            with_request_actor(admin.clone(), async {
                if id == "one" {
                    let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
                    sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                        .bind(hash_token(&expired))
                        .execute(&mut *lock)
                        .await?;
                    let confirmation = store.confirm_auto_merge(id, &expired, &check, false);
                    tokio::pin!(confirmation);
                    assert!(tokio::time::timeout(
                        std::time::Duration::from_millis(50),
                        &mut confirmation
                    )
                    .await
                    .is_err());
                    lock.commit().await?;
                    assert!(matches!(confirmation.await, Err(StoreError::Forbidden)));
                    sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                        .execute(store.pool())
                        .await?;
                    assert!(matches!(
                        store.confirm_auto_merge(id, &session, &check, false).await,
                        Err(StoreError::Forbidden)
                    ));
                    sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
                        .execute(store.pool())
                        .await?;
                }
                assert!(store
                    .auto_merge_configuration(id, &session)
                    .await?
                    .is_none());
                let cfg = store
                    .confirm_auto_merge(id, &session, &check, false)
                    .await?;
                assert_eq!(cfg.command, check);
                assert!(matches!(
                    store.auto_merge_configuration(id, &expired).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store
                        .confirm_auto_merge(id, &session, &["true".into()], false)
                        .await,
                    Err(StoreError::InvalidTransition(_))
                ));
                Ok::<_, StoreError>(())
            })
            .await?;
            store.enqueue_agent(id, &admin).await?;
            let agent = store.claim_agent().await?.unwrap();
            publish_fixture(&store, &agent, id, "snapshot").await?;
            let claim = store.claim_review().await?.unwrap();
            store
                .finish_review(&claim, "base", &verdict, || true)
                .await?;
            prs.push(claim.pr_id);
        }
        sqlx::query("UPDATE runs SET state='bad' WHERE id='one'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            with_request_actor(
                admin.clone(),
                store.merge_pool_status(&prs[0], Some(&session))
            )
            .await,
            Err(StoreError::CorruptRunState)
        ));
        assert_eq!(store.merge_candidate(&prs[1]).await?.position, Some(1));
        sqlx::query("UPDATE runs SET state='Reviewing' WHERE id='one'")
            .execute(store.pool())
            .await?;
        let first = with_request_actor(admin.clone(), async {
            assert!(matches!(
                store.merge_pool_status(&prs[0], Some(&expired)).await,
                Err(StoreError::Forbidden)
            ));
            let status = store.merge_pool_status(&prs[0], Some(&session)).await?;
            assert_eq!(status.run_id.as_deref(), Some("one"));
            assert_eq!(status.held, Some(false));
            assert_eq!(status.state.as_deref(), Some("Reviewing"));
            assert!(!serde_json::to_string(&status).unwrap().contains("command"));
            Ok::<_, StoreError>(status.candidate.unwrap())
        })
        .await?;
        let second = store.merge_candidate(&prs[1]).await?;
        assert_eq!(second.position, Some(2));
        assert!(store.schedule_presubmit(&second, "tree2").await.is_err());
        let (a, b) = tokio::join!(
            store.schedule_presubmit(&first, "tree1"),
            store.schedule_presubmit(&first, "tree1")
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let job = store.merge_candidate(&prs[0]).await?.job_id.unwrap();
        assert_manual_denied(&store, &job).await?;
        store.claim_job(&job).await?;
        store.finish_job_attempt(&job, 1, true, None).await?;
        for command in ["/hold", "/retest", "/unhold"] {
            store
                .create_review(
                    command,
                    &CreateReviewInput {
                        pull_request_id: &prs[0],
                        reviewer_id: &admin,
                        source_oid: "one",
                        target_oid: "base",
                        decision: "comment",
                        body: command,
                    },
                )
                .await?;
            assert!(store
                .merge_checked(
                    &prs[0],
                    "one",
                    "base",
                    Some("tree1"),
                    &empty_paths(),
                    || panic!("held or obsolete job")
                )
                .await
                .is_err());
            if command == "/hold" {
                assert_eq!(store.merge_candidates().await?[0].run_id, "two");
            }
        }
        store.schedule_presubmit(&first, "tree1").await?;
        let retry = store.merge_candidate(&prs[0]).await?.job_id.unwrap();
        assert_ne!(job, retry);
        store.claim_job(&retry).await?;
        store.finish_job_attempt(&retry, 1, true, None).await?;
        assert!(store
            .merge_checked(
                &prs[0],
                "one",
                "base",
                Some("wrong"),
                &empty_paths(),
                || panic!("wrong tree")
            )
            .await
            .is_err());
        let evidence = MergePaths {
            paths: vec!["src/a.py".into()],
            target_rules: "src/ @admin".into(),
            ..empty_paths()
        };
        assert!(matches!(
            store
                .merge_checked(&prs[0], "one", "base", Some("tree1"), &evidence, || panic!(
                    "agent approval is insufficient"
                ))
                .await,
            Err(StoreError::PathApprovalRequired)
        ));
        assert!(store.merge_candidate(&prs[0]).await?.awaiting_signatures);
        // Simulate a pre-inbox database with an existing successful check parked
        // for signatures. Only the first upgrade may wake this candidate.
        sqlx::raw_sql("DROP TRIGGER notify_run; DROP TRIGGER notify_job;
            DROP TRIGGER notify_deployment; DROP TRIGGER notify_new_pull;
            DROP TRIGGER notify_pull; DROP TRIGGER notify_signature; DROP TRIGGER retire_signature;
            DROP TABLE notification_teams; DROP TABLE notification_signers; DROP TABLE notification_reads; DROP TABLE notification_items;")
            .execute(store.pool()).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let candidate = store.merge_candidates().await?.remove(0);
        assert_eq!(candidate.job_id.as_ref(), Some(&retry));
        assert!(!candidate.awaiting_signatures);
        assert!(matches!(
            store
                .merge_checked(&prs[0], "one", "base", Some("tree1"), &evidence, || panic!(
                    "migration must not waive approval"
                ))
                .await,
            Err(StoreError::PathApprovalRequired)
        ));
        let inbox = store.notifications(&admin, 1, 10, false).await?;
        assert_eq!(inbox.total, 1);
        assert_eq!(inbox.items[0].kind, "signature");
        assert_eq!(inbox.items[0].resource, prs[0]);
        assert_eq!(
            store
                .read_notifications(&admin, &[inbox.items[0].id.clone()])
                .await?,
            1
        );
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.notifications(&admin, 1, 10, true).await?.unread, 0);
        assert_eq!(
            store.notifications(&admin, 1, 10, false).await?.items[0].id,
            inbox.items[0].id
        );
        assert_eq!(store.merge_candidates().await?[0].run_id, "two");
        store
            .create_review(
                "signature",
                &CreateReviewInput {
                    pull_request_id: &prs[0],
                    reviewer_id: &admin,
                    source_oid: "one",
                    target_oid: "base",
                    decision: "approve",
                    body: "",
                },
            )
            .await?;
        assert_eq!(store.merge_candidates().await?[0].run_id, "one");
        assert_eq!(store.notifications(&admin, 1, 10, false).await?.total, 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM notification_reads")
                .fetch_one(store.pool())
                .await?,
            0
        );
        // Completing the personal review must not waive a matching team gate.
        sqlx::raw_sql("INSERT INTO organizations(id,slug,name) VALUES('o','acme','Acme');
            INSERT INTO users(id,username,display_name) VALUES('a','alice','Alice'),('b','bob','Bob');
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0),('b','unused',0);
            INSERT INTO organization_memberships VALUES('o','a','team_only'),('o','b','team_only');
            INSERT INTO organization_teams VALUES('dev','o','dev'),('docs','o','docs');
            INSERT INTO team_members VALUES('dev','a'),('docs','b');
            INSERT INTO team_grants VALUES('dev','repo','read'),('docs','repo','read');")
            .execute(store.pool()).await?;
        with_request_actor(
            admin.clone(),
            store.set_path_policy(
                "acme",
                "api",
                &session,
                0,
                "src/ @acme/dev\ndocs/ @acme/docs",
            ),
        )
        .await?;
        let park = || {
            store.merge_checked(&prs[0], "one", "base", Some("tree1"), &evidence, || {
                panic!("missing team approval")
            })
        };
        assert!(matches!(
            park().await,
            Err(StoreError::PathApprovalRequired)
        ));
        let inbox = store.notifications("a", 1, 10, false).await?;
        assert_eq!(inbox.total, 1);
        let item = &inbox.items[0];
        assert_eq!(item.kind, "team_signature");
        assert_eq!(item.resource, prs[0]);
        assert_eq!(item.title, "acme/api");
        assert!(item.run_id.is_none());
        assert_eq!(store.notifications("b", 1, 10, false).await?.total, 0);
        assert_eq!(
            store
                .read_notifications("b", std::slice::from_ref(&item.id))
                .await?,
            0
        );
        sqlx::query("DELETE FROM team_members WHERE team_id='dev'")
            .execute(store.pool())
            .await?;
        assert_eq!(store.notifications("a", 1, 10, false).await?.total, 0);
        assert_eq!(
            store
                .read_notifications("a", std::slice::from_ref(&item.id))
                .await?,
            0
        );
        sqlx::query("INSERT INTO team_members VALUES('dev','a')")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            park().await,
            Err(StoreError::PathApprovalRequired)
        ));
        let fresh = store.notifications("a", 1, 10, true).await?;
        assert_ne!(fresh.items[0].id, item.id);
        assert_eq!(
            store
                .read_notifications("a", std::slice::from_ref(&fresh.items[0].id))
                .await?,
            1
        );
        sqlx::query("DELETE FROM team_members WHERE team_id='docs'")
            .execute(store.pool())
            .await?;
        let retained = store.notifications("a", 1, 10, false).await?;
        assert_eq!(retained.items[0].id, fresh.items[0].id);
        assert_eq!(retained.unread, 0);
        let alice = store.issue_password_session("a", "unused").await?;
        let pr = store.pull_request(&prs[0]).await?;
        let (_, seen, _) = with_request_actor(
            "a".into(),
            store.team_approval(&pr, &alice, "one", "base", &evidence, None),
        )
        .await?;
        with_request_actor(
            "a".into(),
            store.team_approval(&pr, &alice, "one", "base", &evidence, Some((1, &seen))),
        )
        .await?;
        assert_eq!(store.notifications("a", 1, 10, false).await?.total, 0);
        store
            .merge_checked(&prs[0], "one", "base", Some("tree1"), &evidence, || {
                Ok("newbase".into())
            })
            .await?;
        assert!(store
            .transition_run("one", jewel_core::RunState::Cancelled, "too late")
            .await
            .is_err());
        assert!(store
            .acquire_run_takeover("merged-lock", "one", "admin", 60)
            .await
            .is_err());
        assert_eq!(store.run("one").await?.state, "Merged");
        let next = store.merge_candidates().await?.pop().unwrap();
        assert_eq!(next.run_id, "two");
        store.refresh_candidate(&next, "newbase").await?;
        assert!(store.merge_candidates().await?.is_empty());
        let review = store.claim_review().await?.unwrap();
        store
            .finish_review(&review, "newbase", &verdict, || true)
            .await?;
        let current = store.merge_candidate(&prs[1]).await?;
        assert_eq!(current.target_oid, "newbase");
        assert!(current.job_id.is_none());
        assert!(store.schedule_presubmit(&next, "tree2").await.is_err());
        store.schedule_presubmit(&current, "tree3").await?;
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn merged_checks_require_a_committed_merge_and_live_admin_subscription(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        let session = trigger_admin(&store).await?;
        let reader = issue_owner(&store).await;
        store.create_run("run", "task").await?;
        for delegated in [true, false] {
            assert!(matches!(
                with_request_actor(
                    "owner".into(),
                    store.dispatch_agent("run", &reader, delegated, false, true, None)
                )
                .await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(store.run("run").await?.state, "Created");
        }
        use workflow_values::{Approval, PostMerge, Reference, Write};
        let expired = store.issue_password_session("admin", "unused").await?;
        let master = MasterKey::generate();
        let input = Write {
            kind: "secret".into(),
            name: "TOKEN".into(),
            value: "测试值".into(),
            expected_revision: None,
        };
        let refs = [Reference {
            job: "test".into(),
            env: "KEY".into(),
            kind: input.kind.clone(),
            name: input.name.clone(),
        }];
        let granted = with_request_actor("admin".into(), async {
            store
                .write_workflow_value("instance", &session, &input, &master)
                .await?;
            let mut approval = Approval {
                branch: "main".into(),
                revision: "base".into(),
                path: "ci.yml".into(),
                bindings: store.preview_bindings("run", &expired, &refs).await?,
            };
            store.revoke_session(&expired).await?;
            assert!(matches!(
                store.preview_bindings("run", &expired, &refs).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .dispatch_agent(
                        "run",
                        &expired,
                        false,
                        false,
                        PostMerge::Trusted(&approval),
                        None
                    )
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(store.run("run").await?.state, "Created");
            let granted = store
                .write_workflow_value("repository:repo", &session, &input, &master)
                .await?;
            assert!(matches!(
                store
                    .dispatch_agent(
                        "run",
                        &session,
                        false,
                        false,
                        PostMerge::Trusted(&approval),
                        None
                    )
                    .await,
                Err(StoreError::InvalidTransition(_))
            ));
            assert_eq!(store.run("run").await?.state, "Created");
            approval.bindings = store.preview_bindings("run", &session, &refs).await?;
            assert_eq!(approval.bindings[0].revision, granted.revision);
            store
                .dispatch_agent(
                    "run",
                    &session,
                    false,
                    false,
                    PostMerge::Trusted(&approval),
                    None,
                )
                .await?;
            assert!(matches!(
                store
                    .revoke_workflow_grant("run", &expired, "main", "base", "ci.yml")
                    .await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(granted)
        })
        .await?;
        let claim = store.claim_agent().await?.unwrap();
        publish_fixture(&store, &claim, "source", "checkpoint").await?;
        let pr = store.pull_requests().await?.pop().unwrap().id;
        store
            .create_review(
                "approval",
                &CreateReviewInput {
                    pull_request_id: &pr,
                    reviewer_id: "admin",
                    decision: "approve",
                    source_oid: "source",
                    target_oid: "base",
                    body: "",
                },
            )
            .await?;
        let paths = empty_paths();
        let reserve = || {
            store.prepare_checked((&pr, 0, None), "source", "base", None, &paths, || {
                Ok(PreparedMerge {
                    method: Default::default(),
                    tree_oid: "tree".into(),
                    merge_oid: "merged".into(),
                })
            })
        };
        let aborted = reserve().await?;
        sqlx::query("UPDATE runs SET state='bad' WHERE id='run'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store
                .resolve_merge(&aborted, false, |_| panic!("invalid state"))
                .await,
            Err(StoreError::CorruptRunState)
        ));
        sqlx::query("UPDATE runs SET state='Reviewing' WHERE id='run'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store
                .resolve_merge(&aborted, false, |_| panic!("stale approval"))
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(!store.resolve_merge(&aborted, true, |_| Ok(false)).await?);
        let attempt = reserve().await?;
        sqlx::query("CREATE TRIGGER interrupt_merge BEFORE UPDATE OF due ON merge_check_subscriptions BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(store
            .resolve_merge(&attempt, false, |_| Ok(true))
            .await
            .is_err());
        assert!(store.pending_checks().await?.is_empty());
        assert!(store.merged_revisions(&pr).await?.is_none());
        sqlx::query("DROP TRIGGER interrupt_merge")
            .execute(store.pool())
            .await?;
        assert!(store.resolve_merge(&attempt, true, |_| Ok(true)).await?);
        assert!(
            !store
                .resolve_merge(&attempt, true, |_| panic!("already committed"))
                .await?
        );
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let events = store.pending_checks().await?;
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.attempt, attempt);
        assert_eq!(event.merge_oid.as_deref(), Some("merged"));
        assert_eq!(event.actor, "admin");
        let mut check = CheckSource {
            pr_id: pr.clone(),
            edit_revision: 0,
            source_oid: "source".into(),
            target_oid: "base".into(),
            path: "ci.yml".into(),
            batch: "batch".into(),
            publication: None,
            merge: Some(MergeCheck {
                attempt,
                oid: "other".into(),
                workflow_changed: false,
            }),
        };
        let post = (
            "post",
            CreateJobInput {
                run_id: "run",
                workflow_name: "ci.yml",
                job_key: "batch:test",
                trust_level: "postsubmit",
                commands: r#"[["true"]]"#,
                needs: "[]",
                matrix: "{}",
                env: "{}",
                step_env: "[]",
                required_labels: "[]",
                runner_server_id: None,
                skipped: false,
                max_attempts: 3,
                timeout_minutes: 30,
                workflow_timeout_minutes: 360,
            },
        );
        let jobs = [
            post.clone(),
            (
                "ordinary",
                CreateJobInput {
                    job_key: "batch:ordinary",
                    needs: r#"["batch:test"]"#,
                    ..post.1
                },
            ),
        ];
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.enqueue_jobs(&jobs, None, Some(&check))
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        check.merge.as_mut().unwrap().oid = "merged".into();
        sqlx::query("UPDATE merge_check_subscriptions SET actor='owner' WHERE run_id='run'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.enqueue_jobs(&jobs, None, Some(&check))
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("UPDATE merge_check_subscriptions SET actor='admin' WHERE run_id='run'")
            .execute(store.pool())
            .await?;
        let enqueue = || {
            with_request_actor(
                "admin".into(),
                store.enqueue_jobs(&jobs, None, Some(&check)),
            )
        };
        enqueue().await?;
        let replay = [(
            "second",
            CreateJobInput {
                job_key: "batch:renamed",
                ..jobs[0].1.clone()
            },
        )];
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.enqueue_jobs(&replay, None, Some(&check))
            )
            .await,
            Err(StoreError::Conflict)
        ));
        assert_manual_denied(&store, "post").await?;
        assert_eq!(
            store.jobs_for_run("run").await?[0].merge_oid.as_deref(),
            Some("merged")
        );
        assert!(store
            .workflow_checks(
                &store.pull_request(&pr).await?,
                "source",
                "base",
                None,
                false
            )
            .await?
            .items
            .is_empty());
        store.finish_check_event(event, "unavailable").await?;
        store.finish_check_event(event, "matched").await?;
        sqlx::query(
            "UPDATE merge_check_subscriptions SET due=CURRENT_TIMESTAMP WHERE due IS NOT NULL",
        )
        .execute(store.pool())
        .await?;
        let retry = store.pending_checks().await?.pop().unwrap();
        assert_eq!(retry.failures, 1);
        store.finish_check_event(&retry, "matched").await?;
        store.finish_check_event(&retry, "unavailable").await?;
        assert!(matches!(enqueue().await, Err(StoreError::Forbidden)));
        assert!(store.pending_checks().await?.is_empty());
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log WHERE event->>'$.trigger'='jewel.merged' AND event->>'$.actor'='admin'").fetch_one(store.pool()).await?,2);
        // A standard worker is available but cannot claim this job. Neither can
        // a dedicated node with an old probe or a changed host identity.
        assert!(store.queued_jobs(10).await?.is_empty());
        assert!(matches!(
            store.claim_job("post").await,
            Err(StoreError::Conflict)
        ));
        let node = CreateServerInput {
            name: "trusted",
            host: "separate",
            port: 22,
            user: "jewel",
            role: "trusted",
            region: "test",
            host_key_confirmed: true,
            host_key_fingerprint: "SHA256:dedicated",
            labels: "[]",
            capacity: 1,
        };
        with_request_actor(
            "admin".into(),
            store.register_server("trusted", &node, Some((b"key", "admin"))),
        )
        .await?;
        isolated_worker(&store, "trusted").await;
        assert!(store.queued_jobs(10).await?.is_empty());
        sqlx::raw_sql("UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.job_env_pipe',1) WHERE server_id='trusted';
            UPDATE trusted_workers SET fingerprint='changed';").execute(store.pool()).await?;
        assert!(store.queued_jobs(10).await?.is_empty());
        sqlx::query("UPDATE trusted_workers SET fingerprint='SHA256:dedicated'")
            .execute(store.pool())
            .await?;
        assert_eq!(
            store.claim_job("post").await?.runner_server_id.as_deref(),
            Some("trusted")
        );
        assert!(store.trusted_attempt("post", 1, "trusted").await?);
        assert!(store
            .open_job_values("post", 1, "worker", &master)
            .await
            .is_err());
        assert!(store
            .open_job_values("post", 1, "trusted", &MasterKey::generate())
            .await
            .is_err());
        assert_eq!(
            store.open_job_values("post", 1, "trusted", &master).await?["KEY"],
            input.value
        );
        store
            .finish_job_attempt("post", 1, false, Some("retry"))
            .await?;
        assert_eq!(store.claim_job("post").await?.attempts, 2);
        assert!(store
            .open_job_values("post", 1, "trusted", &master)
            .await
            .is_err());
        assert_eq!(
            store.open_job_values("post", 2, "trusted", &master).await?["KEY"],
            input.value
        );
        let token = store.issue_job_git_token("post", 2, 60).await?;
        assert!(store.job_git_token_allows(&token, "acme", "api").await?);
        // Exercise permanent loss of authority and rotation independently of
        // removal, and verify that the cancellation rolls back with the change.
        for mutation in ["UPDATE users SET is_superadmin=0 WHERE id='admin'; UPDATE users SET is_superadmin=1 WHERE id='admin';",
            "UPDATE workflow_values SET revision='rotated' WHERE scope='repository:repo';"] {
            let mut tx=store.pool.begin().await?;
            sqlx::raw_sql(mutation).execute(&mut *tx).await?;
            assert!(sqlx::query_scalar::<_,bool>("SELECT NOT EXISTS(SELECT 1 FROM live_workflow_grants) AND NOT EXISTS(SELECT 1 FROM job_tokens) AND EXISTS(SELECT 1 FROM jobs WHERE id='post' AND state='cancelled')").fetch_one(&mut *tx).await?);
            tx.rollback().await?;
        }
        sqlx::query("UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.job_env_pipe',0) WHERE server_id='trusted'")
            .execute(store.pool()).await?;
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        assert!(store
            .append_job_log("post", 2, "stdout", "late")
            .await
            .is_err());
        assert!(!store.job_attempt_active("post", 2).await?);
        assert!(store.heartbeat_job("post", 2).await.is_err());
        assert!(store
            .update_job_state("post", "succeeded", None)
            .await
            .is_err());
        assert!(store
            .open_job_values("post", 2, "trusted", &master)
            .await
            .is_err());
        let interrupted = store.finish_job_attempt("post", 2, true, None).await?;
        assert_eq!(interrupted.state, "failed");
        assert_eq!(
            interrupted.error.as_deref(),
            Some("trusted job interrupted")
        );
        sqlx::query("UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.job_env_pipe',1) WHERE server_id='trusted'")
            .execute(store.pool())
            .await?;
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        let retry = |version| {
            with_request_actor(
                "admin".into(),
                store.control_job(
                    "post",
                    JobAction::Retry { force: false },
                    version,
                    Some(&session),
                ),
            )
        };
        assert!(retry(interrupted.state_version - 1).await.is_err());
        store.cancel_job("ordinary").await?;
        assert!(matches!(
            store.preview_group_retry("ordinary", None).await,
            Err(StoreError::Forbidden)
        ));
        let group = with_request_actor(
            "admin".into(),
            store.preview_group_retry("ordinary", Some(&session)),
        )
        .await?;
        assert_eq!(group.targets.len(), 2);
        assert!(matches!(
            store
                .retry_group("ordinary", &group.expected, None, None)
                .await,
            Err(StoreError::Forbidden)
        ));
        retry(interrupted.state_version).await?;
        assert_eq!(store.claim_job("post").await?.attempts, 3);
        let token = store.issue_job_git_token("post", 3, 60).await?;
        with_request_actor(
            "admin".into(),
            store.remove_workflow_value(&granted.scope, &session, &granted.revision),
        )
        .await?;
        assert!(store
            .open_job_values("post", 3, "trusted", &master)
            .await
            .is_err());
        assert_eq!(store.expire_jobs().await?, 0);
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        assert_eq!(
            store.finish_job_attempt("post", 3, true, None).await?.state,
            "cancelled"
        );
        assert_eq!(store.job("post").await?.state, "cancelled");
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.preview_group_retry("ordinary", Some(&session))
            )
            .await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert_eq!(store.job("ordinary").await?.state, "cancelled");
        assert!(matches!(
            store.retry_job("post").await,
            Err(StoreError::Forbidden)
        ));
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn publication_recovery_fences_late_writes_and_hands_off_once() -> Result<(), StoreError>
    {
        use jewel_core::RunState;
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        let session = trigger_admin(&store).await?;
        for id in ["aborted", "interrupted"] {
            store.create_run(id, "task").await?;
            with_request_actor(
                "admin".into(),
                store.dispatch_agent(id, &session, false, true, false, None),
            )
            .await?;
            let claim = store.claim_agent().await?.unwrap();
            let native = || {
                store.reserve_publication(
                    &claim,
                    PublicationSnapshot {
                        base: "base",
                        previous: None,
                        revision: "first",
                        checkpoint: "snapshot",
                        redactions: 2,
                        target_oid: Some("base"),
                    },
                )
            };
            let reader = ReplayReader::capture(None)?;
            let task = store.checkpoint_task(&reader, id, true).await?;
            let checkpoint = CheckpointIntent {
                run_id: id.into(),
                repository_id: task.repository_id.clone(),
                business_commit: "base".into(),
                previous_commit: None,
                checkpoint: "separate".into(),
                redactions: 0,
            };
            let direct = || store.reserve_checkpoint(&reader, &task, &checkpoint);
            let pending = direct().await?;
            assert!(matches!(native().await, Err(StoreError::Conflict)));
            store.resolve_checkpoint(&pending, |_, _| Ok(false)).await?;
            native().await?;
            assert!(matches!(direct().await, Err(StoreError::RunChanged)));
            assert!(!store.run_allows_control(&store.run(id).await?).await?);
            assert!(store
                .transition_run(id, RunState::Cancelled, "late")
                .await
                .is_err());
            assert!(store
                .acquire_run_takeover("lease", id, "maintainer", 60)
                .await
                .is_err());
            assert!(store.agent_event(&claim, "late").await.is_err());
            let attempt = &claim.attempt;
            if id == "aborted" {
                sqlx::query("UPDATE runs SET state='bad' WHERE id=?")
                    .bind(id)
                    .execute(store.pool())
                    .await?;
                assert!(matches!(
                    store
                        .resolve_publication(attempt, false, |_| panic!("invalid state"))
                        .await,
                    Err(StoreError::CorruptRunState)
                ));
                assert!(matches!(
                    store
                        .resolve_publication(attempt, true, |_| Err(StoreError::Conflict))
                        .await,
                    Err(StoreError::Conflict)
                ));
                assert!(matches!(
                    store
                        .resolve_publication(attempt, true, |_| Ok(false))
                        .await,
                    Err(StoreError::CorruptRunState)
                ));
                assert!(store.pending_publications(false).await?.is_empty());
                assert_eq!(store.pending_publications(true).await?, [attempt.as_str()]);
                sqlx::query("UPDATE runs SET state='Working' WHERE id=?")
                    .bind(id)
                    .execute(store.pool())
                    .await?;
                assert!(matches!(
                    store
                        .resolve_publication(attempt, false, |_| panic!("revoked"))
                        .await,
                    Err(StoreError::Conflict)
                ));
                sqlx::query("UPDATE agent_dispatch SET expires=CURRENT_TIMESTAMP WHERE run_id=?")
                    .bind(id)
                    .execute(store.pool())
                    .await?;
                store.recover_agents().await?;
                assert!(store
                    .resolve_publication(attempt, false, |_| panic!("expired"))
                    .await
                    .is_err());
                assert!(
                    !store
                        .resolve_publication(attempt, true, |_| Ok(false))
                        .await?
                );
                assert!(store
                    .resolve_publication(attempt, false, |_| panic!("late publisher"))
                    .await
                    .is_err());
                assert_eq!(store.run(id).await?.state, "NeedsHuman");
                assert!(store.claim_review().await?.is_none());
                continue;
            }
            sqlx::query("CREATE TRIGGER interrupt_review BEFORE INSERT ON agent_reviews BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
            let published = std::cell::Cell::new(false);
            assert!(store
                .resolve_publication(attempt, false, |intent| {
                    assert_eq!(intent.revision, "first");
                    published.set(true);
                    Ok(true)
                })
                .await
                .is_err());
            assert!(published.get());
            assert!(store.pending_checks().await?.is_empty());
            store.fail_agent(&claim, "aborted").await?;
            assert_eq!(store.run(id).await?.state, "Working");
            assert_eq!(store.pending_publications(true).await?, [attempt.as_str()]);
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pull_requests")
                    .fetch_one(store.pool())
                    .await?,
                0
            );
            sqlx::query("DROP TRIGGER interrupt_review")
                .execute(store.pool())
                .await?;
        }
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let attempt = &store.pending_publications(true).await?[0];
        assert!(store
            .resolve_publication(attempt, true, |_| Err(StoreError::Conflict))
            .await
            .is_err());
        let (a, b) = tokio::try_join!(
            store.resolve_publication(attempt, true, |_| Ok(true)),
            store.resolve_publication(attempt, true, |_| Ok(true))
        )?;
        assert_ne!(a, b);
        let events = store.pending_checks().await?;
        assert_eq!(events.len(), 1);
        let original = &events[0];
        assert_eq!(&original.attempt, attempt);
        assert_eq!(original.source_oid, "first");
        assert_eq!(original.target_oid, "base");
        let review = store.claim_review().await?.unwrap();
        assert!(store.claim_review().await?.is_none());
        assert_eq!(
            store
                .pull_publication(&review.pr_id)
                .await?
                .unwrap()
                .source_oid,
            "first"
        );
        let verdict = serde_json::json!({"verdict":"request_changes","findings":[{"message":"missing tests"}],"confidence":0.9});
        store
            .finish_review(&review, "base", &verdict, || true)
            .await?;
        let retry = store.claim_agent().await?.unwrap();
        store
            .reserve_publication(
                &retry,
                PublicationSnapshot {
                    base: "first",
                    previous: Some("snapshot"),
                    revision: "second",
                    checkpoint: "snapshot2",
                    redactions: 0,
                    target_oid: Some("new-base"),
                },
            )
            .await?;
        assert!(
            store
                .resolve_publication(&retry.attempt, true, |intent| {
                    assert_eq!(intent.previous.as_deref(), Some("snapshot"));
                    Ok(true)
                })
                .await?
        );
        let next = store.claim_review().await?.unwrap();
        assert_eq!(review.pr_id, next.pr_id);
        assert_eq!(
            store
                .pull_publication(&next.pr_id)
                .await?
                .unwrap()
                .source_oid,
            "second"
        );
        assert!(store.pending_publications(true).await?.is_empty());
        store.finish_check_event(original, "stale").await?;
        let events = store.pending_checks().await?;
        assert_eq!(events.len(), 1);
        let current = &events[0];
        assert_eq!(current.attempt, retry.attempt);
        assert_eq!(current.source_oid, "second");
        assert_eq!(current.target_oid, "new-base");
        let mut check = CheckSource {
            pr_id: review.pr_id.clone(),
            edit_revision: 0,
            source_oid: current.source_oid.clone(),
            target_oid: current.target_oid.clone(),
            path: ".jewel/workflows/test.yml".into(),
            batch: "batch".into(),
            publication: Some(original.attempt.clone()),
            merge: None,
        };
        let jobs = [(
            "one",
            CreateJobInput {
                skipped: false,
                timeout_minutes: 30,
                workflow_timeout_minutes: 360,
                run_id: "interrupted",
                workflow_name: ".jewel/workflows/test.yml",
                job_key: "batch:test",
                needs: "[]",
                matrix: "{}",
                commands: r#"[["true"]]"#,
                env: "{}",
                step_env: "[]",
                required_labels: "[]",
                trust_level: "presubmit",
                runner_server_id: None,
                max_attempts: 1,
            },
        )];
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.enqueue_jobs(&jobs, None, Some(&check))
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        check.publication = Some(current.attempt.clone());
        assert!(matches!(
            store.enqueue_jobs(&jobs, None, Some(&check)).await,
            Err(StoreError::Forbidden)
        ));
        with_request_actor(
            "admin".into(),
            store.enqueue_jobs(&jobs, None, Some(&check)),
        )
        .await?;
        store.finish_check_event(current, "unavailable").await?;
        store.finish_check_event(current, "unavailable").await?;
        store.finish_check_event(current, "stale").await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT failures FROM pending_checks")
                .fetch_one(store.pool())
                .await?,
            1
        );
        let different = [(
            "two",
            CreateJobInput {
                job_key: "batch:renamed",
                ..jobs[0].1.clone()
            },
        )];
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.enqueue_jobs(&different, None, Some(&check))
            )
            .await,
            Err(StoreError::Conflict)
        ));
        sqlx::query("UPDATE pending_checks SET due=CURRENT_TIMESTAMP")
            .execute(store.pool())
            .await?;
        let retry_event = store.pending_checks().await?.pop().unwrap();
        store.finish_check_event(&retry_event, "matched").await?;
        store.finish_check_event(&retry_event, "matched").await?;
        assert!(store.pending_checks().await?.is_empty());
        assert_eq!(store.jobs_for_run("interrupted").await?.len(), 1);
        for kind in ["workflow.discovery", "workflow.requested"] {
            assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE event->>'$.event'=? AND event->>'$.actor'='admin'")
                .bind(kind).fetch_one(store.pool()).await?, 1);
        }
        assert_eq!(
            store
                .run_events("interrupted")
                .await?
                .iter()
                .filter(|e| e.state == "PrCreated")
                .count(),
            2
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_a_paused_review_frees_the_review_slot() -> Result<(), StoreError> {
        use jewel_core::RunState;
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        store.create_run("paused", "task").await?;
        store.enqueue_agent("paused", "admin").await?;
        let agent = store.claim_agent().await?.unwrap();
        publish_fixture(&store, &agent, "one", "snap").await?;
        let review = store.claim_review().await?.unwrap();
        store
            .transition_run("paused", RunState::Paused, "inspect")
            .await?;
        store
            .transition_run("paused", RunState::Cancelled, "close")
            .await?;
        store.fail_review(&review).await?;
        assert_eq!(store.run("paused").await?.state, "Cancelled");
        let phase: String = sqlx::query_scalar("SELECT phase FROM agent_reviews WHERE id=?")
            .bind(review.id)
            .fetch_one(store.pool())
            .await?;
        assert_eq!(phase, "obsolete");
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn expired_legacy_reviews_do_not_block_a_healthy_claim() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        for id in 0..9 {
            let run = id.to_string();
            store.create_run(&run, "task").await?;
            store.enqueue_agent(&run, "admin").await?;
            let agent = store.claim_agent().await?.unwrap();
            publish_fixture(&store, &agent, &run, "snap").await?;
            if id < 8 {
                store.claim_review().await?.unwrap();
            }
        }
        // Emulate an older database with expired claims and no invalidation trigger.
        sqlx::raw_sql(
            "DROP TRIGGER invalidate_reviewer;
            UPDATE runs SET state=CAST('Reviewing' AS BLOB) WHERE id!='8';
            UPDATE agent_reviews SET expires=CURRENT_TIMESTAMP WHERE phase='running';",
        )
        .execute(store.pool())
        .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let claim = store.claim_review().await?.unwrap();
        assert_eq!(claim.run_id, "8");
        sqlx::query("UPDATE runs SET state='Reviewing' WHERE id='0'")
            .execute(store.pool())
            .await?;
        assert!(store.claim_review().await?.is_none());
        assert_eq!(store.run("0").await?.state, "NeedsHuman");
        assert_eq!(store.run("8").await?.state, "Reviewing");
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn review_evidence_only_counts_checks_for_the_current_patch() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        store.create_run("run", "task").await?;
        store.enqueue_agent("run", "admin").await?;
        let agent = store.claim_agent().await?.unwrap();
        publish_fixture(&store, &agent, "one", "snap").await?;
        let claim = store.claim_review().await?.unwrap();
        sqlx::query("WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<1000)
            INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state)
            SELECT n,'run','ci',n||hex(zeroblob(256)),CASE WHEN n<=6 THEN 'presubmit' ELSE 'periodic' END,
            CASE WHEN n<=2 THEN 'failed' WHEN n=3 THEN 'queued' ELSE 'succeeded' END FROM ids")
            .execute(store.pool()).await?;
        assert!(store.review_check_counts(&claim, "base").await?.is_empty());
        sqlx::query("INSERT INTO workflow_checks(job_id,pr_id,source_oid,target_oid,path,instance)
            SELECT id,?,CASE WHEN id='4' THEN 'prior' ELSE 'one' END,
                CASE WHEN id='5' THEN 'old' ELSE 'base' END,'ci.yml',job_key FROM jobs WHERE id IN ('1','2','3','4','5')")
            .bind(&claim.pr_id).execute(store.pool()).await?;
        let counts = store.review_check_counts(&claim, "base").await?;
        assert_eq!(counts, [("failed".into(), 2), ("queued".into(), 1)].into());
        assert!(store.review_check_counts(&claim, "new").await?.is_empty());
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn reviewer_fences_stale_attempts_and_respects_rework_budget() -> Result<(), StoreError> {
        use jewel_core::RunState;
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        store.create_run("run", "task").await?;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        store.enqueue_agent("run", "admin").await?;
        let agent = store.claim_agent().await?.unwrap();
        publish_fixture(&store, &agent, "one", "snap1").await?;
        let (a, b) = tokio::try_join!(store.claim_review(), store.claim_review())?;
        assert_ne!(a.is_some(), b.is_some());
        let old = a.or(b).unwrap();
        assert_eq!(old.model_id, "critic");
        store
            .transition_run("run", RunState::Paused, "pause")
            .await?;
        assert!(store.claim_review().await?.is_none());
        store
            .transition_run("run", RunState::Queued, "resume")
            .await?;
        let first = store.claim_review().await?.unwrap();
        assert_ne!(first.attempt, old.attempt);
        let changes = serde_json::json!({"verdict":"request_changes","findings":[{"message":"missing tests"}],"confidence":0.9});
        assert!(store
            .finish_review(&old, "base", &changes, || panic!("stale attempt"))
            .await
            .is_err());
        store.fail_review(&old).await?;
        assert!(store
            .finish_review(&first, "base", &changes, || false)
            .await
            .is_err());
        assert!(store.reviews(&first.pr_id).await?.is_empty());
        store
            .finish_review(&first, "base", &changes, || true)
            .await?;
        assert_eq!(store.run("run").await?.state, "Rework");
        let retry = store.claim_agent().await?.unwrap();
        publish_fixture(&store, &retry, "two", "snap2").await?;
        let second = store.claim_review().await?.unwrap();
        assert_eq!(second.pr_id, first.pr_id);
        store
            .finish_review(&second, "base", &changes, || true)
            .await?;
        let run = store.run("run").await?;
        assert_eq!((run.state.as_str(), run.rework_count), ("NeedsHuman", 1));
        store
            .acquire_run_takeover("handoff", "run", "maintainer", 60)
            .await?;
        store
            .return_run_takeover("run", "handoff", "maintainer", "inspected", None, "")
            .await?;
        assert_eq!(store.run("run").await?.state, "NeedsHuman");
        store
            .transition_run("run", RunState::Paused, "inspect")
            .await?;
        assert!(!store.can_resume_run("run").await?);
        assert!(matches!(
            store
                .transition_run("run", RunState::Queued, "resume")
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert_eq!(store.run("run").await?.state, "Paused");
        store
            .transition_run("run", RunState::NeedsHuman, "inspected")
            .await?;
        assert!(store
            .transition_run("run", RunState::Queued, "retry")
            .await
            .is_err());
        store
            .transition_run("run", RunState::Cancelled, "close")
            .await?;
        assert_eq!(store.run("run").await?.state, "Cancelled");
        assert!(store.claim_agent().await?.is_none());
        assert!(store.claim_review().await?.is_none());
        assert_eq!(store.reviews(&first.pr_id).await?.len(), 2);
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn harness_health_tracks_pinned_attempts_and_resets_after_selection(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        sqlx::query("UPDATE tasks SET mode='group' WHERE id='task'")
            .execute(store.pool())
            .await?;
        sqlx::query("UPDATE servers SET capacity=2")
            .execute(store.pool())
            .await?;
        store
            .create_run_with_tester("g", "task", Some("jewel-native@1"))
            .await?;
        store.enqueue_agent("g", "admin").await?;
        let claim = store.claim_agent().await?.unwrap();
        let metric = |role: &str, harness: &str| {
            serde_json::json!({"kind":"harness.metrics","data":{"role":role,"harness":harness,"steps":10,"tool_parse_failures":2,"edit_failures":1,"loops":0}}).to_string()
        };
        assert!(store
            .agent_event(&claim, &metric("tester", "minimal@1"))
            .await
            .is_err());
        store
            .agent_event(&claim, &metric("tester", "jewel-native@1"))
            .await?;
        store
            .agent_event(&claim, &metric("planner", "minimal@1"))
            .await?;
        let reports = || store.harness_adaptation_reports("model", None);
        assert_eq!(reports().await?.health.steps, 10);
        assert_ne!(
            store.model_profile("model").await?.adaptation_status,
            "needs_retest"
        );
        store
            .agent_event(&claim, &metric("coder", "minimal@1"))
            .await?;
        assert!(store
            .agent_event(&claim, &metric("coder", "minimal@1"))
            .await
            .is_err());
        assert_eq!(reports().await?.health.tool_parse_failures, 4);
        assert_eq!(
            store.model_profile("model").await?.adaptation_status,
            "needs_retest"
        );
        let session = trigger_admin(&store).await?;
        with_request_actor(
            "admin".into(),
            store.override_harness("model", "jewel-native@1", &session, None),
        )
        .await?;
        assert_eq!(reports().await?.health.samples, 0);
        assert_eq!(store.model_usage("model", None).await?.harness.len(), 3);
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn guidance_fences_roles_attempts_and_inflight_responses() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = trigger_admin(&store).await?;
        let admin = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        sqlx::query("UPDATE tasks SET mode='group' WHERE id='task'")
            .execute(store.pool())
            .await?;
        store
            .create_run_with_tester("g", "task", Some("jewel-native@1"))
            .await?;
        ready_worker(&store, "worker", 2).await;
        store.enqueue_agent("g", "admin").await?;
        assert!(store.guidance_targets("g").await?.is_empty());
        let claim = store.claim_agent().await?.unwrap();
        let attempt = &claim.attempt;
        assert_eq!(store.guidance_targets("g").await?.len(), 3);
        let mut input = Guidance {
            attempt: attempt.clone(),
            role: "tester".into(),
            request_id: uuid::Uuid::now_v7().to_string(),
            text: "Check zero".into(),
        };
        let (first, retry) = tokio::try_join!(
            store.guide_agent("g", &admin, &input),
            store.guide_agent("g", &admin, &input)
        )?;
        assert_eq!(first, retry);
        let expired = store.issue_password_session("admin", "unused").await?;
        let other = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&expired))
        })
        .await?;
        assert_eq!(store.guide_agent("g", &other, &input).await?, first);
        store.revoke_session(&expired).await?;
        assert!(matches!(
            store.guide_agent("g", &other, &input).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.guide_agent("g", &admin, &input).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        input.text = "Check negatives".into();
        assert!(store.guide_agent("g", &admin, &input).await.is_err());
        input.request_id = uuid::Uuid::now_v7().to_string();
        let second = store.guide_agent("g", &admin, &input).await?;
        for role in ["coder", "planner", "reviewer"] {
            assert!(store.model_guidance("g", attempt, role).await?.is_empty());
        }
        tokio::try_join!(
            store.acknowledge_guidance("g", attempt, "tester", first),
            store.acknowledge_guidance("g", attempt, "tester", first)
        )?;
        assert_eq!(
            store.model_guidance("g", attempt, "tester").await?,
            vec![
                (first, "Check zero".into(), true),
                (second, "Check negatives".into(), false)
            ]
        );
        store.agent_event(&claim,r#"{"kind":"harness.metrics","data":{"role":"tester","harness":"jewel-native@1","steps":2,"tool_parse_failures":0,"edit_failures":0,"loops":0}}"#).await?;
        input.request_id = uuid::Uuid::now_v7().to_string();
        assert!(store.guide_agent("g", &admin, &input).await.is_err());
        input.role = "coder".into();
        for _ in 2..8 {
            input.request_id = uuid::Uuid::now_v7().to_string();
            store.guide_agent("g", &admin, &input).await?;
        }
        input.request_id = uuid::Uuid::now_v7().to_string();
        assert!(store.guide_agent("g", &admin, &input).await.is_err());
        store.acquire_run_takeover("lock", "g", "admin", 60).await?;
        store
            .acknowledge_guidance("g", attempt, "coder", i64::MAX)
            .await?;
        store.fail_agent(&claim, "stopped").await?;
        store
            .return_run_takeover("g", "lock", "admin", "resume", None, "")
            .await?;
        let next = store.claim_agent().await?.unwrap();
        assert_ne!(next.attempt, claim.attempt);
        assert!(store.guide_agent("g", &admin, &input).await.is_err());
        for id in [attempt, &next.attempt] {
            assert!(store.model_guidance("g", id, "coder").await?.is_empty());
        }
        let events = store.run_events("g").await?;
        assert_eq!(
            events
                .iter()
                .filter(|e| e.message.contains("guidance.responded"))
                .count(),
            1
        );
        assert!(events
            .iter()
            .enumerate()
            .all(|(i, e)| e.sequence == i as i64));
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn group_reserves_two_slots_and_requires_both_live_results() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        assert!(store
            .create_run_with_tester("g", "task", Some("minimal@1"))
            .await
            .is_err());
        sqlx::query("UPDATE tasks SET mode='group' WHERE id='task'")
            .execute(store.pool())
            .await?;
        store
            .create_run_with_tester("g", "task", Some("jewel-native@1"))
            .await?;
        let models = store.run_models("g").await?;
        assert_eq!(models[0].harness, "minimal@1");
        assert_eq!(models[1].harness, "jewel-native@1");
        store.enqueue_agent("g", "admin").await?;
        ready_worker(&store, "worker", 1).await;
        assert!(store.claim_agent().await?.is_none());
        sqlx::query("UPDATE servers SET capacity=2")
            .execute(store.pool())
            .await?;
        let claim = store.claim_agent().await?.unwrap();
        store
            .create_job(
                "check",
                &CreateJobInput {
                    skipped: false,
                    timeout_minutes: 30,
                    workflow_timeout_minutes: 360,
                    run_id: "g",
                    workflow_name: "CI",
                    job_key: "check",
                    needs: "[]",
                    matrix: "{}",
                    commands: r#"[["echo","ok"]]"#,
                    env: "{}",
                    step_env: "[]",
                    trust_level: "presubmit",
                    runner_server_id: None,
                    max_attempts: 1,
                    required_labels: "[]",
                },
            )
            .await?;
        assert!(store.claim_job("check").await.is_err());
        for role in ["tester", "coder"] {
            assert!(store
                .prepare_publication(&claim, "base", None, "revision", "snapshot", 0)
                .await
                .is_err());
            for kind in ["child.started", "child.finished"] {
                let event =
                    serde_json::json!({"kind":kind,"data":{"role":role,"patch_ref":"revision"}})
                        .to_string();
                let diff =
                    serde_json::json!({"role":role,"source_oid":"revision","patch":"+child"});
                let wrong = serde_json::json!({"role":role,"source_oid":"stale"});
                assert!(store
                    .agent_event_with_snapshot(&claim, &event, Some(&wrong))
                    .await
                    .is_err());
                let snapshot = (kind == "child.finished").then_some(&diff);
                store
                    .agent_event_with_snapshot(&claim, &event, snapshot)
                    .await?;
                let events = store.run_events("g").await?;
                let last = events.last().unwrap();
                assert_eq!(last.message, event);
                assert!(store
                    .agent_event_with_snapshot(&claim, &event, snapshot)
                    .await
                    .is_err());
                assert!(store
                    .child_diff("g", last.sequence + 1, None)
                    .await
                    .is_err());
                assert!(store
                    .child_diff("other", last.sequence, None)
                    .await
                    .is_err());
                assert_eq!(
                    store.child_diff("g", last.sequence, None).await.ok(),
                    snapshot.map(ToString::to_string)
                );
            }
        }
        publish_fixture(&store, &claim, "revision", "snapshot").await?;
        assert!(store
            .run_children("g")
            .await?
            .iter()
            .all(|child| child.state == "Succeeded"));
        store.claim_job("check").await?;
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn region_affinity_ranks_only_eligible_workers_for_agents_and_jobs(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        ready_worker(&store, "a-far", 8).await;
        ready_worker(&store, "z-near", 2).await;
        sqlx::query("UPDATE servers SET region=' east ' WHERE id='z-near'")
            .execute(store.pool())
            .await?;
        sqlx::query(
            "INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
            VALUES('target','app','localhost',22,'jewel','deploy','EAST','ready',1)",
        )
        .execute(store.pool())
        .await?;
        store.create_run("bound", "task").await?;
        store.create_run("unbound", "task").await?;
        store.enqueue_agent("bound", "admin").await?;
        store
            .bind_release("bound", "target", "digest", "admin")
            .await?;
        let claim = store.claim_agent().await?.unwrap();
        assert_eq!(claim.worker, "z-near");
        let input = CreateJobInput {
            skipped: false,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
            run_id: "bound",
            workflow_name: "CI",
            job_key: "auto",
            needs: "[]",
            matrix: "{}",
            commands: r#"[["echo","ok"]]"#,
            env: "{}",
            step_env: "[]",
            trust_level: "presubmit",
            runner_server_id: None,
            max_attempts: 2,
            required_labels: r#"["linux"]"#,
        };
        for (id, run_id, runner_server_id) in [
            ("auto", "bound", None),
            ("fallback", "bound", None),
            ("fixed", "bound", Some("a-far")),
            ("neutral", "unbound", None),
        ] {
            store
                .create_job(
                    id,
                    &CreateJobInput {
                        run_id,
                        job_key: id,
                        runner_server_id,
                        ..input
                    },
                )
                .await?;
        }
        assert_eq!(store.queued_jobs(10).await?.len(), 4);
        for (id, expected) in [
            ("neutral", "a-far"),
            ("fixed", "a-far"),
            ("auto", "z-near"),
            ("fallback", "a-far"),
        ] {
            assert_eq!(
                store.claim_job(id).await?.runner_server_id.as_deref(),
                Some(expected)
            );
        }
        store.finish_job_attempt("auto", 1, false, None).await?;
        sqlx::query("UPDATE servers SET labels='[]' WHERE id='z-near'")
            .execute(store.pool())
            .await?;
        assert_eq!(
            store.claim_job("auto").await?.runner_server_id.as_deref(),
            Some("a-far")
        );
        store.fail_agent(&claim, "done").await?;
        store
            .bind_release("unbound", "target", "digest", "admin")
            .await?;
        store.enqueue_agent("unbound", "admin").await?;
        store.update_server_status("z-near", "offline").await?;
        assert_eq!(store.claim_agent().await?.unwrap().worker, "a-far");
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn dispatched_agents_share_capacity_and_fence_stale_workers() -> Result<(), StoreError> {
        use jewel_core::RunState;
        let (store, path) = dispatch_fixture().await?;
        store.create_run("unbound", "task").await?;
        assert!(store.enqueue_agent("unbound", "admin").await.is_err());
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        for id in ["first", "second"] {
            store.create_run(id, "task").await?;
            store.enqueue_agent(id, "admin").await?;
            assert!(store.enqueue_agent(id, "admin").await.is_err());
        }
        assert!(store.claim_agent().await?.is_none());
        let queued = store.takeover_preview("first").await?.unwrap();
        ready_worker(&store, "worker", 1).await;
        let (one, two) = tokio::try_join!(store.claim_agent(), store.claim_agent())?;
        assert_ne!(one.is_some(), two.is_some());
        let first = one.or(two).unwrap();
        assert_eq!(first.run_id, "first");
        assert!(matches!(
            store
                .acquire_checked_takeover("late", "first", "maintainer", 60, Some(&queued))
                .await,
            Err(StoreError::Conflict)
        ));
        let preview = store.takeover_preview("first").await?.unwrap();
        assert_eq!(preview.attempt.as_deref(), Some(first.attempt.as_str()));
        assert_eq!(preview.return_state, RunState::Queued);
        store
            .create_job(
                "check",
                &CreateJobInput {
                    skipped: false,
                    timeout_minutes: 30,
                    workflow_timeout_minutes: 360,
                    run_id: "first",
                    workflow_name: "CI",
                    job_key: "check",
                    needs: "[]",
                    matrix: "{}",
                    commands: r#"[["echo","ok"]]"#,
                    env: "{}",
                    step_env: "[]",
                    trust_level: "presubmit",
                    runner_server_id: None,
                    max_attempts: 1,
                    required_labels: "[]",
                },
            )
            .await?;
        assert!(store.queued_jobs(10).await?.is_empty());
        assert!(store.claim_job("check").await.is_err());
        assert!(store
            .transition_run("first", RunState::PrCreated, "skip")
            .await
            .is_err());
        store.agent_event(&first, "started").await?;
        let result = r#"{"kind":"tool.result","data":{"name":"edit","result":{"path":"file","sha256":"hash"}}}"#;
        let mut edit = serde_json::json!({"path":"file","sha256":"hash","attempt":"stale"});
        assert!(store
            .agent_event_with_snapshot(&first, result, Some(&edit))
            .await
            .is_err());
        edit["attempt"] = serde_json::json!(first.attempt);
        store
            .agent_event_with_snapshot(&first, result, Some(&edit))
            .await?;
        let events = store.run_events(&first.run_id).await?;
        let seq = events.last().unwrap().sequence;
        assert_eq!(events[events.len() - 2].message, "started");
        assert_eq!(
            store.edit_snapshot(&first.run_id, seq, None).await?,
            edit.to_string()
        );
        assert!(store.edit_snapshot("other", seq, None).await.is_err());
        assert!(store.child_diff(&first.run_id, seq, None).await.is_err());
        store
            .acquire_checked_takeover("lock", "first", "maintainer", 60, Some(&preview))
            .await?;
        assert!(store.agent_event(&first, "late").await.is_err());
        assert!(store
            .transition_run("first", RunState::Queued, "skip takeover")
            .await
            .is_err());
        assert!(store
            .prepare_publication(&first, "base", None, "revision", "snapshot", 0)
            .await
            .is_err());
        store.fail_agent(&first, "stopped").await?;
        assert_eq!(store.run("first").await?.state, "Paused");
        store.claim_job("check").await?;
        assert!(store.claim_agent().await?.is_none());
        store.cancel_job("check").await?;
        let second = store.claim_agent().await?.unwrap();
        store.agent_heartbeat(&second).await?;
        sqlx::query("UPDATE agent_dispatch SET expires=CURRENT_TIMESTAMP WHERE run_id='second'")
            .execute(store.pool())
            .await?;
        assert!(store.agent_heartbeat(&second).await.is_err());
        store.recover_agents().await?;
        store.recover_agents().await?;
        assert_eq!(store.run("second").await?.state, "NeedsHuman");
        assert_eq!(
            store
                .takeover_preview("second")
                .await?
                .unwrap()
                .return_state,
            RunState::NeedsHuman
        );
        assert!(store
            .prepare_publication(&second, "base", None, "revision", "snapshot", 0)
            .await
            .is_err());
        assert_eq!(
            store
                .run_events("second")
                .await?
                .iter()
                .filter(|event| event.state == "NeedsHuman")
                .count(),
            1
        );
        store
            .return_run_takeover("first", "lock", "maintainer", "resume", None, "edited")
            .await?;
        let resumed = store.claim_agent().await?.unwrap();
        assert_ne!(resumed.attempt, first.attempt);
        assert!(matches!(
            store
                .acquire_checked_takeover("stale", "first", "maintainer", 60, Some(&preview))
                .await,
            Err(StoreError::Conflict)
        ));
        store
            .transition_run("first", RunState::Paused, "pause")
            .await?;
        store
            .transition_run("first", RunState::Queued, "resume before cleanup")
            .await?;
        assert!(store.claim_agent().await?.is_none());
        store.fail_agent(&resumed, "drained").await?;
        let resumed = store.claim_agent().await?.unwrap();
        publish_fixture(&store, &resumed, "one", "snapshot").await?;
        assert_eq!(
            store.takeover_preview("first").await?.unwrap().return_state,
            RunState::Reviewing
        );
        store
            .acquire_run_takeover("review-lock", "first", "maintainer", 60)
            .await?;
        store
            .return_run_takeover("first", "review-lock", "maintainer", "resume", None, "")
            .await?;
        assert_eq!(store.run("first").await?.state, "Reviewing");
        assert!(store.claim_agent().await?.is_none());
        let pr: String =
            sqlx::query_scalar("SELECT pr_id FROM agent_dispatch WHERE run_id='first'")
                .fetch_one(store.pool())
                .await?;
        assert_eq!(
            serde_json::json!(store.pull_publication(&pr).await?),
            serde_json::json!({"run_id":"first","source_oid":"one","checkpoint":"snapshot"})
        );
        assert!(store.pull_publication("unrelated").await?.is_none());
        store
            .create_user(
                "human",
                &CreateUserInput {
                    username: "reviewer",
                    display_name: "Reviewer",
                    kind: "human",
                },
            )
            .await?;
        store
            .create_review(
                "feedback",
                &CreateReviewInput {
                    pull_request_id: &pr,
                    reviewer_id: "human",
                    decision: "request_changes",
                    source_oid: "one",
                    target_oid: "base",
                    body: "add tests",
                },
            )
            .await?;
        let retry = store.claim_agent().await?.unwrap();
        assert_eq!(retry.pr_id.as_deref(), Some(pr.as_str()));
        assert_eq!(store.run("first").await?.rework_count, 1);
        store
            .transition_run("first", RunState::Cancelled, "cancel")
            .await?;
        assert!(store
            .prepare_publication(&retry, "one", Some("snapshot"), "revision", "snapshot2", 0)
            .await
            .is_err());
        store.fail_agent(&retry, "drained").await?;
        assert_eq!(store.run("first").await?.state, "Cancelled");
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn legacy_jobs_are_retired_without_replaying_untracked_commands() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 5).await;
        let input = CreateJobInput {
            skipped: false,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
            run_id: "run",
            workflow_name: "CI",
            job_key: "first",
            needs: "[]",
            matrix: "{}",
            commands: r#"[["echo","ok"]]"#,
            env: "{}",
            step_env: "[]",
            trust_level: "presubmit",
            runner_server_id: None,
            max_attempts: 2,
            required_labels: "[]",
        };
        for commands in ["[]", "[[]]", r#"[[" "]]"#] {
            assert!(matches!(
                store
                    .create_job("invalid", &CreateJobInput { commands, ..input })
                    .await,
                Err(StoreError::InvalidValue(_))
            ));
        }
        for id in ["blocked", "old", "fresh", "unknown", "retry", "live"] {
            store
                .create_job(
                    id,
                    &CreateJobInput {
                        job_key: id,
                        ..input
                    },
                )
                .await?;
            if id != "blocked" {
                store.claim_job(id).await?;
            }
        }
        let token = store.issue_job_git_token("old", 1, 60).await?;
        sqlx::query("UPDATE jobs SET commands='[]', needs='[\"missing\"]', attempts=0, runner_server_id=NULL WHERE id IN ('blocked','old')").execute(store.pool()).await?;
        sqlx::query("UPDATE jobs SET started_at=datetime('now','-1 hour'),heartbeat_at=NULL WHERE id IN ('old','unknown')").execute(store.pool()).await?;
        sqlx::query("UPDATE jobs SET heartbeat_at=NULL WHERE id='fresh'")
            .execute(store.pool())
            .await?;
        sqlx::query("UPDATE jobs SET heartbeat_at=datetime('now','-1 hour') WHERE id='retry'")
            .execute(store.pool())
            .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.recover_orphaned_jobs(120).await?, 4);
        assert_eq!(store.recover_orphaned_jobs(120).await?, 0);
        assert_eq!(store.job("blocked").await?.state, "cancelled");
        assert_eq!(store.job("old").await?.state, "failed");
        assert_eq!(
            store.job("unknown").await?.error.as_deref(),
            Some("job has no heartbeat")
        );
        assert!(store.retry_job("old").await.is_err());
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        let counts = store.activity_counts().await?;
        assert_eq!(
            (counts.jobs, counts.queued_jobs, counts.running_jobs),
            (6, 1, 2)
        );
        assert_eq!(store.claim_job("retry").await?.attempts, 2);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event LIKE '%job.legacy_recovered%'"
            )
            .fetch_one(store.pool())
            .await?,
            3
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn upgrade_grants_legacy_jobs_only_one_deadline_window() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        sqlx::raw_sql(
            r#"DROP VIEW active_job_attempts;
               DROP INDEX unfinished_job_deadlines;
               DROP TRIGGER audit_job_timeout;
               ALTER TABLE jobs DROP COLUMN workflow_deadline;
               ALTER TABLE jobs DROP COLUMN attempt_deadline;
               ALTER TABLE jobs DROP COLUMN timeout_minutes;
               INSERT INTO jobs(id,run_id,workflow_name,job_key,state,commands,trust_level,max_attempts,created_at)
               SELECT value,'run','CI',value,value,'[["true"]]','presubmit',3,datetime('now','-1 day')
               FROM json_each('["running","queued","failed","cancelled","succeeded"]');"#,
        ).execute(store.pool()).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let running = store.job("running").await?;
        let queued = store.job("queued").await?;
        let end = running.workflow_deadline.unwrap();
        assert_eq!(queued.workflow_deadline, Some(end));
        assert_eq!(queued.attempt_deadline, None);
        assert_eq!(running.attempt_deadline, Some(end - 330 * 60));
        assert_eq!(running.timeout_minutes, 30);
        assert_eq!(store.expire_jobs().await?, 0);
        assert!(store.job("succeeded").await?.workflow_deadline.is_none());
        for id in ["cancelled", "failed"] {
            assert!(store.job(id).await?.workflow_deadline.is_none());
            assert!(store.retry_job(id).await?.workflow_deadline.unwrap() >= end);
        }
        sqlx::query("UPDATE jobs SET workflow_deadline=unixepoch()+120,attempt_deadline=CASE WHEN state='running' THEN unixepoch()+60 END")
            .execute(store.pool()).await?;
        let saved = store.job("running").await?;
        store.cancel_job("failed").await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let resumed = store.job("running").await?;
        assert_eq!(resumed.attempt_deadline, saved.attempt_deadline);
        assert_eq!(resumed.workflow_deadline, saved.workflow_deadline);
        assert_eq!(
            store.retry_job("failed").await?.workflow_deadline,
            saved.workflow_deadline
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    async fn assert_manual_denied(store: &Store, id: &str) -> Result<(), StoreError> {
        let job = store.job(id).await?;
        let reader = ReplayReader::capture(None)?;
        assert!(
            matches!(store.claim_manual_job(id, Some(job.state_version), &reader).await,
            Err(StoreError::InvalidTransition(reason)) if reason.contains("platform check") || reason.contains("committed plan"))
        );
        assert_eq!(store.job(id).await?, job);
        Ok(())
    }

    #[tokio::test]
    async fn manual_job_claim_rechecks_session_and_commits_once_with_audit(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 1).await;
        sqlx::query(r#"INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,max_attempts,workflow_deadline,auto_assign)
            VALUES('j','run','CI','build','[["true"]]','presubmit',2,unixepoch()+60,1)"#).execute(store.pool()).await?;
        let session = trigger_admin(&store).await?;
        let other = store.issue_password_session("admin", "unused").await?;
        let (original, live) = with_request_actor("admin".into(), async {
            (
                ReplayReader::capture(Some(&session)),
                ReplayReader::capture(Some(&other)),
            )
        })
        .await;
        let (original, live) = (original?, live?);
        let before = store.job("j").await?;
        let version = Some(before.state_version);
        let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(hash_token(&session))
            .execute(&mut *lock)
            .await?;
        {
            let pending = store.claim_manual_job("j", version, &original);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
        }
        let claim = || store.claim_manual_job("j", version, &live);
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(claim().await, Err(StoreError::Forbidden)));
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.claim_manual_job("j", None, &live).await,
            Err(StoreError::JobVersionRequired)
        ));
        sqlx::query("CREATE TRIGGER no_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(matches!(claim().await, Err(StoreError::Database(_))));
        assert_eq!(store.job("j").await?, before);
        sqlx::query("DROP TRIGGER no_audit")
            .execute(store.pool())
            .await?;
        let (a, b) = tokio::join!(claim(), claim());
        assert_ne!(a.is_ok(), b.is_ok());
        let running = a.or(b)?;
        assert_eq!(running.attempts, 1);
        assert_eq!(store.read_job("j", &live).await?, running);
        assert!(matches!(
            store.read_job("j", &original).await,
            Err(StoreError::Forbidden)
        ));
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT event FROM audit_log WHERE event->>'$.kind'='job.execute'")
                .fetch_all(store.pool())
                .await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&rows[0]).unwrap(),
            serde_json::json!({"kind":"job.execute","actor":"admin","run_id":"run","job_id":"j","server_id":"worker","attempt":1,"state_version":running.state_version})
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn job_controls_fence_requeues_and_commit_with_audit() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 1).await;
        sqlx::query(r#"INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,max_attempts,workflow_deadline,auto_assign)
            VALUES('j','run','CI','build','[["true"]]','presubmit',2,unixepoch()+60,1)"#).execute(store.pool()).await?;
        let before = store.job("j").await?;
        let cancel = |v| store.control_job("j", JobAction::Cancel, v, None);
        let (a, b) = with_request_actor("api-token".into(), async {
            tokio::join!(cancel(before.state_version), cancel(before.state_version))
        })
        .await;
        assert_ne!(a.is_ok(), b.is_ok());
        let cancelled = a.or(b)?;
        let retry = |v| store.control_job("j", JobAction::Retry { force: false }, v, None);
        let queued = retry(cancelled.state_version).await?;
        assert_eq!(queued.attempts, before.attempts);
        assert_eq!(queued.workflow_deadline, before.workflow_deadline);
        assert!(cancel(before.state_version).await.is_err());
        assert!(matches!(
            store
                .claim_manual_job(
                    "j",
                    Some(before.state_version),
                    &ReplayReader::capture(None)?
                )
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        let running = store.claim_job("j").await?;
        assert!(cancel(queued.state_version).await.is_err());
        let token = store.issue_job_git_token("j", 1, 60).await?;
        store.heartbeat_job("j", 1).await?;
        sqlx::query("CREATE TRIGGER no_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(matches!(
            cancel(running.state_version).await,
            Err(StoreError::Database(_))
        ));
        assert!(store.job_git_token_allows(&token, "acme", "api").await?);
        sqlx::query("DROP TRIGGER no_audit")
            .execute(store.pool())
            .await?;
        let stopped = cancel(running.state_version).await?;
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        assert!(retry(cancelled.state_version).await.is_err());
        let rows: Vec<(String,String,i64)>=sqlx::query_as("SELECT event->>'$.kind',event->>'$.actor',event->>'$.state_version' FROM audit_log WHERE json_valid(event) AND event->>'$.job_id'='j' ORDER BY rowid").fetch_all(store.pool()).await?;
        assert_eq!(
            rows,
            vec![
                (
                    "job.cancelled".into(),
                    "api-token".into(),
                    cancelled.state_version
                ),
                ("job.retry".into(), "system".into(), queued.state_version),
                (
                    "job.cancelled".into(),
                    "system".into(),
                    stopped.state_version
                )
            ]
        );
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.job("j").await?, stopped);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn job_deadlines_fence_late_results_and_survive_restart() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 4).await;
        let input = CreateJobInput {
            timeout_minutes: 1,
            workflow_timeout_minutes: 3,
            skipped: false,
            run_id: "run",
            workflow_name: "CI",
            job_key: "build",
            needs: "[]",
            matrix: "{}",
            commands: r#"[["true"]]"#,
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            trust_level: "presubmit",
            runner_server_id: None,
            max_attempts: 3,
        };
        let graph = [
            ("build", input.clone()),
            (
                "report",
                CreateJobInput {
                    job_key: "report",
                    needs: r#"["build"]"#,
                    ..input
                },
            ),
            (
                "other",
                CreateJobInput {
                    job_key: "other",
                    timeout_minutes: 10,
                    ..input
                },
            ),
            (
                "queued",
                CreateJobInput {
                    job_key: "queued",
                    ..input
                },
            ),
        ];
        let jobs = store.create_jobs_for(&graph, None).await?;
        let deadline = jobs[0].workflow_deadline.unwrap();
        assert!(jobs
            .iter()
            .all(|j| j.workflow_deadline == Some(deadline) && j.attempt_deadline.is_none()));
        let first = store.claim_job("build").await?;
        assert!(first.attempt_deadline.unwrap() < deadline);
        assert_eq!(
            store.claim_job("other").await?.attempt_deadline,
            Some(deadline)
        );
        let token = store.issue_job_git_token("build", 1, 600).await?;
        sqlx::query("UPDATE jobs SET attempt_deadline=unixepoch() WHERE id='build'")
            .execute(store.pool())
            .await?;
        assert!(!store.job_attempt_active("build", 1).await?);
        assert!(store.cancel_job("build").await.is_err());
        assert!(!store.job_git_token_allows(&token, "acme", "api").await?);
        assert!(store.issue_job_git_token("build", 1, 600).await.is_err());
        assert!(store.heartbeat_job("build", 1).await.is_err());
        assert!(store
            .append_job_log("build", 1, "stdout", "late")
            .await
            .is_err());
        let late = store.finish_job_attempt("build", 1, true, None).await?;
        assert_eq!(late.error.as_deref(), Some("job timeout"));
        assert_eq!(late.state, "failed");
        assert!(store.claim_job("report").await.is_err());
        store.retry_job("build").await?;
        let next = store.claim_job("build").await?;
        assert_eq!(next.attempts, 2);
        assert_eq!(next.workflow_deadline, Some(deadline));
        assert!(store.job_attempt_active("build", 2).await?);
        assert!(store
            .finish_job_attempt("build", 1, true, None)
            .await
            .is_err());
        sqlx::query(
            "UPDATE jobs SET workflow_deadline=unixepoch(),heartbeat_at=datetime('now','-1 hour')",
        )
        .execute(store.pool())
        .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert!(store.queued_jobs(10).await?.is_empty());
        assert!(store.claim_job("queued").await.is_err());
        assert_eq!(store.recover_orphaned_jobs(120).await?, 0);
        assert_eq!(store.expire_jobs().await?, 4);
        assert_eq!(store.expire_jobs().await?, 0);
        for job in store.jobs_for_run("run").await? {
            assert_eq!(job.state, "failed");
            assert_eq!(job.error.as_deref(), Some("workflow timeout"));
            assert!(job.finished_at.is_some() && store.retry_job(&job.id).await.is_err());
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event LIKE '%job.timed_out%'"
            )
            .fetch_one(store.pool())
            .await?,
            5
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn run_checks_commit_once_with_dispatch_and_survive_restart() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        let session = trigger_admin(&store).await?;
        let expired = store.issue_password_session("admin", "unused").await?;
        store.revoke_session(&expired).await?;
        let reader = issue_owner(&store).await;
        store.create_run("run", "task").await?;
        let revision = "a".repeat(40);
        let graph = |name, key| {
            vec![(
                key,
                CreateJobInput {
                    run_id: "run",
                    workflow_name: name,
                    job_key: key,
                    trust_level: "presubmit",
                    commands: r#"[["true"]]"#,
                    needs: "[]",
                    matrix: "{}",
                    env: "{}",
                    step_env: "[]",
                    required_labels: "[]",
                    runner_server_id: None,
                    skipped: false,
                    max_attempts: 1,
                    timeout_minutes: 30,
                    workflow_timeout_minutes: 360,
                },
            )]
        };
        let plan = |branch| {
            Some(RunChecks {
                branch,
                revision: &revision,
                graphs: vec![graph("ci.yml", "first"), graph("more.yml", "second")],
            })
        };
        assert!(matches!(
            with_request_actor(
                "owner".into(),
                store.dispatch_agent("run", &reader, false, false, false, plan("main"))
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        for checks in [None, plan("main")] {
            assert!(matches!(
                with_request_actor(
                    "admin".into(),
                    store.dispatch_agent("run", &expired, false, false, false, checks)
                )
                .await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(store.run("run").await?.state, "Created");
        }
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.dispatch_agent("run", &session, false, true, true, plan("old"))
            )
            .await,
            Err(StoreError::InvalidTransition(_))
        ));
        let dispatch = || {
            with_request_actor(
                "admin".into(),
                store.dispatch_agent("run", &session, false, true, true, plan("main")),
            )
        };
        sqlx::query("CREATE TRIGGER interrupt_baseline BEFORE INSERT ON jobs WHEN NEW.id='second' BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(matches!(dispatch().await, Err(StoreError::Database(_))));
        assert_eq!(store.run("run").await?.state, "Created");
        assert!(store.jobs_for_run("run").await?.is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event LIKE '%jewel.run%'"
            )
            .fetch_one(store.pool())
            .await?,
            0
        );
        sqlx::query("DROP TRIGGER interrupt_baseline")
            .execute(store.pool())
            .await?;
        let (a, b) = tokio::join!(dispatch(), dispatch());
        assert!(matches!(
            (a, b),
            (Ok(()), Err(StoreError::InvalidTransition(_)))
                | (Err(StoreError::InvalidTransition(_)), Ok(()))
        ));
        store.pool.close().await;
        let reopened = Store::connect(&path).await?;
        assert_eq!(reopened.run("run").await?.state, "Queued");
        let jobs = reopened.jobs_for_run("run").await?;
        assert_eq!(jobs.len(), 2);
        for j in jobs {
            assert_eq!(j.run_oid.as_ref(), Some(&revision));
            assert!(j.merge_oid.is_none() && j.dispatch_oid.is_none());
            assert_manual_denied(&reopened, &j.id).await?;
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event LIKE '%jewel.run%'"
            )
            .fetch_one(reopened.pool())
            .await?,
            2
        );
        reopened.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    pub(super) async fn trigger_admin(store: &Store) -> Result<String, StoreError> {
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('admin','admin','Admin',1);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('admin','unused',0);")
            .execute(store.pool()).await?;
        store.issue_password_session("admin", "unused").await
    }

    #[tokio::test]
    async fn import_writes_recheck_the_exact_session_after_lock_wait() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = trigger_admin(&store).await?;
        let other = store.issue_password_session("admin", "unused").await?;
        let key = MasterKey::generate();
        let job = |id: &str| imports::Job {
            id: id.to_string(),
            user: "admin".into(),
            provider: "github".into(),
            account: "31".into(),
            secret: imports::Credential::Pat("temporary".into()),
            seconds: 60,
            plans: vec![imports::Plan {
                source: "https://github.com/writer/one".into(),
                owner: "admin".into(),
                name: "one".into(),
                remote_id: "11".into(),
                branch: "main".into(),
                size_kib: 1,
                allow_readonly: false,
                history: false,
                skip: false,
            }],
        };
        with_request_actor("admin".into(), async {
            let reader = ReplayReader::capture(Some(&session))?;
            let live = ReplayReader::capture(Some(&other))?;
            store.enqueue_import(&reader, job("first"), &key).await?;
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&session))
                .execute(&mut *lock)
                .await?;
            let pending = async {
                tokio::join!(
                    store.enqueue_import(&reader, job("second"), &key),
                    store.finish_import("first", Some(&reader))
                )
            };
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(
                pending.await,
                (Err(StoreError::Forbidden), Err(StoreError::Forbidden))
            ));
            assert!(matches!(
                store.import_report(&reader, "first").await,
                Err(StoreError::Forbidden)
            ));
            let jobs = store.user_imports(&live).await?;
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].state, "queued");
            store.finish_import("first", Some(&live)).await?;
            assert!(store.next_import().await?.is_none());
            Ok::<_, StoreError>(())
        })
        .await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn oauth_rechecks_revocation_after_waiting_for_the_writer() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let revoked = trigger_admin(&store).await?;
        let other = store.issue_password_session("admin", "unused").await?;
        let provider = "github";
        let profile = || ProviderProfile {
            external_id: "31".into(),
            login: "writer".into(),
            verified_emails: vec![],
        };
        with_request_actor("admin".into(), async {
            let initial = store.oauth_settings(&revoked).await?.remove(0);
            assert_eq!(initial.0, provider);
            let revision = store.configure_oauth(&revoked, provider, &initial.2,
                Some(("client", "secret", &MasterKey::generate()))).await?;
            let generation = store.oauth_client(provider).await?.unwrap().generation;
            let pin = store.oauth_link_pin(&revoked, provider).await?;
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&revoked)).execute(&mut *lock).await?;
            {
                let pending = async {
                    tokio::join!(
                        store.configure_oauth(&revoked, provider, &revision, None),
                        store.finish_oauth(provider, &generation, profile(), Some((&revoked, &pin)))
                    )
                };
                tokio::pin!(pending);
                assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending).await.is_err());
                lock.commit().await?;
                assert!(matches!(pending.await, (Err(StoreError::Forbidden), Err(StoreError::Forbidden))));
            }
            assert!(matches!(store.oauth_settings(&revoked).await, Err(StoreError::Forbidden)));
            assert!(store.oauth_links(&other).await?.is_empty());
            assert!(matches!(store.finish_oauth(provider, &generation, profile(), Some((&other, &pin))).await, Err(StoreError::Conflict)));
            let live = store.oauth_link_pin(&other, provider).await?;
            store.finish_oauth(provider, &generation, profile(), Some((&other, &live))).await?;
            for change in ["UPDATE users SET kind='agent' WHERE id='admin'",
                "UPDATE users SET kind='human' WHERE id='admin'; UPDATE auth_accounts SET must_change_password=1 WHERE user_id='admin'"] {
                sqlx::raw_sql(change).execute(store.pool()).await?;
                assert!(matches!(store.oauth_links(&other).await, Err(StoreError::Forbidden)));
                assert!(matches!(store.unlink_oauth(&other, provider, "old").await, Err(StoreError::Forbidden)));
                assert!(matches!(store.finish_oauth(provider, &generation, profile(), None).await, Err(StoreError::Forbidden)));
            }
            Ok::<_, StoreError>(())
        }).await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn trigger_changes_require_the_original_admin_session() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        let expired = trigger_admin(&store).await?;
        let live = store.issue_password_session("admin", "unused").await?;
        let pin = WorkflowPin {
            branch: "main",
            revision: &"a".repeat(40),
            path: "ci.yml",
            digest: &"b".repeat(64),
        };
        with_request_actor("admin".into(), async {
            let timer = store
                .start_schedule("run", &expired, pin, "*/5 * * * *")
                .await?;
            let grant = store.enable_push("run", &expired, pin, "topic").await?;
            store.revoke_session(&expired).await?;
            assert!(matches!(
                store.schedules("run", &expired).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.push_grants("run", &expired).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .start_schedule(
                        "run",
                        &expired,
                        WorkflowPin {
                            path: "second.yml",
                            ..pin
                        },
                        "*/5 * * * *"
                    )
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.enable_push("run", &expired, pin, "second").await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.stop_schedule("run", &expired, &timer.id).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.stop_push("run", &expired, &grant.id).await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(store.schedules("run", &live).await?, [timer]);
            let grants = store.push_grants("run", &live).await?;
            assert_eq!(grants.len(), 1);
            assert_eq!(grants[0].id, grant.id);
            Ok::<_, StoreError>(())
        })
        .await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn push_reservations_block_only_until_confirmed_aborted_or_expired(
    ) -> Result<(), StoreError> {
        use pushes::{record, Outcome, Phase::*};
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        let session = trigger_admin(&store).await?;
        let rev = "a".repeat(40);
        let tip = "b".repeat(40);
        let mut ids = Vec::new();
        for name in ["ci.yml", "lint.yml"] {
            ids.push(
                with_request_actor(
                    "admin".into(),
                    store.enable_push(
                        "run",
                        &session,
                        WorkflowPin {
                            branch: "main",
                            revision: &rev,
                            path: name,
                            digest: &"a".repeat(64),
                        },
                        "topic",
                    ),
                )
                .await?
                .id,
            );
        }
        let updates = std::collections::HashMap::from([("topic".to_owned(), (rev, tip))]);
        let write = |receipt, phase| record(&path, &ids, receipt, "http", &updates, phase);
        assert_eq!(write("abort", Prepared).await?, ["topic"]);
        write("abort", Aborted).await?;
        write("abort", Committed).await?;
        assert_eq!(store.activity_counts().await?.pending_pushes, 0);
        write("first", Prepared).await?;
        write("next", Prepared).await?;
        write("next", Committed).await?;
        write("next", Aborted).await?;
        record(&path, &ids, "first", "ssh", &updates, Committed).await?;
        assert!(store.pending_pushes().await?.is_empty());
        let counts = store.activity_counts().await?;
        assert_eq!((counts.pending_pushes, counts.unconfirmed_pushes), (4, 2));
        sqlx::query("UPDATE pending_pushes SET confirm_after=0")
            .execute(store.pool())
            .await?;
        let events = store.push_reservations().await?;
        assert_eq!(events.len(), 2);
        assert!(!store.reconcile_push(&events[0], false).await?);
        assert!(store.reconcile_push(&events[1], true).await?);
        assert!(!store.reconcile_push(&events[1], true).await?);
        assert!(store.push_proof_needed("first", "topic").await?);
        let ready = store.pending_pushes().await?;
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].receipt, "first");
        store.finish_push(&ready[0], Outcome::Filtered).await?;
        sqlx::query("UPDATE pending_pushes SET prepared_at=0,confirm_after=0")
            .execute(store.pool())
            .await?;
        let expired = &store.push_reservations().await?[0];
        sqlx::query("CREATE TRIGGER fail_reconcile BEFORE INSERT ON audit_log WHEN NEW.event LIKE '%push.unconfirmed%' BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(store.reconcile_push(expired, false).await.is_err());
        sqlx::query("DROP TRIGGER fail_reconcile")
            .execute(store.pool())
            .await?;
        assert!(store.reconcile_push(expired, false).await?);
        assert!(!store.push_proof_needed("first", "topic").await?);
        assert_eq!(store.activity_counts().await?.unresolved_pushes, 1);
        assert_eq!(store.prune_push_receipts().await?, 0);
        sqlx::query("UPDATE pending_pushes SET done_at=0")
            .execute(store.pool())
            .await?;
        assert_eq!(store.prune_push_receipts().await?, 2);
        write("first", Committed).await?;
        let next = store.pending_pushes().await?;
        assert_eq!(next.len(), 2);
        assert!(next.iter().all(|event| event.receipt == "next"));
        for event in &next {
            store.finish_push(event, Outcome::Filtered).await?;
        }
        write("removed", Prepared).await?;
        sqlx::query("UPDATE pending_pushes SET confirm_after=0")
            .execute(store.pool())
            .await?;
        let stale = &store.push_reservations().await?[0];
        with_request_actor(
            "admin".into(),
            store.stop_push("run", &session, &stale.grant_id),
        )
        .await?;
        assert!(!store.reconcile_push(stale, true).await?);
        sqlx::query("UPDATE users SET is_superadmin=0")
            .execute(store.pool())
            .await?;
        write("removed", Committed).await?;
        assert_eq!(store.activity_counts().await?.pending_pushes, 0);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn push_receipt_survives_restart_rollback_and_duplicate_delivery(
    ) -> Result<(), StoreError> {
        use pushes::{record, Outcome, Phase};
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        let session = trigger_admin(&store).await?;
        let rev = "a".repeat(40);
        let tip = "b".repeat(40);
        let digest = "a".repeat(64);
        let grant = with_request_actor(
            "admin".into(),
            store.enable_push(
                "run",
                &session,
                WorkflowPin {
                    branch: "main",
                    revision: &rev,
                    path: "ci.yml",
                    digest: &digest,
                },
                "topic",
            ),
        )
        .await?;
        assert!(store.push_watches("acme", "api", "other").await?.is_empty());
        let watches = store.push_watches("acme", "api", "admin").await?;
        assert_eq!(watches, [(grant.id, "topic".to_owned())]);
        let ids = [watches[0].0.clone()];
        let updates = std::collections::HashMap::from([("topic".to_owned(), (rev, tip.clone()))]);
        let receive = async |receipt: &str| {
            record(&path, &ids, receipt, "http", &updates, Phase::Prepared).await?;
            record(&path, &ids, receipt, "http", &updates, Phase::Committed).await
        };
        receive("one").await?;
        receive("one").await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let events = store.pending_pushes().await?;
        assert_eq!(events.len(), 1);
        let event = &events[0];
        let build = |key| CreateJobInput {
            run_id: "run",
            workflow_name: "ci.yml",
            job_key: key,
            trust_level: "presubmit",
            commands: r#"[["true"]]"#,
            needs: "[]",
            matrix: "{}",
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            runner_server_id: None,
            skipped: false,
            max_attempts: 1,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
        };
        let jobs = [("one", build("test")), ("two", build("build"))];
        let fire = || store.finish_push(event, Outcome::Queue(&jobs));
        sqlx::query("CREATE TRIGGER fail_push BEFORE INSERT ON audit_log WHEN NEW.event LIKE '%push.processed%' BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(fire().await.is_err());
        assert!(store.jobs_for_run("run").await?.is_empty());
        assert_eq!(store.pending_pushes().await?, events);
        sqlx::query("DROP TRIGGER fail_push")
            .execute(store.pool())
            .await?;
        let (a, b) = tokio::join!(fire(), fire());
        a?;
        b?;
        receive("one").await?;
        assert!(store.pending_pushes().await?.is_empty());
        let rows = store.jobs_for_run("run").await?;
        assert_eq!(rows.len(), 2);
        for job in rows {
            assert_eq!(job.push_oid.as_ref(), Some(&tip));
            assert_eq!(job.push_branch.as_deref(), Some("topic"));
            assert_manual_denied(&store, &job.id).await?;
        }
        receive("two").await?;
        receive("later").await?;
        let other = with_request_actor(
            "admin".into(),
            store.enable_push(
                "run",
                &session,
                WorkflowPin {
                    branch: "main",
                    revision: &tip,
                    path: "ci.yml",
                    digest: &digest,
                },
                "other",
            ),
        )
        .await?;
        let other_updates =
            std::collections::HashMap::from([("other".to_owned(), (tip.clone(), "c".repeat(40)))]);
        for phase in [Phase::Prepared, Phase::Committed] {
            record(
                &path,
                std::slice::from_ref(&other.id),
                "independent",
                "ssh",
                &other_updates,
                phase,
            )
            .await?;
        }
        let events = store.pending_pushes().await?;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].receipt, "two");
        assert_eq!(events[1].receipt, "independent");
        store.finish_push(&events[0], Outcome::Unavailable).await?;
        sqlx::query("UPDATE pending_pushes SET due=unixepoch()+60 WHERE receipt='two'")
            .execute(store.pool())
            .await?;
        assert_eq!(store.pending_pushes().await?, events[1..]);
        store.finish_push(&events[1], Outcome::Filtered).await?;
        for failures in 1..=5 {
            sqlx::query("UPDATE pending_pushes SET due=0 WHERE receipt='two'")
                .execute(store.pool())
                .await?;
            // A delayed success from the original sweep must not consume a new retry.
            store.finish_push(&events[0], Outcome::Filtered).await?;
            let next = store.pending_pushes().await?;
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].receipt, "two");
            assert_eq!(next[0].failures, failures);
            store.finish_push(&next[0], Outcome::Unavailable).await?;
        }
        assert_eq!(
            with_request_actor("admin".into(), store.push_grants("run", &session))
                .await?
                .iter()
                .find(|g| g.watch == "topic")
                .unwrap()
                .outcome
                .as_deref(),
            Some("unavailable")
        );
        let stale = &store.pending_pushes().await?[0];
        assert_eq!(stale.receipt, "later");
        sqlx::raw_sql("UPDATE users SET is_superadmin=0; UPDATE users SET is_superadmin=1;")
            .execute(store.pool())
            .await?;
        store.finish_push(stale, Outcome::Queue(&jobs)).await?;
        receive("three").await?;
        assert!(store.pending_pushes().await?.is_empty());
        assert_eq!(
            with_request_actor("admin".into(), store.push_grants("run", &session)).await?[0]
                .outcome
                .as_deref(),
            Some("revoked")
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn schedule_slot_is_atomic_across_restart_races_and_revocation() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        store.create_run("other", "task").await?;
        let session = trigger_admin(&store).await?;
        let rev = "1".repeat(40);
        let digest = "a".repeat(64);
        let pin = WorkflowPin {
            branch: "main",
            revision: &rev,
            path: "ci.yml",
            digest: &digest,
        };
        let start = |run| store.start_schedule(run, &session, pin, "*/5 * * * *");
        assert!(matches!(start("run").await, Err(StoreError::Forbidden)));
        let timer = with_request_actor("admin".into(), start("run")).await?;
        assert_eq!(timer.due.unwrap() % 300, 0);
        assert!(with_request_actor("admin".into(), start("other"))
            .await
            .is_err());
        sqlx::query("UPDATE workflow_schedules SET due=300")
            .execute(store.pool())
            .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let slot = &store.due_schedules().await?[0];
        let build = |key| CreateJobInput {
            run_id: "run",
            workflow_name: "ci.yml",
            job_key: key,
            trust_level: "periodic",
            commands: r#"[["true"]]"#,
            needs: "[]",
            matrix: "{}",
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            runner_server_id: None,
            skipped: false,
            max_attempts: 1,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
        };
        let left = [("a", build("l:a")), ("b", build("l:b"))];
        let right = [("c", build("r:a")), ("d", build("r:b"))];
        let tip = "2".repeat(40);
        sqlx::query("CREATE TRIGGER interrupt_schedule BEFORE INSERT ON jobs WHEN NEW.id='b' BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(store
            .fire_schedule(slot, Some((&tip, &left)))
            .await
            .is_err());
        assert!(store.jobs_for_run("run").await?.is_empty());
        assert_eq!(&store.due_schedules().await?[0], slot);
        sqlx::query("DROP TRIGGER interrupt_schedule")
            .execute(store.pool())
            .await?;
        let (a, b) = tokio::join!(
            store.fire_schedule(slot, Some((&tip, &left))),
            store.fire_schedule(slot, Some((&tip, &right)))
        );
        a?;
        b?;
        assert!(store.due_schedules().await?.is_empty());
        let rows = store.jobs_for_run("run").await?;
        assert_eq!(rows.len(), 2);
        for j in rows {
            assert_eq!(j.schedule_oid.as_ref(), Some(&tip));
            assert_eq!(j.scheduled_at, Some(300));
            assert_manual_denied(&store, &j.id).await?;
        }
        sqlx::query("UPDATE workflow_schedules SET due=600")
            .execute(store.pool())
            .await?;
        let second = &store.due_schedules().await?[0];
        store.fire_schedule(second, Some((&tip, &left))).await?;
        let timers = || with_request_actor("admin".into(), store.schedules("run", &session));
        assert_eq!(timers().await?[0].outcome.as_deref(), Some("busy"));
        sqlx::query("UPDATE workflow_schedules SET due=900")
            .execute(store.pool())
            .await?;
        let third = &store.due_schedules().await?[0];
        with_request_actor(
            "admin".into(),
            store.stop_schedule("run", &session, &slot.id),
        )
        .await?;
        let replacement = with_request_actor(
            "admin".into(),
            store.start_schedule("run", &session, pin, "*/5 * * * *"),
        )
        .await?;
        store.fire_schedule(third, None).await?;
        assert_eq!(timers().await?, [replacement]);
        sqlx::raw_sql("UPDATE users SET is_superadmin=0; UPDATE users SET is_superadmin=1;")
            .execute(store.pool())
            .await?;
        let revoked = &timers().await?[0];
        assert_eq!(revoked.outcome.as_deref(), Some("revoked"));
        assert!(revoked.due.is_none());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event LIKE '%schedule.tick%'"
            )
            .fetch_one(store.pool())
            .await?,
            2
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn pr_watch_commits_once_and_fences_old_scans() -> Result<(), StoreError> {
        use pr_watches::Scan;
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        let expired = trigger_admin(&store).await?;
        let pr = store
            .create_pull_request(
                "pr",
                None,
                &CreatePullRequestInput {
                    owner: "acme",
                    repository: "api",
                    title: "test",
                    body: "",
                    source_branch: "topic",
                    target_branch: None,
                },
            )
            .await?;
        let live = store.issue_password_session("admin", "unused").await?;
        let subscribe = |store: Store, pr: PullRequestRecord, session: String| async move {
            with_request_actor(
                "admin".into(),
                store.watch_pr(&pr, "run", "ci.yml", &"a".repeat(64), &session, false),
            )
            .await
        };
        let initial = subscribe(store.clone(), pr.clone(), expired.clone()).await?;
        let check = CheckSource {
            pr_id: pr.id.clone(),
            edit_revision: pr.edit_revision,
            source_oid: "source".into(),
            target_oid: "target".into(),
            path: "ci.yml".into(),
            batch: "batch".into(),
            publication: None,
            merge: None,
        };
        let jobs = [(
            "job",
            CreateJobInput {
                run_id: "run",
                workflow_name: "ci.yml",
                job_key: "batch:check",
                trust_level: "presubmit",
                commands: r#"[["true"]]"#,
                needs: "[]",
                matrix: "{}",
                env: "{}",
                step_env: "[]",
                required_labels: "[]",
                runner_server_id: None,
                skipped: false,
                max_attempts: 1,
                timeout_minutes: 30,
                workflow_timeout_minutes: 360,
            },
        )];
        let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(hash_token(&expired))
            .execute(&mut *lock)
            .await?;
        {
            let stop = with_request_actor(
                "admin".into(),
                store.stop_pr_watch("pr", &initial.id, &expired),
            );
            tokio::pin!(stop);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut stop)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(stop.await, Err(StoreError::Forbidden)));
        }
        with_request_actor("admin".into(), async {
            assert!(matches!(
                store.pr_watch("pr", &expired).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.stop_pr_watch("pr", &initial.id, &expired).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .workflow_checks(&pr, "source", "target", Some(&expired), false)
                    .await,
                Err(StoreError::Forbidden)
            ));
            let view = store
                .workflow_checks(&pr, "source", "target", Some(&live), false)
                .await?;
            assert_eq!(view.watch.flatten().as_ref(), Some(&initial));
            let mut stale = pr.clone();
            stale.edit_revision += 1;
            assert!(matches!(
                store
                    .workflow_checks(&stale, "source", "target", Some(&live), false)
                    .await,
                Err(StoreError::PullRequestChanged)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        for source in [
            WorkflowSource::RequestedCheck {
                check: &check,
                session: Some(&expired),
            },
            WorkflowSource::Check(&check),
        ] {
            assert!(matches!(
                with_request_actor("admin".into(), store.enqueue_workflow(&jobs, None, source))
                    .await,
                Err(StoreError::Forbidden)
            ));
        }
        sqlx::query("CREATE TRIGGER fail_receipt BEFORE INSERT ON audit_log WHEN NEW.event LIKE '%pr_watch.scan%' BEGIN SELECT RAISE(ABORT,'interrupt'); END")
            .execute(store.pool()).await?;
        assert!(store
            .finish_pr_scan(&initial, Scan::Matched(&check, &jobs))
            .await
            .is_err());
        assert!(store.jobs_for_run("run").await?.is_empty());
        sqlx::query("DROP TRIGGER fail_receipt")
            .execute(store.pool())
            .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.due_pr_watches().await?, [initial]);
        let cursor = store.due_pr_watches().await?.pop().unwrap();
        tokio::try_join!(
            store.finish_pr_scan(&cursor, Scan::Matched(&check, &jobs)),
            store.finish_pr_scan(&cursor, Scan::Matched(&check, &jobs))
        )?;
        assert_eq!(store.jobs_for_run("run").await?.len(), 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event LIKE '%pr_watch.scan%'"
            )
            .fetch_one(store.pool())
            .await?,
            1
        );
        let current = with_request_actor("admin".into(), store.pr_watch("pr", &live))
            .await?
            .unwrap();
        assert_eq!(current.source_oid.as_deref(), Some("source"));
        assert_eq!(current.outcome.as_deref(), Some("queued"));
        with_request_actor(
            "admin".into(),
            store.stop_pr_watch("pr", &current.id, &live),
        )
        .await?;
        assert!(matches!(
            subscribe(store.clone(), pr.clone(), expired).await,
            Err(StoreError::Forbidden)
        ));
        let next = subscribe(store.clone(), pr.clone(), live.clone()).await?;
        store.finish_pr_scan(&cursor, Scan::Changed).await?;
        store
            .finish_pr_scan(&next, Scan::Matched(&check, &jobs))
            .await?;
        let existing = with_request_actor("admin".into(), store.pr_watch("pr", &live))
            .await?
            .unwrap();
        assert_eq!(existing.outcome.as_deref(), Some("existing"));
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            subscribe(store.clone(), pr.clone(), live.clone()).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.workflow_checks(&pr, "source", "target", Some(&live), false)
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        let owner = issue_owner(&store).await;
        with_request_actor("owner".into(), async {
            assert_eq!(
                store
                    .workflow_checks(&pr, "source", "target", Some(&owner), false)
                    .await?
                    .dispatch,
                "forbidden"
            );
            assert!(store.pr_watch("pr", &owner).await?.is_none());
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES('org','Shadow','acme')")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                store
                    .workflow_checks(&pr, "source", "target", Some(&owner), true)
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.pr_watch("pr", &owner).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.stop_pr_watch("pr", &existing.id, &owner).await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        let new = subscribe(store.clone(), pr, live.clone()).await?;
        store.finish_pr_scan(&new, Scan::Superseded).await?;
        for count in 0..=5 {
            sqlx::query("UPDATE pr_watches SET due=0")
                .execute(store.pool())
                .await?;
            let due = store.due_pr_watches().await?.pop().unwrap();
            assert_eq!(due.failures, count);
            store.finish_pr_scan(&due, Scan::Unavailable).await?;
        }
        let paused = with_request_actor("admin".into(), store.pr_watch("pr", &live))
            .await?
            .unwrap();
        assert_eq!(paused.outcome.as_deref(), Some("unavailable"));
        assert!(paused.due.is_none());
        sqlx::query("UPDATE pull_requests SET state='merged'")
            .execute(store.pool())
            .await?;
        assert!(
            with_request_actor("admin".into(), store.pr_watch("pr", &live))
                .await?
                .is_none()
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn manual_workflow_receipt_survives_races_and_restart() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        let session = trigger_admin(&store).await?;
        let expired = store.issue_password_session("admin", "unused").await?;
        let request = ManualWorkflow {
            request_id: "a".repeat(32),
            branch: "main".into(),
            revision: "1".repeat(40),
            path: "ci.yml".into(),
        };
        let build = |key| CreateJobInput {
            run_id: "run",
            workflow_name: "ci.yml",
            job_key: key,
            trust_level: "presubmit",
            commands: r#"[["true"]]"#,
            needs: "[]",
            matrix: "{}",
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            runner_server_id: None,
            skipped: false,
            max_attempts: 1,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
        };
        let left = [("a", build("l:a")), ("b", build("l:b"))];
        let right = [("c", build("r:a")), ("d", build("r:b"))];
        with_request_actor("admin".into(), async {
            let source = |batch, session| WorkflowSource::Manual {request: &request, batch, session};
            let first = source("l", &session);
            let second = source("r", &session);
            store.check_workflow_access("run", None, &expired).await?;
            store.revoke_session(&expired).await?;
            assert!(matches!(store.check_workflow_access("run",None,&expired).await, Err(StoreError::Forbidden)));
            assert!(matches!(store.enqueue_workflow(&left,None,source("l",&expired)).await, Err(StoreError::Forbidden)));
            sqlx::query("CREATE TRIGGER interrupt_graph BEFORE INSERT ON dispatched_jobs WHEN NEW.job_id='b' BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
            assert!(store.enqueue_workflow(&left,None,first).await.is_err());
            assert!(store.jobs_for_run("run").await?.is_empty());
            assert!(request.receipt(&store,"run",None,&session).await?.is_none());
            sqlx::query("DROP TRIGGER interrupt_graph").execute(store.pool()).await?;
            let (a,b)=tokio::try_join!(store.enqueue_workflow(&left,None,first),store.enqueue_workflow(&right,None,second))?;
            assert_eq!(a.len(),2);
            assert_eq!(serde_json::to_value(a).unwrap(),serde_json::to_value(b).unwrap());
            assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log WHERE event LIKE '%workflow_dispatch%'").fetch_one(store.pool()).await?,1);
            store.pool.close().await;
            let reopened=Store::connect(&path).await?;
            assert!(matches!(request.receipt(&reopened,"run",None,&expired).await,Err(StoreError::Forbidden)));
            assert!(matches!(reopened.enqueue_workflow(&right,None,source("r",&expired)).await,Err(StoreError::Forbidden)));
            let items=request.receipt(&reopened,"run",None,&session).await?.unwrap();
            assert_eq!(items.len(),2);
            assert!(items.iter().all(|j|j.dispatch_oid.as_ref()==Some(&request.revision)));
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'").execute(reopened.pool()).await?;
            assert!(matches!(request.receipt(&reopened,"run",None,&session).await,Err(StoreError::Forbidden)));
            reopened.pool.close().await;
            Ok::<_,StoreError>(())
        }).await?;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn workflow_graph_is_atomic_across_conflicts_and_matrix_dependencies(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 4).await;
        let job = CreateJobInput {
            skipped: false,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
            run_id: "run",
            workflow_name: "CI",
            job_key: "build[os=a]",
            needs: "[]",
            matrix: r#"{"os":"a"}"#,
            commands: r#"[["true"]]"#,
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            trust_level: "presubmit",
            runner_server_id: None,
            max_attempts: 1,
        };
        let graph = [
            ("a", job.clone()),
            (
                "b",
                CreateJobInput {
                    job_key: "build[os=b]",
                    matrix: r#"{"os":"b"}"#,
                    ..job
                },
            ),
            (
                "test",
                CreateJobInput {
                    job_key: "test",
                    needs: r#"["build"]"#,
                    matrix: "{}",
                    ..job
                },
            ),
        ];
        let expired = trigger_admin(&store).await?;
        let live = store.issue_password_session("admin", "unused").await?;
        let direct = |session| WorkflowSource::Direct { session };
        let (a,b) = with_request_actor("admin".into(), async {
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?").bind(hash_token(&expired)).execute(&mut *lock).await?;
            let submission = store.enqueue_workflow(&graph, None, direct(Some(&expired)));
            tokio::pin!(submission);
            assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut submission).await.is_err());
            lock.commit().await?;
            assert!(matches!(submission.await, Err(StoreError::Forbidden)));
            for token in [None, Some(expired.as_str())] {
                assert!(matches!(store.visible_jobs("run", token).await, Err(StoreError::Forbidden)));
                assert!(matches!(store.job_history("run", token, &JobQuery::default()).await, Err(StoreError::Forbidden)));
            }
            let source = direct(Some(&live));
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'").execute(store.pool()).await?;
            assert!(matches!(store.enqueue_workflow(&graph,None,source).await, Err(StoreError::Forbidden)));
            assert!(matches!(store.visible_jobs("run", Some(&live)).await, Err(StoreError::Forbidden)));
            sqlx::raw_sql("UPDATE users SET is_superadmin=1 WHERE id='admin';
                CREATE TRIGGER fail_direct BEFORE INSERT ON audit_log WHEN NEW.event->>'$.trigger'='direct' BEGIN SELECT RAISE(ABORT,'interrupt'); END;")
                .execute(store.pool()).await?;
            assert!(store.enqueue_workflow(&graph,None,source).await.is_err());
            assert!(store.visible_jobs("run", Some(&live)).await?.items.is_empty());
            sqlx::query("DROP TRIGGER fail_direct").execute(store.pool()).await?;
            Ok::<_,StoreError>(tokio::join!(store.enqueue_workflow(&graph,None,source), store.enqueue_workflow(&graph,None,source)))
        }).await?;
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log WHERE event->>'$.trigger'='direct' AND event->>'$.actor'='admin' AND json_array_length(event,'$.jobs')=3").fetch_one(store.pool()).await?,1);
        assert!(matches!(
            (&a, &b),
            (Ok(_), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(_))
        ));
        let created = a.or(b)?;
        assert_eq!(
            created.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "test"]
        );
        let conflict = [
            (
                "new",
                CreateJobInput {
                    job_key: "first",
                    ..job
                },
            ),
            (
                "last",
                CreateJobInput {
                    job_key: "test",
                    ..job
                },
            ),
        ];
        assert!(matches!(
            store.create_jobs_for(&conflict, None).await,
            Err(StoreError::Conflict)
        ));
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.jobs_for_run("run").await?.len(), 3);
        assert_eq!(store.queued_jobs(10).await?.len(), 2);
        for id in ["a", "b"] {
            assert!(matches!(
                store.claim_job("test").await,
                Err(StoreError::InvalidTransition(_))
            ));
            store.claim_job(id).await?;
            store.finish_job_attempt(id, 1, true, None).await?;
        }
        store.claim_job("test").await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn job_logs_keep_claim_numbers_across_retry_and_restart() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 1).await;
        sqlx::query(r#"INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,max_attempts,workflow_deadline,auto_assign)
            VALUES('j','run','CI','build','[["true"]]','presubmit',2,unixepoch()+3600,1)"#).execute(store.pool()).await?;

        let first = store.claim_job("j").await?;
        let failure = store
            .append_job_log("j", first.attempts, "stderr", "failed")
            .await?;
        assert_eq!((failure.sequence, failure.attempt), (0, Some(1)));
        let queued = store
            .finish_job_attempt("j", first.attempts, false, Some("failed"))
            .await?;
        assert_eq!(queued.state, "queued");
        let second = store.claim_job("j").await?;
        assert_eq!(second.attempts, 2);
        assert_eq!(first.runner_server_id, second.runner_server_id);
        for stale in [-1, 0, first.attempts] {
            assert!(matches!(
                store.append_job_log("j", stale, "stdout", "late").await,
                Err(StoreError::Conflict)
            ));
        }
        let retry = store
            .append_job_log("j", second.attempts, "system", "retry")
            .await?;
        let output = store
            .append_job_log("j", second.attempts, "stdout", "done")
            .await?;
        assert_eq!((retry.sequence, retry.attempt), (1, Some(2)));
        assert_eq!((output.sequence, output.attempt), (2, Some(2)));
        store
            .finish_job_attempt("j", second.attempts, true, None)
            .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let reader = ReplayReader::capture(None)?;
        for record in [failure, retry, output] {
            assert_eq!(store.job_log("j", record.sequence).await?, record);
            assert_eq!(
                store
                    .job_log_page("j", record.sequence - 1, 1, &reader)
                    .await?,
                vec![record]
            );
        }
        assert!(store.job_logs("j", 2).await?.is_empty());
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn job_logs_leave_old_writes_unattributed_across_upgrades() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 1).await;
        sqlx::query(r#"INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,workflow_deadline,auto_assign)
            VALUES('j','run','CI','build','[["true"]]','presubmit',unixepoch()+3600,1)"#).execute(store.pool()).await?;
        store.claim_job("j").await?;
        // Even with exactly one known assignment, legacy output stays unknown.
        sqlx::raw_sql(
            "ALTER TABLE job_logs DROP COLUMN attempt;
            INSERT INTO job_logs(job_id,sequence,stream,content) VALUES('j',0,'stdout','legacy');",
        )
        .execute(store.pool())
        .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let legacy = store.job_log("j", 0).await?;
        assert_eq!(legacy.attempt, None);
        assert_eq!(
            serde_json::to_value(&legacy).unwrap().get("attempt"),
            Some(&serde_json::Value::Null)
        );
        let known = store.append_job_log("j", 1, "stdout", "known").await?;
        assert_eq!(known.attempt, Some(1));
        // A downgraded writer still inserts by column name, omitting attempt.
        sqlx::query("INSERT INTO job_logs(job_id,sequence,stream,content) VALUES('j',2,'stdout','downgraded')")
            .execute(store.pool()).await?;
        store.finish_job_attempt("j", 1, true, None).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let downgraded = store.job_log("j", 2).await?;
        assert_eq!(downgraded.attempt, None);
        assert_eq!(
            store.job_logs("j", -1).await?,
            vec![legacy, known, downgraded]
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn expired_job_logs_resume_without_reusing_sequences() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 2).await;
        // Upgrade a database containing a long completed log and an active job.
        sqlx::raw_sql(r#"DROP TRIGGER schedule_log_expiry;
            DROP TABLE job_log_retention;
            INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,commands,attempts,max_attempts,auto_assign,finished_at)
            SELECT value,'run','CI',value,'presubmit',value,'[["true"]]',1,3,1,datetime('now','-3 days')
            FROM json_each('["cancelled","running","failed"]');
            INSERT INTO job_logs(job_id,sequence,stream,content)
            WITH RECURSIVE seq(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM seq WHERE i<39)
            SELECT id,i,'stdout','old' FROM seq,jobs;
            UPDATE jobs SET finished_at=datetime('now','-12 hours') WHERE id='failed';"#)
            .execute(store.pool()).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert!(store.maintain_job_logs(3651).await.is_err());
        assert!(!store.maintain_job_logs(0).await?);
        assert!(!store.maintain_job_logs(4).await?);
        sqlx::query("CREATE TRIGGER interrupt_expiry BEFORE INSERT ON audit_log WHEN NEW.event->>'$.kind'='job.logs_expired'
            BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
        assert!(store.maintain_job_logs(1).await.is_err());
        assert_eq!(store.job_logs("cancelled", -1).await?.len(), 40);
        sqlx::query("DROP TRIGGER interrupt_expiry")
            .execute(store.pool())
            .await?;
        let before = store.job("cancelled").await?;
        assert!(store.maintain_job_logs(1).await?);
        assert_eq!(store.job("cancelled").await?, before);
        for id in ["running", "failed"] {
            assert_eq!(store.job_logs(id, -1).await?.len(), 40);
        }
        let logs = store.job_logs("cancelled", -1).await?;
        assert_eq!(logs.len(), 1);
        assert_eq!((logs[0].sequence, logs[0].stream.as_str()), (40, "expired"));
        assert_eq!(logs[0].attempt, None);
        assert_eq!(store.job_log("cancelled", 40).await?, logs[0]);
        assert_eq!(
            store
                .job_log_page("cancelled", 39, 16, &ReplayReader::capture(None)?)
                .await?,
            logs
        );
        assert!(store.job_logs("cancelled", 40).await?.is_empty());
        assert!(matches!(
            store.job_log("cancelled", 39).await,
            Err(StoreError::NotFound)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM job_logs WHERE job_id='cancelled'")
                .fetch_one(store.pool())
                .await?,
            25
        );
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        store.retry_job("cancelled").await?;
        store.claim_job("cancelled").await?;
        assert!(store
            .append_job_log("cancelled", 1, "stdout", "late")
            .await
            .is_err());
        assert!(store
            .append_job_log("cancelled", 2, "expired", "")
            .await
            .is_err());
        let fresh = store
            .append_job_log("cancelled", 2, "stdout", "new")
            .await?;
        assert_eq!((fresh.sequence, fresh.attempt), (41, Some(2)));
        store.finish_job_attempt("cancelled", 2, true, None).await?;
        assert!(store.maintain_job_logs(0).await?);
        assert!(!store.maintain_job_logs(0).await?);
        assert_eq!(store.job_logs("cancelled", 40).await?, vec![fresh]);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM job_logs WHERE job_id='cancelled'")
                .fetch_one(store.pool())
                .await?,
            2
        );
        sqlx::query("UPDATE jobs SET finished_at=datetime('now','-1 day') WHERE id='cancelled'")
            .execute(store.pool())
            .await?;
        let (a, b) = tokio::join!(store.maintain_job_logs(1), store.maintain_job_logs(1));
        assert!(!a? && !b?);
        let logs = store.job_logs("cancelled", -1).await?;
        assert_eq!(logs.len(), 1);
        assert_eq!((logs[0].sequence, logs[0].attempt), (42, None));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event->>'$.kind'='job.logs_expired'"
            )
            .fetch_one(store.pool())
            .await?,
            2
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn retry_group_fences_siblings_and_rolls_back_with_audit() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        store.create_run("run", "task").await?;
        ready_worker(&store, "worker", 4).await;
        let input = CreateJobInput {
            run_id: "run",
            workflow_name: "CI",
            job_key: "build[os=a]",
            skipped: false,
            trust_level: "presubmit",
            commands: r#"[["true"]]"#,
            needs: "[]",
            matrix: "{}",
            env: "{}",
            step_env: "[]",
            required_labels: "[]",
            runner_server_id: None,
            max_attempts: 2,
            timeout_minutes: 30,
            workflow_timeout_minutes: 60,
        };
        let graph = [
            ("a", input.clone()),
            (
                "b",
                CreateJobInput {
                    job_key: "build[os=b]",
                    ..input
                },
            ),
            (
                "c",
                CreateJobInput {
                    job_key: "lint",
                    ..input
                },
            ),
            (
                "d",
                CreateJobInput {
                    job_key: "report",
                    needs: r#"["build"]"#,
                    ..input
                },
            ),
        ];
        let created = store.create_jobs_for(&graph, None).await?;
        // The same workflow name and matrix prefix cannot join another graph.
        store
            .create_job(
                "other",
                &CreateJobInput {
                    job_key: "build[os=c]",
                    ..input
                },
            )
            .await?;
        store.cancel_job("other").await?;
        store.claim_job("a").await?;
        store.append_job_log("a", 1, "stdout", "first").await?;
        let timed_out = store
            .finish_job_attempt("a", 1, false, Some("job timeout"))
            .await?;
        store.cancel_job("b").await?;
        let preview = store.preview_group_retry("a", None).await?;
        assert_eq!((preview.expected.len(), preview.targets.len()), (4, 2));
        let session = trigger_admin(&store).await?;
        let other = store.issue_password_session("admin", "unused").await?;
        with_request_actor("admin".into(), async {
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&session))
                .execute(&mut *lock)
                .await?;
            let retry = store.retry_group("a", &preview.expected, None, Some(&session));
            tokio::pin!(retry);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut retry)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(retry.await, Err(StoreError::Forbidden)));
            for token in [Some(session.as_str()), None] {
                assert!(matches!(
                    store.job_detail("a", token).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.preview_group_retry("a", token).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.control_job("c", JobAction::Cancel, 0, token).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store
                        .control_job(
                            "a",
                            JobAction::Retry { force: true },
                            timed_out.state_version,
                            token
                        )
                        .await,
                    Err(StoreError::Forbidden)
                ));
            }
            assert_eq!(store.job_detail("a", Some(&other)).await?, timed_out);
            assert_eq!(
                store.preview_group_retry("a", Some(&other)).await?.expected,
                preview.expected
            );
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                store
                    .retry_group("a", &preview.expected, None, Some(&other))
                    .await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        store.claim_job("c").await?;
        store.finish_job_attempt("c", 1, true, None).await?;
        assert!(store
            .retry_group("a", &preview.expected, None, None)
            .await
            .is_err());
        let expected = store.preview_group_retry("a", None).await?.expected;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let ids = ["a".to_string(), "b".to_string()];
        let retry = || store.retry_group("a", &expected, Some(&ids), None);
        assert!(store
            .retry_group("a", &expected[..3], None, None)
            .await
            .is_err());
        assert!(matches!(
            store
                .retry_group("a", &expected, Some(&ids[..1]), None)
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert_eq!(store.job("a").await?, timed_out);
        sqlx::query("UPDATE jobs SET attempts=max_attempts WHERE id='b'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            retry().await,
            Err(StoreError::InvalidTransition(_))
        ));
        sqlx::raw_sql("UPDATE jobs SET attempts=0 WHERE id='b';
            CREATE TRIGGER interrupt_retry BEFORE INSERT ON audit_log WHEN NEW.event->>'$.kind'='workflow.retry'
            BEGIN SELECT RAISE(ABORT,'interrupted'); END;").execute(store.pool()).await?;
        assert!(matches!(retry().await, Err(StoreError::Database(_))));
        assert_eq!(store.job("a").await?, timed_out);
        assert_eq!(store.job("b").await?.state, "cancelled");
        sqlx::query("DROP TRIGGER interrupt_retry")
            .execute(store.pool())
            .await?;
        let (a, b) = tokio::join!(retry(), retry());
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(a.or(b)?.len(), 2);
        assert_eq!(store.job("other").await?.state, "cancelled");
        assert_eq!(store.job("c").await?.state, "succeeded");
        assert_eq!(store.job("d").await?, created[3]);
        assert_eq!(store.job_logs("a", -1).await?[0].content, "first");
        assert_eq!(
            store.job("a").await?.workflow_deadline,
            created[0].workflow_deadline
        );
        assert_eq!(store.claim_job("a").await?.attempts, 2);
        store.finish_job_attempt("a", 2, true, None).await?;
        assert!(store.claim_job("d").await.is_err());
        store.claim_job("b").await?;
        store.finish_job_attempt("b", 1, true, None).await?;
        store.claim_job("d").await?;
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log WHERE event->>'$.kind' IN ('workflow.retry','job.retry')").fetch_one(store.pool()).await?,3);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn workflow_jobs_have_validated_lifecycle() {
        let path = std::env::temp_dir().join(format!("jewel-jobs-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "workflow",
                    description: "persist jobs",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        let mut graph = store
            .create_jobs_for(
                &[
                    (
                        "job-build",
                        CreateJobInput {
                            skipped: false,
                            timeout_minutes: 30,
                            workflow_timeout_minutes: 360,
                            run_id: &run.id,
                            workflow_name: "CI",
                            job_key: "build",
                            needs: "[]",
                            matrix: r#"{"os":"linux"}"#,
                            commands: r#"[["echo","build"]]"#,
                            env: r#"{}"#,
                            step_env: r#"[]"#,
                            trust_level: "presubmit",
                            runner_server_id: None,
                            max_attempts: 3,
                            required_labels: "[]",
                        },
                    ),
                    (
                        "job-test",
                        CreateJobInput {
                            skipped: false,
                            timeout_minutes: 30,
                            workflow_timeout_minutes: 360,
                            run_id: &run.id,
                            workflow_name: "CI",
                            job_key: "test[os=linux]",
                            needs: r#"["build"]"#,
                            matrix: r#"{"os":"linux"}"#,
                            commands: r#"[["echo","test"]]"#,
                            env: r#"{}"#,
                            step_env: r#"[]"#,
                            trust_level: "presubmit",
                            runner_server_id: None,
                            max_attempts: 3,
                            required_labels: "[]",
                        },
                    ),
                ],
                None,
            )
            .await
            .unwrap();
        let job = graph.pop().unwrap();
        let build = graph.pop().unwrap();
        assert_eq!(job.state, "queued");
        assert!(store.queued_jobs(1).await.unwrap().is_empty());
        assert!(store.claim_job(&build.id).await.is_err());
        ready_worker(&store, "worker", 1).await;
        assert_eq!(store.queued_jobs(1).await.unwrap()[0].id, build.id);
        assert!(matches!(
            store.update_job_state(&job.id, "running", None).await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert_eq!(
            store
                .update_job_state(&build.id, "running", None)
                .await
                .unwrap()
                .state,
            "running"
        );
        assert!(matches!(
            store.update_job_state(&build.id, "queued", None).await,
            Err(StoreError::InvalidTransition(_))
        ));
        store
            .update_job_state(&build.id, "succeeded", None)
            .await
            .unwrap();
        assert_eq!(
            store
                .update_job_state(&job.id, "running", None)
                .await
                .unwrap()
                .state,
            "running"
        );
        let finished = store
            .update_job_state(&job.id, "succeeded", None)
            .await
            .unwrap();
        assert!(finished.started_at.is_some());
        assert!(finished.finished_at.is_some());
        assert_eq!(store.jobs_for_run(&run.id).await.unwrap().len(), 2);
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn jobs_enforce_worker_serialization_and_retry_budget() {
        let path =
            std::env::temp_dir().join(format!("jewel-job-policy-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "jobs",
                    description: "policy",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 1,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        let worker = store
            .create_server(
                "worker-1",
                &CreateServerInput {
                    name: "worker",
                    host: "127.0.0.1",
                    port: 22,
                    user: "jewel",
                    role: "worker",
                    region: "test",
                    host_key_confirmed: true,
                    host_key_fingerprint: "SHA256:test",
                    labels: "[\"linux\"]",
                    capacity: 1,
                },
            )
            .await
            .unwrap();
        assert_eq!(worker.status, "pending");
        let first_input = CreateJobInput {
            skipped: false,
            timeout_minutes: 30,
            workflow_timeout_minutes: 360,
            run_id: &run.id,
            workflow_name: "CI",
            job_key: "first",
            needs: "[]",
            matrix: "{}",
            commands: "[[\"echo\",\"ok\"]]",
            env: "{\"TOKEN\":\"secret\"}",
            step_env: "[]",
            trust_level: "presubmit",
            runner_server_id: Some("worker-1"),
            max_attempts: 2,
            required_labels: "[]",
        };
        let second_input = CreateJobInput {
            job_key: "second",
            ..first_input
        };
        let blocked = store
            .create_job(
                "blocked",
                &CreateJobInput {
                    job_key: "blocked",
                    required_labels: r#"["gpu"]"#,
                    ..first_input
                },
            )
            .await
            .unwrap();
        let first = store.create_job("job-1", &first_input).await.unwrap();
        let second = store.create_job("job-2", &second_input).await.unwrap();
        assert!(store.claim_job(&first.id).await.is_err());
        store
            .update_server_status(&worker.id, "ready")
            .await
            .unwrap();
        assert!(store.queued_jobs(10).await.unwrap().is_empty());
        assert!(store.claim_job(&first.id).await.is_err());
        let legacy = serde_json::json!({"bubblewrap":true,"user_namespace":true,"job_sandbox":1});
        store
            .record_server_probe(
                &store.server(&worker.id).await.unwrap(),
                None,
                Ok((&legacy, &serde_json::Value::Null)),
            )
            .await
            .unwrap();
        assert!(store.claim_job(&first.id).await.is_err());
        assert_eq!(store.job(&first.id).await.unwrap().attempts, 0);
        for trust_level in ["periodic", "postsubmit"] {
            store
                .create_job(
                    trust_level,
                    &CreateJobInput {
                        trust_level,
                        job_key: trust_level,
                        ..first_input
                    },
                )
                .await
                .unwrap();
            assert!(store.claim_job(trust_level).await.is_err());
            store.cancel_job(trust_level).await.unwrap();
        }
        isolated_worker(&store, &worker.id).await;
        assert!(store.claim_job(&blocked.id).await.is_err());
        assert_eq!(store.queued_jobs(1).await.unwrap()[0].id, first.id);
        assert_eq!(store.claim_job(&first.id).await.unwrap().attempts, 1);
        assert!(matches!(
            store.claim_job(&second.id).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            store
                .finish_job_attempt(&first.id, 1, false, Some("failed"))
                .await
                .unwrap()
                .state,
            "queued"
        );
        assert_eq!(store.claim_job(&second.id).await.unwrap().attempts, 1);
        assert_eq!(
            store
                .finish_job_attempt(&second.id, 1, true, None)
                .await
                .unwrap()
                .state,
            "succeeded"
        );
        assert_eq!(store.claim_job(&first.id).await.unwrap().attempts, 2);
        assert!(store.heartbeat_job(&first.id, 1).await.is_err());
        assert!(store.issue_job_git_token(&first.id, 1, 60).await.is_err());
        assert!(store
            .append_job_log(&first.id, 1, "stdout", "stale")
            .await
            .is_err());
        assert!(store
            .finish_job_attempt(&first.id, 1, true, None)
            .await
            .is_err());
        assert_eq!(
            store
                .append_job_log(&first.id, 2, "stdout", "current")
                .await
                .unwrap()
                .sequence,
            0
        );
        assert_eq!(
            store
                .finish_job_attempt(&first.id, 2, false, Some("failed twice"))
                .await
                .unwrap()
                .state,
            "failed"
        );
        let automatic = store
            .create_job(
                "job-auto",
                &CreateJobInput {
                    job_key: "automatic",
                    runner_server_id: None,
                    required_labels: r#"["linux"]"#,
                    ..first_input
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .claim_job(&automatic.id)
                .await
                .unwrap()
                .runner_server_id
                .as_deref(),
            Some("worker-1")
        );
        store
            .finish_job_attempt(&automatic.id, 1, false, None)
            .await
            .unwrap();
        store
            .update_server_status("worker-1", "offline")
            .await
            .unwrap();
        ready_worker(&store, "worker-2", 2).await;
        for key in ["a", "b"] {
            store
                .create_job(
                    key,
                    &CreateJobInput {
                        job_key: key,
                        runner_server_id: Some("worker-2"),
                        ..first_input
                    },
                )
                .await
                .unwrap();
        }
        let retry = store.claim_job(&automatic.id).await.unwrap();
        assert_eq!(retry.runner_server_id.as_deref(), Some("worker-2"));
        let (a, b) = tokio::join!(store.claim_job("a"), store.claim_job("b"));
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(store.queued_jobs(16).await.unwrap().is_empty());
        let active = a.or(b).unwrap();
        let limited = store
            .finish_job_attempt(&active.id, 1, false, Some("workspace limit"))
            .await
            .unwrap();
        assert_eq!(limited.state, "failed");
        assert!(limited.attempts < limited.max_attempts);
        assert_eq!(store.retry_job(&active.id).await.unwrap().state, "queued");
        assert!(matches!(
            store.retry_job(&first.id).await,
            Err(StoreError::InvalidTransition(_))
        ));
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn job_git_token_is_scoped_and_expires() {
        let path =
            std::env::temp_dir().join(format!("jewel-job-token-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "checkout",
                    description: "checkout",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 1,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        let job = store
            .create_job(
                "job-1",
                &CreateJobInput {
                    skipped: false,
                    timeout_minutes: 30,
                    workflow_timeout_minutes: 360,
                    run_id: &run.id,
                    workflow_name: "CI",
                    job_key: "build",
                    needs: "[]",
                    matrix: "{}",
                    commands: "[[\"echo\",\"ok\"]]",
                    env: "{}",
                    step_env: "[]",
                    trust_level: "presubmit",
                    runner_server_id: None,
                    max_attempts: 1,
                    required_labels: "[]",
                },
            )
            .await
            .unwrap();
        assert!(store.issue_job_git_token(&job.id, 0, 60).await.is_err());
        ready_worker(&store, "worker", 1).await;
        store.claim_job(&job.id).await.unwrap();
        let token = store.issue_job_git_token(&job.id, 1, 60).await.unwrap();
        assert!(store
            .job_git_token_allows(&token, "acme", "api")
            .await
            .unwrap());
        assert!(!store
            .job_git_token_allows(&token, "acme", "other")
            .await
            .unwrap());
        store.revoke_job_git_token(&token).await.unwrap();
        assert!(!store
            .job_git_token_allows(&token, "acme", "api")
            .await
            .unwrap());
        let token = store.issue_job_git_token(&job.id, 1, 60).await.unwrap();
        store.cancel_job(&job.id).await.unwrap();
        assert!(!store
            .job_git_token_allows(&token, "acme", "api")
            .await
            .unwrap());
        remove_fixture(store, path).await;
    }

    fn responses_profile<'a>(name: &'a str, scope: &'a str) -> CreateModelProfileInput<'a> {
        CreateModelProfileInput {
            name,
            scope,
            protocol: "openai_responses",
            model: "coder",
            base_url: "http://localhost",
            harness: "minimal@1",
            adaptation_status: "unadapted",
            api_key_last4: "",
            api_key_ciphertext: "",
        }
    }

    #[tokio::test]
    async fn responses_requires_new_registration_across_upgrade_and_rollback(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        // Recreate the previous schema and its free-form protocol registrations.
        sqlx::raw_sql("DROP VIEW run_gateway_models_v2;
            DROP VIEW personal_coders_v2;
            DROP VIEW eligible_models_v2;
            DROP VIEW supported_model_profiles_v2;
            DROP TABLE responses_registrations;
            UPDATE model_profiles SET protocol='anthropic' WHERE id='critic';
            INSERT INTO model_profiles(id,name,base_url,model,protocol,scope,harness,adaptation_status)
            VALUES('old','old','url','m','openai_responses','instance','minimal@1','unadapted');")
            .execute(store.pool()).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        store.create_run("unbound", "task").await?;
        assert!(!store.responses_enabled("old").await?);
        assert!(matches!(
            store
                .create_model_profile("old", &responses_profile("old", "instance"))
                .await,
            Err(StoreError::Conflict)
        ));
        store
            .create_model_profile("new", &responses_profile("new", "instance"))
            .await?;
        let pinned = store
            .set_repository_models("acme", "api", "new", Some("critic"), "admin")
            .await?;
        store.create_run("pinned", "task").await?;
        let token = issue_gateway_token_for_test(&store, "new", "pinned").await;
        // A rolled-back binary can still use both original protocols, but cannot
        // authorize Responses even for an existing token or an unbound Run.
        let legacy: Vec<(String, String)> = sqlx::query_as(
            "SELECT run_id,model_id FROM run_gateway_models ORDER BY run_id,model_id",
        )
        .fetch_all(store.pool())
        .await?;
        assert_eq!(
            legacy,
            [
                ("pinned".to_owned(), "critic".to_owned()),
                ("unbound".to_owned(), "critic".to_owned()),
                ("unbound".to_owned(), "model".to_owned()),
            ]
        );
        sqlx::query("INSERT INTO model_profiles(id,name,base_url,model,protocol,scope,harness,adaptation_status)
            VALUES('rollback','rollback','url','m','openai_responses','instance','minimal@1','unadapted')")
            .execute(store.pool()).await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        for id in ["old", "rollback", "model", "critic", "missing"] {
            assert!(!store.responses_enabled(id).await?);
        }
        assert!(store.responses_enabled("new").await?);
        let allowed: Vec<String> = sqlx::query_scalar(
            "SELECT model_id FROM run_gateway_models_v2 WHERE run_id='unbound' ORDER BY model_id",
        )
        .fetch_all(store.pool())
        .await?;
        assert_eq!(allowed, ["critic", "model", "new"]);
        for id in ["old", "rollback"] {
            assert!(matches!(
                store
                    .set_repository_models("acme", "api", id, None, "admin")
                    .await,
                Err(StoreError::InvalidValue(_))
            ));
        }
        assert_eq!(store.run_models("pinned").await?, pinned);
        assert_eq!(
            store
                .gateway_profile(&token, "pinned", "new")
                .await?
                .protocol,
            "openai_responses"
        );
        store
            .reserve_gateway_request(&token, "pinned", "new", 4, 100)
            .await?;
        assert!(matches!(
            store
                .reserve_gateway_request(&token, "pinned", "new", 4, 1)
                .await,
            Err(StoreError::Conflict)
        ));
        // Losing the registration must fail closed even with an unexpired token.
        sqlx::query("DELETE FROM responses_registrations WHERE model_id='new'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.gateway_profile(&token, "pinned", "new").await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store
                .reserve_gateway_request(&token, "pinned", "new", 4, 0)
                .await,
            Err(StoreError::Forbidden)
        ));
        assert_eq!(store.gateway_token("token-1").await?.request_count, 1);
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn responses_respects_scope_and_personal_revocation() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let admin = trigger_admin(&store).await?;
        let owner = issue_owner(&store).await;
        for (id, scope) in [
            ("shared", "repository:acme/api"),
            ("other", "repository:acme/elsewhere"),
            ("private", "personal:owner"),
        ] {
            with_request_actor(
                "admin".into(),
                store.register_model_profile(id, &responses_profile(id, scope), Some(&admin)),
            )
            .await?;
        }
        for id in ["other", "private"] {
            assert!(matches!(
                store
                    .set_repository_models("acme", "api", id, None, "admin")
                    .await,
                Err(StoreError::InvalidValue(_))
            ));
        }
        store
            .set_repository_models("acme", "api", "shared", None, "admin")
            .await?;
        with_request_actor("owner".into(), async {
            let choices = store.coding_options(&owner, "acme", "api").await?;
            assert_eq!(
                choices
                    .iter()
                    .map(|m| m.model_id.as_str())
                    .collect::<Vec<_>>(),
                ["private", "shared"]
            );
            let visible = store.visible_models(Some(&owner)).await?;
            assert_eq!(
                visible.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
                ["private", "shared"]
            );
            store
                .create_selected_run("personal", "task", Some(&owner), &choose_coder("private"))
                .await
        })
        .await?;
        store.enqueue_agent("personal", "owner").await?;
        let token = issue_gateway_token_for_test(&store, "private", "personal").await;
        assert!(store.responses_enabled("private").await?);
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM personal_coders WHERE model_id='private')
            OR EXISTS(SELECT 1 FROM run_gateway_models WHERE run_id='personal')"
            )
            .fetch_one(store.pool())
            .await?
        );
        with_request_actor(
            "admin".into(),
            store.revoke_personal_model(&admin, "private", "owner"),
        )
        .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert!(!store.responses_enabled("private").await?);
        assert!(!store.gateway_token_is_valid(&token).await?);
        assert_eq!(
            store.model_profile("private").await?.protocol,
            "openai_responses"
        );
        assert_eq!(
            store.run_models("personal").await?[0].protocol,
            "openai_responses"
        );
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM run_gateway_models_v2 WHERE run_id='personal')"
            )
            .fetch_one(store.pool())
            .await?
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn personal_coding_grant_follows_identity_and_rechecks_live_ownership(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        store
            .set_repository_models("acme", "api", "model", Some("critic"), "admin")
            .await?;
        store.create_run("old", "task").await?;
        sqlx::raw_sql("UPDATE users SET is_superadmin=1 WHERE id='owner';
            INSERT INTO users(id,username,display_name,is_superadmin) VALUES('other','other','Other',1);")
            .execute(store.pool()).await?;
        let input = CreateModelProfileInput {
            name: "private",
            model: "personal-coder",
            base_url: "http://localhost",
            protocol: "anthropic",
            scope: "personal:owner",
            harness: "minimal@1",
            adaptation_status: "unadapted",
            api_key_last4: "",
            api_key_ciphertext: "",
        };
        with_request_actor(
            "owner".into(),
            store.register_model_profile("private", &input, Some(&session)),
        )
        .await?;
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='owner'")
            .execute(store.pool())
            .await?;
        with_request_actor("owner".into(), async {
            let choices = store.coding_options(&session, "acme", "api").await?;
            assert_eq!(
                choices
                    .iter()
                    .map(|m| m.model_id.as_str())
                    .collect::<Vec<_>>(),
                ["private", "model"]
            );
            store
                .create_selected_run(
                    "personal",
                    "task",
                    Some(&session),
                    &choose_coder("priority"),
                )
                .await?;
            assert!(matches!(
                store
                    .create_selected_run(
                        "unauthorized",
                        "task",
                        Some(&session),
                        &choose_coder("critic")
                    )
                    .await,
                Err(StoreError::Conflict)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        assert!(matches!(
            store.enqueue_agent("personal", "other").await,
            Err(StoreError::Forbidden)
        ));
        store.enqueue_agent("personal", "owner").await?;
        let token = issue_gateway_token_for_test(&store, "private", "personal").await;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.run_models("old").await?[0].model_id, "model");
        let pinned = store.run_models("personal").await?;
        assert_eq!(pinned[0].model_id, "private");
        assert_eq!(pinned[1].model_id, "critic");
        store
            .reserve_gateway_request(&token, "personal", "private", 4, 1)
            .await?;
        for change in ["UPDATE auth_accounts SET must_change_password=1 WHERE user_id='owner'",
            "UPDATE auth_accounts SET must_change_password=0; INSERT INTO organizations(id,name,slug) VALUES('shadow','Shadow','acme')",
            "DELETE FROM organizations; UPDATE users SET username='renamed' WHERE id='owner'"] {
            sqlx::raw_sql(change).execute(store.pool()).await?;
            assert!(matches!(store.reserve_gateway_request(&token,"personal","private",4,1).await,Err(StoreError::Forbidden)));
            assert_eq!(store.gateway_token("token-1").await?.request_count,1);
            assert_eq!(store.run_models("personal").await?,pinned);
        }
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn model_probe_admission_serializes_cooldown_and_rechecks_revocation(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        sqlx::raw_sql(
            "UPDATE users SET is_superadmin=1 WHERE id='owner';
            UPDATE model_profiles SET scope='personal:owner' WHERE id='model';",
        )
        .execute(store.pool())
        .await?;
        let admit =
            || with_request_actor("owner".into(), store.admit_model_probe(&session, "model"));
        let (left, right) = tokio::join!(admit(), admit());
        match (left, right) {
            (Ok(actor), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(actor)) => {
                assert_eq!(actor, "owner")
            }
            _ => panic!("expected exactly one probe admission"),
        }
        sqlx::query("UPDATE scheduler_leases SET expires_at=CURRENT_TIMESTAMP WHERE name='model-probe:model'")
            .execute(store.pool()).await?;
        assert_eq!(admit().await?, "owner");
        // The handler has already prepared its outbound request when a concurrent
        // revocation wins the write lock. The cooldown must not mask the denial.
        store.active_model_profile("model").await?;
        with_request_actor(
            "owner".into(),
            store.revoke_personal_model(&session, "model", "owner"),
        )
        .await?;
        assert!(matches!(admit().await, Err(StoreError::Forbidden)));
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn personal_revocation_reconciles_interrupted_publication() -> Result<(), StoreError> {
        for written in [false, true] {
            let (store, path) = dispatch_fixture().await?;
            let session = issue_owner(&store).await;
            ready_worker(&store, "worker", 1).await;
            sqlx::raw_sql(
                "UPDATE users SET is_superadmin=1 WHERE id='owner';
                 UPDATE model_profiles SET scope='personal:owner' WHERE id='model';",
            )
            .execute(store.pool())
            .await?;
            with_request_actor(
                "owner".into(),
                store.create_selected_run("run", "task", Some(&session), &choose_coder("model")),
            )
            .await?;
            with_request_actor(
                "owner".into(),
                store.dispatch_agent("run", &session, false, true, false, None),
            )
            .await?;
            let claim = store.claim_agent().await?.unwrap();
            let attempt = &claim.attempt;
            store
                .reserve_publication(
                    &claim,
                    PublicationSnapshot {
                        base: "base",
                        previous: None,
                        revision: "tip",
                        checkpoint: "snapshot",
                        redactions: 0,
                        target_oid: Some("base"),
                    },
                )
                .await?;
            // Mimic a process loss before the Git CAS or a lost commit after it.
            let git_tip = std::cell::Cell::new(None);
            if written {
                sqlx::query("CREATE TRIGGER interrupt_publish BEFORE INSERT ON pull_requests BEGIN SELECT RAISE(ABORT,'interrupted'); END").execute(store.pool()).await?;
                assert!(matches!(
                    store
                        .resolve_publication(attempt, false, |intent| {
                            git_tip.set(Some(intent.revision.clone()));
                            Ok(true)
                        })
                        .await,
                    Err(StoreError::Database(_))
                ));
                sqlx::query("DROP TRIGGER interrupt_publish")
                    .execute(store.pool())
                    .await?;
            }
            with_request_actor(
                "owner".into(),
                store.revoke_personal_model(&session, "model", "owner"),
            )
            .await?;
            store.pool.close().await;
            let store = Store::connect(&path).await?;
            assert_eq!(store.pending_publications(false).await?, [attempt.as_str()]);
            assert!(matches!(
                store
                    .resolve_publication(attempt, false, |_| panic!("late CAS"))
                    .await,
                Err(StoreError::Conflict)
            ));
            let published = store
                .resolve_publication(attempt, true, |intent| {
                    Ok(git_tip.into_inner().as_ref() == Some(&intent.revision))
                })
                .await?;
            assert_eq!(published, written);
            assert_eq!(
                store.run("run").await?.state,
                if written { "Reviewing" } else { "NeedsHuman" }
            );
            assert!(
                !store
                    .resolve_publication(attempt, true, |_| panic!("duplicate recovery"))
                    .await?
            );
            assert!(store.pending_checks().await?.is_empty());
            assert!(store.pending_publications(true).await?.is_empty());
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pull_requests")
                    .fetch_one(store.pool())
                    .await?,
                i64::from(written)
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_slots")
                    .fetch_one(store.pool())
                    .await?,
                0
            );
            remove_fixture(store, path).await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn personal_revocation_stops_resume_but_preserves_human_return_and_review(
    ) -> Result<(), StoreError> {
        use jewel_core::RunState;
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        ready_worker(&store, "worker", 1).await;
        sqlx::raw_sql(
            "UPDATE users SET is_superadmin=1 WHERE id='owner';
            UPDATE model_profiles SET scope='personal:owner' WHERE id='model';",
        )
        .execute(store.pool())
        .await?;
        store
            .set_repository_models("acme", "api", "critic", Some("critic"), "owner")
            .await?;
        for id in ["review", "paused", "live"] {
            with_request_actor(
                "owner".into(),
                store.create_selected_run(id, "task", Some(&session), &choose_coder("model")),
            )
            .await?;
            store.enqueue_agent(id, "owner").await?;
            if id == "review" {
                let agent = store.claim_agent().await?.unwrap();
                publish_fixture(&store, &agent, "one", "snap").await?;
            }
            if id != "live" {
                store
                    .transition_run(id, RunState::Paused, "inspect")
                    .await?;
                assert!(store.can_resume_run(id).await?);
            }
        }
        let stale = store.takeover_preview("paused").await?.unwrap();
        let claim = store.claim_agent().await?.unwrap();
        let preview = store.takeover_preview("live").await?.unwrap();
        with_request_actor(
            "owner".into(),
            store.acquire_checked_takeover("lease", "live", "acme", 60, Some(&preview)),
        )
        .await?;
        assert_eq!(
            store.retain_workspace(&claim).await?.as_deref(),
            Some("lease")
        );
        with_request_actor(
            "owner".into(),
            store.revoke_personal_model(&session, "model", "owner"),
        )
        .await?;
        assert!(!store.can_resume_run("paused").await?);
        assert!(matches!(
            store
                .transition_run("paused", RunState::Queued, "retry")
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert!(matches!(
            store
                .acquire_checked_takeover("late", "paused", "acme", 60, Some(&stale))
                .await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.run("paused").await?.state, "Paused");
        assert!(store.can_resume_run("review").await?);
        assert_eq!(
            store
                .transition_run("review", RunState::Queued, "resume")
                .await?
                .state,
            "Reviewing"
        );
        assert_eq!(store.claim_review().await?.unwrap().model_id, "critic");
        assert_eq!(
            store.takeover_preview("live").await?.unwrap().return_state,
            RunState::NeedsHuman
        );
        // The holder can still recover their edits. No unadoptable private ref.
        assert_eq!(
            store
                .workspace_attempt("live", "lease", "owner")
                .await?
                .as_ref(),
            Some(&claim.attempt)
        );
        let handoff = WorkspaceReturn {
            lease: "lease",
            holder: "acme",
            note: "save",
            base: "start",
            revision: "human",
            summary: "updated",
        };
        let reader = with_request_actor("owner".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        assert!(matches!(
            with_request_actor(
                "owner".into(),
                store.return_workspace(&claim, &reader, handoff, |_, _| panic!("unexpected pin"))
            )
            .await,
            Err(StoreError::Conflict)
        ));
        assert!(store.pending_handoff("live").await?.is_none());
        with_request_actor(
            "owner".into(),
            store.return_run_takeover("live", "lease", "acme", "copied", None, ""),
        )
        .await?;
        assert_eq!(store.run("live").await?.state, "NeedsHuman");
        assert!(store.retain_workspace(&claim).await?.is_none());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_slots")
                .fetch_one(store.pool())
                .await?,
            1
        );
        store.fail_agent(&claim, "detached").await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_slots")
                .fetch_one(store.pool())
                .await?,
            0
        );
        assert!(store.claim_agent().await?.is_none());
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn personal_revocation_fences_old_work_and_preserves_settlement() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        ready_worker(&store, "worker", 3).await;
        sqlx::raw_sql(
            "UPDATE users SET is_superadmin=1 WHERE id='owner';
            UPDATE model_profiles SET scope='personal:owner' WHERE id='model';",
        )
        .execute(store.pool())
        .await?;
        store
            .set_repository_models("acme", "api", "critic", Some("critic"), "owner")
            .await?;
        for id in ["review", "active", "queued", "new"] {
            with_request_actor(
                "owner".into(),
                store.create_selected_run(id, "task", Some(&session), &choose_coder("model")),
            )
            .await?;
        }
        store.enqueue_agent("review", "owner").await?;
        let published = store.claim_agent().await?.unwrap();
        publish_fixture(&store, &published, "one", "snap1").await?;
        let review = store.claim_review().await?.unwrap();
        store.enqueue_agent("active", "owner").await?;
        let claim = store.claim_agent().await?.unwrap();
        store.enqueue_agent("queued", "owner").await?;
        let admin = with_request_actor("owner".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        let mut guide = Guidance {
            attempt: claim.attempt.clone(),
            role: "coder".into(),
            request_id: "initial".into(),
            text: "check".into(),
        };
        let seq = store.guide_agent("active", &admin, &guide).await?;
        let working = store.takeover_preview("active").await?.unwrap();
        with_request_actor(
            "owner".into(),
            store.start_trial("model", "bench", &session, "{}", None),
        )
        .await?;
        let token = issue_gateway_token_for_test(&store, "model", "active").await;
        let usage = store
            .reserve_gateway_request(&token, "active", "model", 4, 1)
            .await?;
        let pinned = store.run_models("active").await?;
        let revoke = || {
            with_request_actor(
                "owner".into(),
                store.revoke_personal_model(&session, "model", "owner"),
            )
        };
        assert!(matches!(
            with_request_actor(
                "owner".into(),
                store.revoke_personal_model("wrong", "model", "owner")
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("CREATE TRIGGER reject_revoke BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event'='model.revoked' BEGIN SELECT RAISE(ABORT,'fixture'); END")
            .execute(store.pool()).await?;
        assert!(matches!(revoke().await, Err(StoreError::Database(_))));
        assert!(store.trial_active("bench").await? && store.gateway_token_is_valid(&token).await?);
        store.agent_heartbeat(&claim).await?;
        sqlx::query("DROP TRIGGER reject_revoke")
            .execute(store.pool())
            .await?;
        revoke().await?;
        assert!(!store.trial_active("bench").await?);
        assert!(!store.gateway_token_is_valid(&token).await?);
        assert!(store.agent_heartbeat(&claim).await.is_err());
        assert!(store.agent_event(&claim, "late").await.is_err());
        assert!(store.guidance_targets("active").await?.is_empty());
        assert_eq!(store.guide_agent("active", &admin, &guide).await?, seq);
        guide.request_id = "late".into();
        assert!(matches!(
            store.guide_agent("active", &admin, &guide).await,
            Err(StoreError::Conflict)
        ));
        assert!(store
            .model_guidance("active", &claim.attempt, "coder")
            .await?
            .is_empty());
        store
            .acknowledge_guidance("active", &claim.attempt, "coder", seq)
            .await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT acknowledged FROM agent_guidance WHERE run_id='active'"
            )
            .fetch_one(store.pool())
            .await?,
            0
        );
        assert!(matches!(
            store
                .acquire_checked_takeover("stale", "active", "acme", 60, Some(&working))
                .await,
            Err(StoreError::Conflict)
        ));
        let stopped = store.takeover_preview("active").await?.unwrap();
        assert_eq!(stopped.return_state, jewel_core::RunState::NeedsHuman);
        assert!(stopped.attempt.is_none());
        assert!(store
            .prepare_publication(&claim, "base", None, "rev", "checkpoint", 0)
            .await
            .is_err());
        store.fail_agent(&claim, "revoked").await?;
        // A review already running on a separate profile can still request edits.
        store
            .finish_review(
                &review,
                "base",
                &serde_json::json!({"verdict":"request_changes"}),
                || true,
            )
            .await?;
        assert_eq!(store.run("review").await?.state, "Rework");
        assert!(store.claim_agent().await?.is_none());
        store.create_run("shared", "task").await?;
        store.enqueue_agent("shared", "owner").await?;
        let other = store.claim_agent().await?.unwrap();
        assert_eq!(other.run_id, "shared");
        store.recover_agents().await?;
        assert_eq!(store.run("queued").await?.state, "NeedsHuman");
        assert_eq!(store.run("review").await?.state, "NeedsHuman");
        store.agent_heartbeat(&other).await?;
        store
            .finish_trial("bench", "adapted", Some("jewel-native@1"), 95, "{}")
            .await?;
        assert_eq!(
            store.harness_adaptation_report("bench").await?.status,
            "cancelled"
        );
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let model = store.model_profile("model").await?;
        assert!(model.revoked_at.is_some());
        assert_eq!(model.protocol, "openai_compatible");
        assert_eq!(model.harness, "minimal@1");
        assert_eq!(store.run_models("active").await?, pinned);
        assert!(matches!(
            store.enqueue_agent("new", "owner").await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            with_request_actor(
                "owner".into(),
                store.start_trial("model", "late", &session, "{}", None)
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            with_request_actor(
                "owner".into(),
                store.override_harness("model", "jewel-native@1", &session, None)
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store
                .issue_gateway_token(
                    "late",
                    "late",
                    &IssueGatewayTokenInput {
                        run_id: "new",
                        model_id: "model",
                        ttl_seconds: 60,
                        input_budget: 10,
                        output_budget: 10,
                        requests_per_minute: 1,
                        max_cents: None
                    }
                )
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert!(matches!(
            store
                .reserve_gateway_request(&token, "active", "model", 4, 1)
                .await,
            Err(StoreError::NotFound)
        ));
        store.settle_gateway_usage(&usage, 8, 2).await?;
        let charged = store.gateway_token("token-1").await?;
        assert_eq!(
            (
                charged.revoked,
                charged.request_count,
                charged.used_input,
                charged.used_output
            ),
            (1, 1, 8, 2)
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn gateway_amount_is_shared_across_retries_and_pinned_per_credential(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = issue_owner(&store).await;
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='owner'")
            .execute(store.pool())
            .await?;
        store.create_run("run", "task").await?;
        store.create_run("other", "task").await?;
        let issue = |run, cap| IssueGatewayTokenInput {
            run_id: run,
            model_id: "model",
            ttl_seconds: 900,
            input_budget: 500,
            output_budget: 500,
            requests_per_minute: 10,
            max_cents: cap,
        };
        store
            .issue_gateway_token("a", "a", &issue("run", None))
            .await?;
        let rates = GatewayRates {
            input_cents_per_million: 100_000,
            output_cents_per_million: 200_000,
            run_max_cents: 2,
        };
        let change = GatewayBudgetChange {
            expected_revision: "0".into(),
            enabled: true,
            rates: Some(rates),
        };
        let saved = with_request_actor(
            "owner".into(),
            store.set_gateway_budget(&session, "model", change),
        )
        .await?;
        store
            .issue_gateway_token("b", "b", &issue("run", None))
            .await?;
        store
            .issue_gateway_token("pin", "pin", &issue("run", Some(1)))
            .await?;
        // Each reservation uses 1.1 cents; two concurrent roles cannot both spend it.
        let call = |id| store.reserve_gateway_request(id, "run", "model", 5, 3);
        let (used, winner) = match tokio::join!(call("a"), call("b")) {
            (Ok(id), Err(StoreError::GatewayBudgetExceeded)) => (id, "a"),
            (Err(StoreError::GatewayBudgetExceeded), Ok(id)) => (id, "b"),
            other => panic!("unexpected admission: {other:?}"),
        };
        store.revoke_gateway_token("model", winner).await?;
        store
            .issue_gateway_token("new", "new", &issue("run", None))
            .await?;
        assert!(matches!(
            call("new").await,
            Err(StoreError::GatewayBudgetExceeded)
        ));
        assert_eq!(store.gateway_token("new").await?.request_count, 0);
        store
            .issue_gateway_token("other", "other", &issue("other", None))
            .await?;
        store
            .reserve_gateway_request("other", "other", "model", 10, 5)
            .await?;
        for _ in 0..2 {
            store.settle_gateway_usage(&used, 3, 3).await?;
        }
        let next = call("new").await?; // exactly 2 cents, without per-call rounding
        store.settle_gateway_usage(&next, 10, 6).await?; // provider overrun is recorded
        assert!(matches!(
            store
                .reserve_gateway_request("pin", "run", "model", 1, 1)
                .await,
            Err(StoreError::GatewayBudgetExceeded)
        ));
        let disable = GatewayBudgetChange {
            expected_revision: saved.revision,
            enabled: false,
            rates: None,
        };
        with_request_actor(
            "owner".into(),
            store.set_gateway_budget(&session, "model", disable),
        )
        .await?;
        store.pool().close().await;
        let store = Store::connect(&path).await?;
        assert!(matches!(
            store
                .reserve_gateway_request("pin", "run", "model", 5, 3)
                .await,
            Err(StoreError::GatewayBudgetExceeded)
        ));
        store
            .reserve_gateway_request("pin", "run", "model", 4, 3)
            .await?;
        store
            .reserve_gateway_request("new", "run", "model", 5, 3)
            .await?;
        assert_eq!(store.gateway_token("pin").await?.used_input, 4);
        let report = with_request_actor("owner".into(), store.admin_usage(&session)).await?;
        // The pinned credential still prices its reservation after disabling
        // shared rates and restarting. The unpinned call has no known price.
        for bucket in [&report.repositories[0], &report.models[0]] {
            let cost = &bucket.cost;
            assert_eq!(bucket.requests, 5);
            assert_eq!(
                (
                    cost.settled_requests,
                    cost.reserved_requests,
                    cost.unpriced_requests
                ),
                (2, 2, 1)
            );
            assert_eq!(cost.settled_microcents, 900_000 + 2_200_000);
            assert_eq!(cost.reserved_microcents, 2_000_000 + 1_000_000);
        }
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn gateway_usage_retains_admission_prices_and_utc_boundaries() -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = trigger_admin(&store).await?;
        store.create_run("run", "task").await?;
        let change = |revision, input| GatewayBudgetChange {
            expected_revision: revision,
            enabled: true,
            rates: Some(GatewayRates {
                input_cents_per_million: input,
                output_cents_per_million: 500,
                run_max_cents: 100,
            }),
        };
        let first = with_request_actor(
            "admin".into(),
            store.set_gateway_budget(&session, "model", change("0".into(), 100)),
        )
        .await?;
        store
            .issue_gateway_token(
                "pinned",
                "pinned",
                &IssueGatewayTokenInput {
                    run_id: "run",
                    model_id: "model",
                    ttl_seconds: 300,
                    input_budget: 500,
                    output_budget: 500,
                    requests_per_minute: 10,
                    max_cents: Some(100),
                },
            )
            .await?;
        let reserve = || store.reserve_gateway_request("pinned", "run", "model", 5, 2);
        let old = reserve().await?;
        with_request_actor(
            "admin".into(),
            store.set_gateway_budget(&session, "model", change(first.revision, 200)),
        )
        .await?;
        let new = reserve().await?;
        // On a shared price change the two ceilings are still independent,
        // but the next request is priced exactly once at the new rate.
        let released = reserve().await?;
        let following_month = reserve().await?;
        for (id, at) in [
            (&old, "2024-02-01 00:00:00"),
            (&new, "2024-02-29 23:59:59"),
            (&released, "2024-02-29 23:59:59"),
            (&following_month, "2024-03-01 00:00:00"),
        ] {
            sqlx::query("UPDATE gateway_usage SET created_at=? WHERE id=?")
                .bind(at)
                .bind(id)
                .execute(store.pool())
                .await?;
        }
        let month = |date| {
            with_request_actor(
                "admin".into(),
                store.admin_usage_window(&session, Some(date)),
            )
        };
        let feb = month("2024-02").await?;
        assert_eq!(feb.days.len(), 29);
        assert_eq!(feb.days[0].cost.reserved_microcents, 1500);
        assert_eq!(feb.days[28].cost.reserved_microcents, 4000);
        assert_eq!(feb.models[0].requests, 3);
        assert_eq!(month("2024-03").await?.models[0].requests, 1);
        store.settle_gateway_usage(&released, 0, 0).await?;
        for _ in 0..2 {
            store.settle_gateway_usage(&old, 3, 4).await?;
        }
        let feb = month("2024-02").await?;
        let totals = &feb.repositories[0].cost;
        assert_eq!(totals.settled_requests, 2);
        assert_eq!(totals.reserved_requests, 1);
        assert_eq!(totals.settled_microcents, 2300);
        assert_eq!(totals.reserved_microcents, 2000);
        assert_eq!(
            serde_json::to_value(&feb).unwrap()["days"][0]["cost"]["settled_microcents"],
            "2300"
        );
        assert_eq!(month("2023-02").await?.days.len(), 28);
        for invalid in [
            "", "1969-12", "2023-00", "2024-13", "2024-2", "2024-02 ", "9999-12", "呀a-01",
        ] {
            assert!(matches!(
                month(invalid).await,
                Err(StoreError::InvalidValue(_))
            ));
        }
        // A failed pricing write must roll back both the reservation and balances.
        sqlx::raw_sql(
            "CREATE TRIGGER refuse_price BEFORE INSERT ON gateway_usage_prices
            BEGIN SELECT RAISE(ABORT, 'test'); END;",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(reserve().await, Err(StoreError::Database(_))));
        assert_eq!(store.gateway_token("pinned").await?.request_count, 4);
        assert_eq!(store.gateway_usage("run").await?[0].requests, 4);
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn gateway_management_rechecks_the_exact_session_after_lock_wait(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let expired = trigger_admin(&store).await?;
        let live = store.issue_password_session("admin", "unused").await?;
        let owner = issue_owner(&store).await;
        store.create_run("run", "task").await?;
        let input = IssueGatewayTokenInput {
            model_id: "model",
            run_id: "run",
            ttl_seconds: 60,
            input_budget: 100,
            output_budget: 20,
            requests_per_minute: 5,
            max_cents: None,
        };
        with_request_actor("admin".into(), async {
            for invalid in [None, Some(owner.as_str())] {
                assert!(matches!(
                    store.issue_model_token(invalid, &input).await,
                    Err(StoreError::Forbidden)
                ));
            }
            let receipt = store.issue_model_token(Some(&expired), &input).await?;
            let id = &receipt.token_id;
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&expired))
                .execute(&mut *lock)
                .await?;
            let writes = async {
                tokio::join!(
                    store.issue_model_token(Some(&expired), &input),
                    store.revoke_model_token(Some(&expired), "model", id)
                )
            };
            tokio::pin!(writes);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut writes)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(
                writes.await,
                (Err(StoreError::Forbidden), Err(StoreError::Forbidden))
            ));
            assert!(matches!(
                store
                    .harness_adaptation_reports("model", Some(&expired))
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM gateway_tokens")
                    .fetch_one(&store.pool)
                    .await?,
                1
            );
            assert!(store.gateway_token_is_valid(&receipt.token).await?);
            store.revoke_model_token(Some(&live), "model", id).await?;
            assert!(!store.gateway_token_is_valid(&receipt.token).await?);
            Ok::<_, StoreError>(())
        })
        .await?;
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn gateway_tokens_persist_scope_budget_usage_and_revocation() {
        let path =
            std::env::temp_dir().join(format!("jewel-gateway-token-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "task",
                    description: "desc",
                    mode: "single",
                    merge_policy: "auto",
                    max_rework: 1,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        let model = store
            .create_model_profile(
                "model-1",
                &CreateModelProfileInput {
                    name: "mock",
                    base_url: "http://127.0.0.1:1",
                    model: "mock",
                    protocol: "openai_compatible",
                    scope: "instance",
                    harness: "jewel-native@1",
                    adaptation_status: "unadapted",
                    api_key_last4: "",
                    api_key_ciphertext: "",
                },
            )
            .await
            .unwrap();
        let token = issue_gateway_token_for_test(&store, &model.id, &run.id).await;
        let used = store
            .reserve_gateway_request(&token, &run.id, &model.id, 39, 5)
            .await
            .unwrap();
        assert_eq!(store.gateway_token("token-1").await.unwrap().used_input, 10);
        assert!(store
            .reserve_gateway_request(&token, "other-run", &model.id, 1, 1)
            .await
            .is_err());
        let usage = store.gateway_usage(&run.id).await.unwrap();
        assert_eq!(usage[0].input_tokens, 10);
        for _ in 0..2 {
            store.settle_gateway_usage(&used, 8, 2).await.unwrap();
        }
        let actual = store.model_usage(&model.id, None).await.unwrap().items;
        assert_eq!((actual[0].input_tokens, actual[0].output_tokens), (8, 2));
        let session = issue_owner(&store).await;
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='owner'")
            .execute(store.pool())
            .await
            .unwrap();
        let report = with_request_actor("owner".into(), store.admin_usage(&session))
            .await
            .unwrap();
        assert_eq!(report.repositories[0].label, "acme/api");
        assert_eq!(report.models[0].label, "mock");
        assert_eq!(report.days.len(), 30);
        for buckets in [&report.days, &report.repositories, &report.models] {
            assert_eq!(buckets.iter().map(|b| b.requests).sum::<i64>(), 1);
            assert_eq!(buckets.iter().map(|b| b.input_tokens).sum::<i64>(), 8);
            assert_eq!(buckets.iter().map(|b| b.output_tokens).sum::<i64>(), 2);
        }
        store.revoke_session(&session).await.unwrap();
        assert!(matches!(
            with_request_actor("owner".into(), store.admin_usage(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(store
            .revoke_gateway_token("other", "token-1")
            .await
            .is_err());
        let request = || store.reserve_gateway_request(&token, &run.id, &model.id, 368, 98);
        let results = tokio::join!(request(), request());
        assert!(matches!(
            results,
            (Ok(_), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(_))
        ));
        store
            .revoke_gateway_token(&model.id, "token-1")
            .await
            .unwrap();
        assert!(!store.gateway_token_is_valid(&token).await.unwrap());
        let limits = IssueGatewayTokenInput {
            max_cents: None,
            model_id: &model.id,
            run_id: &run.id,
            ttl_seconds: 60,
            input_budget: 500,
            output_budget: 500,
            requests_per_minute: 1,
        };
        store
            .issue_gateway_token("token-2", "limited", &limits)
            .await
            .unwrap();
        let request = || store.reserve_gateway_request("limited", &run.id, &model.id, 1, 1);
        assert!(matches!(
            tokio::join!(request(), request()),
            (Ok(_), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(_))
        ));
        store
            .transition_run(&run.id, jewel_core::RunState::Cancelled, "stop")
            .await
            .unwrap();
        assert!(!store.gateway_token_is_valid("limited").await.unwrap());
        assert!(matches!(request().await, Err(StoreError::NotFound)));
        assert!(store
            .issue_gateway_token("token-3", "late", &limits)
            .await
            .is_err());
        remove_fixture(store, path).await;
    }

    async fn issue_gateway_token_for_test(store: &Store, model_id: &str, run_id: &str) -> String {
        let token = "test-gateway-token";
        store
            .issue_gateway_token(
                "token-1",
                token,
                &IssueGatewayTokenInput {
                    max_cents: None,
                    model_id,
                    run_id,
                    ttl_seconds: 900,
                    input_budget: 100,
                    output_budget: 100,
                    requests_per_minute: 10,
                },
            )
            .await
            .unwrap();
        token.into()
    }

    #[tokio::test]
    async fn artifacts_are_retained_and_bound_to_jobs() {
        let path = std::env::temp_dir().join(format!("jewel-artifact-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "artifact",
                    description: "artifact",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 1,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        let job = store
            .create_job(
                "job-1",
                &CreateJobInput {
                    skipped: false,
                    timeout_minutes: 30,
                    workflow_timeout_minutes: 360,
                    run_id: &run.id,
                    workflow_name: "CI",
                    job_key: "build",
                    needs: "[]",
                    matrix: "{}",
                    commands: "[[\"echo\",\"ok\"]]",
                    env: "{}",
                    step_env: "[]",
                    trust_level: "presubmit",
                    runner_server_id: None,
                    max_attempts: 1,
                    required_labels: "[]",
                },
            )
            .await
            .unwrap();
        let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut input = CreateArtifactInput {
            digest,
            size: 12,
            media_type: "application/zip",
            retention_days: 30,
        };
        for worker in ["one", "two", "unrelated"] {
            ready_worker(&store, worker, 1).await;
        }
        sqlx::query("UPDATE jobs SET runner_server_id='one'")
            .execute(store.pool())
            .await
            .unwrap();
        let job = store.job(&job.id).await.unwrap();
        let first = &store
            .begin_artifact_upload(&input, &job, None)
            .await
            .unwrap();
        assert!(store
            .record_artifact_copy(&input, &job.id, "absent", first, None)
            .await
            .is_err());
        assert!(matches!(
            store.artifact(digest).await,
            Err(StoreError::NotFound)
        ));
        let original = store
            .record_artifact_copy(&input, &job.id, "one", first, None)
            .await
            .unwrap();
        assert!(matches!(
            store
                .record_artifact_copy(&input, &job.id, "one", first, Some("late.zip"))
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(store.artifacts_for_job(&job.id).await.unwrap().is_empty());
        input.retention_days = 1;
        input.media_type = "text/plain";
        let second = &store
            .begin_artifact_upload(&input, &job, None)
            .await
            .unwrap();
        assert_eq!(
            store
                .record_artifact_copy(&input, &job.id, "one", second, Some("bundle.zip"))
                .await
                .unwrap(),
            original
        );
        input.size = 13;
        input.retention_days = 60;
        let invalid = &store
            .begin_artifact_upload(&input, &job, None)
            .await
            .unwrap();
        assert!(matches!(
            store
                .record_artifact_copy(&input, &job.id, "one", invalid, None)
                .await,
            Err(StoreError::InvalidValue(_))
        ));
        assert_eq!(
            store
                .activity_counts()
                .await
                .unwrap()
                .pending_artifact_uploads,
            1
        );
        store
            .dismiss_artifact_upload(digest, "one", invalid.receipt())
            .await
            .unwrap();
        assert_eq!(store.artifact(digest).await.unwrap(), original);
        input.size = 12;
        sqlx::query("UPDATE jobs SET runner_server_id='two'")
            .execute(store.pool())
            .await
            .unwrap();
        assert!(matches!(
            store.begin_artifact_upload(&input, &job, None).await,
            Err(StoreError::Conflict)
        ));
        let reassigned = store.job(&job.id).await.unwrap();
        let other = &store
            .begin_artifact_upload(&input, &reassigned, None)
            .await
            .unwrap();
        let extended = store
            .record_artifact_copy(&input, &job.id, "two", other, None)
            .await
            .unwrap();
        assert!(extended.retention_until > original.retention_until);
        assert_eq!(extended.media_type, original.media_type);
        let source = store.artifact_source(&job.id, digest, None).await.unwrap();
        assert_eq!(source.server_id, "one");
        assert_eq!(source.size, 12);
        assert_eq!(source.receipt.as_deref(), Some(second.receipt()));
        let owner = issue_owner(&store).await;
        sqlx::raw_sql(
            "UPDATE jobs SET delegated_by='owner';
            INSERT INTO server_grants VALUES('two','owner',0,0,1,0);",
        )
        .execute(store.pool())
        .await
        .unwrap();
        store.check_job_owner(&job.id, "owner").await.unwrap();
        let download = || {
            with_request_actor(
                "owner".into(),
                store.artifact_source(&job.id, digest, Some(&owner)),
            )
        };
        assert!(matches!(download().await, Err(StoreError::NotFound)));
        sqlx::query("INSERT INTO server_grants VALUES('one','owner',0,0,1,0)")
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(download().await.unwrap(), source);
        store.update_server_status("one", "offline").await.unwrap();
        assert!(matches!(download().await, Err(StoreError::NotFound)));
        store.update_server_status("one", "ready").await.unwrap();
        sqlx::query("DELETE FROM server_grants WHERE server_id='two'")
            .execute(store.pool())
            .await
            .unwrap();
        assert!(matches!(download().await, Err(StoreError::Forbidden)));
        assert_eq!(store.artifacts_for_job(&job.id).await.unwrap().len(), 1);
        store.update_server_status("two", "offline").await.unwrap();
        sqlx::query(
            "UPDATE artifacts SET retention_until = datetime('now', '-1 day') WHERE digest = ?",
        )
        .bind(digest)
        .execute(&store.pool)
        .await
        .unwrap();
        assert_eq!(
            store.expired_copies().await.unwrap(),
            [ArtifactCleanup {
                digest: digest.into(),
                server_id: "one".into(),
                receipt: second.receipt().into(),
                pending: false
            }]
        );
        assert!(store
            .check_expired_copy(digest, "one", second.receipt())
            .await
            .unwrap());
        sqlx::query("UPDATE jobs SET runner_server_id='one'")
            .execute(store.pool())
            .await
            .unwrap();
        let revoked = with_request_actor(
            "owner".into(),
            store.begin_artifact_upload(&input, &job, Some(&owner)),
        )
        .await
        .unwrap();
        sqlx::query("DELETE FROM server_grants WHERE server_id='one'")
            .execute(store.pool())
            .await
            .unwrap();
        assert!(matches!(
            with_request_actor(
                "owner".into(),
                store.record_artifact_copy(&input, &job.id, "one", &revoked, Some("late.zip"))
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        assert!(store
            .check_expired_copy(digest, "one", second.receipt())
            .await
            .unwrap());
        store
            .dismiss_artifact_upload(digest, "one", revoked.receipt())
            .await
            .unwrap();
        let last = &store
            .begin_artifact_upload(&input, &job, None)
            .await
            .unwrap();
        store
            .record_artifact_copy(&input, &job.id, "one", last, Some("bundle.zip"))
            .await
            .unwrap();
        assert!(!store
            .check_expired_copy(digest, "one", second.receipt())
            .await
            .unwrap());
        assert!(!store
            .forget_expired_copy(digest, "one", last.receipt())
            .await
            .unwrap());
        sqlx::query("UPDATE artifacts SET retention_until=CURRENT_TIMESTAMP")
            .execute(store.pool())
            .await
            .unwrap();
        assert!(!store
            .forget_expired_copy(digest, "one", second.receipt())
            .await
            .unwrap());
        let renewed = store.artifact_source(&job.id, digest, None).await.unwrap();
        assert_ne!(renewed, source);
        assert_eq!(renewed.receipt.as_deref(), Some(last.receipt()));
        assert!(store
            .forget_expired_copy(digest, "one", last.receipt())
            .await
            .unwrap());
        assert!(store.artifacts_for_job(&job.id).await.unwrap().is_empty());
        assert!(store.artifact(digest).await.is_ok());
        assert!(store.expired_copies().await.unwrap().is_empty());
        store.update_server_status("two", "ready").await.unwrap();
        assert_eq!(
            store.expired_copies().await.unwrap(),
            [ArtifactCleanup {
                digest: digest.into(),
                server_id: "two".into(),
                receipt: other.receipt().into(),
                pending: false
            }]
        );
        assert!(store
            .forget_expired_copy(digest, "two", other.receipt())
            .await
            .unwrap());
        assert!(matches!(
            store.artifact(digest).await,
            Err(StoreError::NotFound)
        ));
        assert!(store.artifacts_for_job(&job.id).await.unwrap().is_empty());
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn artifact_receipts_cannot_cross_demotion_or_same_worker_retry() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        store.create_run("run", "task").await?;
        let admin = trigger_admin(&store).await?;
        let live = store.issue_password_session("admin", "unused").await?;
        sqlx::raw_sql(
            "INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,runner_server_id)
            VALUES('job','run','CI','report','presubmit','worker')",
        )
        .execute(store.pool())
        .await?;
        let job = store.job("job").await?;
        let input = CreateArtifactInput {
            digest: &"a".repeat(64),
            size: 42,
            media_type: "text/plain",
            retention_days: 1,
        };
        with_request_actor("admin".into(), async {
            let pending = store
                .begin_artifact_upload(&input, &job, Some(&admin))
                .await?;
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&admin))
                .execute(&mut *lock)
                .await?;
            let publish =
                store.record_artifact_copy(&input, "job", "worker", &pending, Some("report"));
            tokio::pin!(publish);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut publish)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(publish.await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store
                    .artifact_source("job", input.digest, Some(&admin))
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .begin_artifact_upload(&input, &job, Some(&admin))
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.begin_artifact_upload(&input, &job, None).await,
                Err(StoreError::Forbidden)
            ));
            let first = store
                .begin_artifact_upload(&input, &job, Some(&live))
                .await?;
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                store
                    .record_artifact_copy(&input, "job", "worker", &first, Some("report"))
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.begin_artifact_upload(&input, &job, Some(&live)).await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        let second = store.begin_artifact_upload(&input, &job, None).await?;
        store.update_server_status("worker", "offline").await?;
        assert!(matches!(
            store
                .record_artifact_copy(&input, "job", "worker", &second, Some("report"))
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.artifact(input.digest).await,
            Err(StoreError::NotFound)
        ));
        store.update_server_status("worker", "ready").await?;
        sqlx::query("UPDATE jobs SET attempts=attempts+1,state_version=state_version+1")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store
                .record_artifact_copy(&input, "job", "worker", &second, Some("report"))
                .await,
            Err(StoreError::Conflict)
        ));
        let counts = store.activity_counts().await?;
        assert_eq!(
            (counts.pending_artifact_uploads, counts.artifact_copies),
            (3, 0)
        );
        assert!(store.artifacts_for_job("job").await?.is_empty());
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn lost_artifact_receipts_survive_restart_and_respect_renewals() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 1).await;
        ready_worker(&store, "other", 1).await;
        let digest = "a".repeat(64);
        let input = CreateArtifactInput {
            digest: &digest.to_uppercase(),
            size: 42,
            media_type: "text/plain",
            retention_days: 1,
        };
        store.create_run("run", "task").await?;
        sqlx::query("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,runner_server_id) VALUES('job','run','CI','report','presubmit','worker')").execute(store.pool()).await?;
        let job = store.job("job").await?;
        let lost = store.begin_artifact_upload(&input, &job, None).await?;
        assert!(matches!(
            store
                .record_artifact_copy(&input, "job", "other", &lost, None)
                .await,
            Err(StoreError::Conflict)
        ));
        store.pool().close().await;
        let store = Store::connect(&path).await?;
        assert!(matches!(
            store.artifact(&digest).await,
            Err(StoreError::NotFound)
        ));
        assert!(store.expired_copies().await?.is_empty());
        let counts = store.activity_counts().await?;
        assert_eq!(
            (
                counts.pending_artifact_uploads,
                counts.overdue_artifact_uploads,
                counts.artifact_copies
            ),
            (1, 0, 0)
        );
        sqlx::query("UPDATE artifact_uploads SET due=0")
            .execute(store.pool())
            .await?;
        store.update_server_status("worker", "offline").await?;
        assert!(store.expired_copies().await?.is_empty());
        store.update_server_status("worker", "ready").await?;
        let pending = ArtifactCleanup {
            digest: digest.clone(),
            server_id: "worker".into(),
            receipt: lost.receipt().into(),
            pending: true,
        };
        assert_eq!(
            store.expired_copies().await?.as_slice(),
            std::slice::from_ref(&pending)
        );
        assert!(store.check_abandoned_upload(&pending).await?);
        assert!(matches!(
            store
                .record_artifact_copy(&input, "job", "worker", &lost, Some("late.txt"))
                .await,
            Err(StoreError::Conflict)
        ));
        let renewed = store.begin_artifact_upload(&input, &job, None).await?;
        store
            .record_artifact_copy(&input, "job", "worker", &renewed, None)
            .await?;
        assert!(!store.check_abandoned_upload(&pending).await?);
        assert!(store.expired_copies().await?.is_empty());
        sqlx::query("UPDATE artifacts SET retention_until=CURRENT_TIMESTAMP")
            .execute(store.pool())
            .await?;
        let counts = store.activity_counts().await?;
        assert_eq!(
            (
                counts.pending_artifact_uploads,
                counts.overdue_artifact_uploads,
                counts.artifact_copies,
                counts.expired_artifact_copies
            ),
            (1, 1, 1, 1)
        );
        assert_eq!(store.expired_copies().await?.len(), 2);
        store
            .dismiss_artifact_upload(&digest, "worker", lost.receipt())
            .await?;
        assert!(!store.check_abandoned_upload(&pending).await?);
        assert!(
            store
                .check_expired_copy(&digest, "worker", renewed.receipt())
                .await?
        );
        assert!(
            store
                .forget_expired_copy(&digest, "worker", renewed.receipt())
                .await?
        );
        assert!(store.expired_copies().await?.is_empty());
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn harness_changes_recheck_session_privilege_and_audit_under_lock(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        let session = trigger_admin(&store).await?;
        let other = store.issue_password_session("admin", "unused").await?;
        ready_worker(&store, "worker", 3).await;
        with_request_actor("admin".into(), async {
            store.start_trial("model", "first", &session, "{}", None).await?;
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?").bind(hash_token(&session)).execute(&mut *lock).await?;
            let changes = async {tokio::join!(
                store.start_trial("critic", "second", &session, "{}", None),
                store.override_harness("critic", "jewel-native@1", &session, None),
                store.cancel_trial("model", "first", &session)
            )};
            tokio::pin!(changes);
            assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut changes).await.is_err());
            lock.commit().await?;
            assert!(matches!(changes.await, (Err(StoreError::Forbidden),Err(StoreError::Forbidden),Err(StoreError::Forbidden))));
            assert!(matches!(store.harness_profile("model", &session).await, Err(StoreError::Forbidden)));
            assert!(store.harness_profile("model", &other).await.is_ok());
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'").execute(store.pool()).await?;
            assert!(matches!(store.harness_profile("model", &other).await, Err(StoreError::Forbidden)));
            assert!(matches!(store.cancel_trial("model", "first", &other).await, Err(StoreError::Forbidden)));
            sqlx::raw_sql("UPDATE users SET is_superadmin=1 WHERE id='admin';
                CREATE TRIGGER reject_trial BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event' LIKE 'harness.%'
                BEGIN SELECT RAISE(ABORT,'interrupt'); END;").execute(store.pool()).await?;
            assert!(matches!(store.cancel_trial("model", "first", &other).await, Err(StoreError::Database(_))));
            assert!(matches!(store.start_trial("critic", "second", &other, "{}", None).await, Err(StoreError::Database(_))));
            assert!(store.trial_active("first").await?);
            assert!(!store.trial_active("second").await?);
            assert!(store.harness_adaptation_reports("critic", Some(&other)).await?.items.is_empty());
            sqlx::query("DROP TRIGGER reject_trial").execute(store.pool()).await?;
            store.cancel_trial("model", "first", &other).await
        }).await?;
        store.finish_trial("first", "failed", None, 0, "{}").await?;
        assert_eq!(
            store.harness_adaptation_report("first").await?.status,
            "cancelled"
        );
        remove_fixture(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn trials_reserve_capacity_and_cancel_before_late_publication() -> Result<(), StoreError>
    {
        let (store, path) = dispatch_fixture().await?;
        let session = trigger_admin(&store).await?;
        with_request_actor("admin".into(), async {
        ready_worker(&store, "worker", 1).await;
        store
            .set_repository_models("acme", "api", "model", None, "admin")
            .await?;
        store.create_run("before", "task").await?;
        store.enqueue_agent("before", "admin").await?;
        for invalid in [
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!("1"),
            serde_json::json!(0),
        ] {
            let node =
                serde_json::json!({"job_sandbox":1,"agent_runtime":true,"agent_sandbox":invalid});
            store
                .record_server_probe(
                    &store.server("worker").await?,
                    None,
                    Ok((&node, &serde_json::Value::Null)),
                )
                .await?;
            assert!(store.claim_agent().await?.is_none());
            assert!(matches!(
                store.start_trial("model", "first", &session, "{}", None).await,
                Err(StoreError::InvalidTransition(_))
            ));
        }
        isolated_worker(&store, "worker").await;
        let (_, revision) = store.harness_profile("model", &session).await?;
        store.start_trial("model", "first", &session, "{}", Some(&revision)).await?;
        assert!(store.claim_agent().await?.is_none());
        assert!(store
            .start_trial("critic", "second", &session, "{}", None)
            .await
            .is_err());
        assert!(store
            .override_harness("model", "jewel-native@1", &session, None)
            .await
            .is_err());
        assert!(store
            .cancel_trial("critic", "first", &session)
            .await
            .is_err());
        store.cancel_trial("model", "first", &session).await?;
        assert!(!store.trial_active("first").await?);
        store
            .finish_trial("first", "adapted", Some("jewel-native@1"), 95, "{}")
            .await?;
        assert_eq!(
            store.harness_adaptation_report("first").await?.status,
            "cancelled"
        );
        assert_eq!(store.model_profile("model").await?.harness, "minimal@1");
        assert!(matches!(store.start_trial("model", "stale", &session, "{}", Some(&revision)).await, Err(StoreError::InvalidTransition(_))));
        let (_, fresh) = store.harness_profile("model", &session).await?;
        assert_ne!(revision, fresh);
        store.start_trial("model", "next", &session, "{}", Some(&fresh)).await?;
        Ok::<_, StoreError>(())
        }).await?;
        store
            .finish_trial("next", "adapted", Some("jewel-native@1"), 95, "{}")
            .await?;
        store.create_run("after", "task").await?;
        assert_eq!(store.run_models("before").await?[0].harness, "minimal@1");
        assert_eq!(
            store.run_models("after").await?[0].harness,
            "jewel-native@1"
        );
        assert!(store.claim_agent().await?.is_some());
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn expired_trial_keeps_partial_results_and_cannot_replace_newer_selection(
    ) -> Result<(), StoreError> {
        let (store, path) = dispatch_fixture().await?;
        ready_worker(&store, "worker", 2).await;
        let session = trigger_admin(&store).await?;
        with_request_actor("admin".into(), async {
            store
                .start_trial("model", "old", &session, "{}", None)
                .await?;
            assert!(store
                .start_trial("model", "duplicate", &session, "{}", None)
                .await
                .is_err());
            store.trial_progress("old", r#"{"completed":2}"#).await?;
            sqlx::query("UPDATE harness_trials SET expires=CURRENT_TIMESTAMP")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                store.cancel_trial("model", "old", &session).await,
                Err(StoreError::InvalidTransition(_))
            ));
            store
                .start_trial("model", "new", &session, "{}", None)
                .await?;
            Ok::<_, StoreError>(())
        })
        .await?;
        let old = store.harness_adaptation_report("old").await?;
        assert_eq!(old.status, "interrupted");
        assert_eq!(old.checks, r#"{"completed":2}"#);
        assert!(store
            .finish_trial("old", "adapted", Some("jewel-native@1"), 97, "{}")
            .await
            .is_err());
        store
            .finish_trial("new", "needs_retest", None, 0, "{}")
            .await?;
        let model = store.model_profile("model").await?;
        assert_eq!(model.harness, "minimal@1");
        assert_eq!(model.adaptation_status, "needs_retest");
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn import_identity_jobs_and_items_are_resumable() {
        let path = std::env::temp_dir().join(format!("jewel-import-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_user(
                "user-1",
                &CreateUserInput {
                    username: "alice",
                    display_name: "Alice",
                    kind: "human",
                },
            )
            .await
            .unwrap();
        let identity = store
            .create_external_identity(
                "identity-1",
                &CreateExternalIdentityInput {
                    user_id: "user-1",
                    provider: "github",
                    provider_user_id: "42",
                    login: "alice-gh",
                    verified_emails: r#"["alice@example.com"]"#,
                },
            )
            .await
            .unwrap();
        assert_eq!(identity.provider_user_id, "42");
        let job = store
            .create_import_job(
                "job-1",
                &CreateImportJobInput {
                    user_id: "user-1",
                    provider: "github",
                },
            )
            .await
            .unwrap();
        store
            .create_import_item(
                "item-1",
                &CreateImportItemInput {
                    job_id: &job.id,
                    source_url: "https://github.com/acme/api",
                    target_owner: "acme",
                    target_name: "api",
                },
            )
            .await
            .unwrap();
        let running = store
            .update_import_job_state(&job.id, "running", Some("repo-2"))
            .await
            .unwrap();
        assert_eq!(running.cursor.as_deref(), Some("repo-2"));
        let item = store
            .update_import_item_state("item-1", "failed", Some("network unavailable"))
            .await
            .unwrap();
        assert_eq!(item.state, "failed");
        assert_eq!(item.error.as_deref(), Some("network unavailable"));
        assert_eq!(store.import_items(&job.id).await.unwrap().len(), 1);
        remove_fixture(store, path).await;
    }

    #[tokio::test]
    async fn bootstrap_admin_login_session_and_password_change_work() {
        let path = std::env::temp_dir().join(format!("jewel-auth-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        let password = store.ensure_bootstrap_admin().await.unwrap().unwrap();
        assert!(password.len() >= 24);
        let (admin, token) = store.password_login("admin", &password).await.unwrap();
        assert!(admin.is_superadmin);
        assert!(admin.must_change_password);
        let old_hash: String = sqlx::query_scalar("SELECT password_hash FROM auth_accounts")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(
            store.session_user(&token).await.unwrap().unwrap().username,
            "admin"
        );
        let updated = store
            .update_credentials(&admin.user.id, "owner", "a-long-password-123")
            .await
            .unwrap();
        assert_eq!(updated.username, "owner");
        assert!(store.session_user(&token).await.unwrap().is_none());
        assert!(store
            .issue_password_session(&admin.user.id, &old_hash)
            .await
            .is_err());
        let (owner, token) = store
            .password_login("owner", "a-long-password-123")
            .await
            .unwrap();
        assert!(!owner.must_change_password);
        store.revoke_session(&token).await.unwrap();
        assert!(store.session_user(&token).await.unwrap().is_none());
        remove_fixture(store, path).await;
    }

    #[test]
    fn opens_existing_model_envelope() {
        // Independent libsodium XChaCha20-Poly1305 vector for the stored nonce || ciphertext || tag format.
        let key = MasterKey(std::array::from_fn(|i| i as u8));
        let mut envelope: Vec<u8> = (0..24).collect();
        envelope.extend(hex::decode("f8ab770be5a0e813875924154193739ff1c952578590fc").unwrap());
        assert_eq!(
            key.open(&envelope, b"model-profile-api-key").unwrap(),
            b"fixture"
        );
    }

    #[test]
    fn encryption_round_trip_and_tamper_detection() {
        let key = MasterKey::generate();
        let sealed = key.seal(b"payload", b"repo").unwrap();
        assert_eq!(key.open(&sealed, b"repo").unwrap(), b"payload");
        assert!(key.open(&sealed, b"other").is_err());
        let mut tampered = sealed;
        tampered[24] ^= 1;
        assert!(key.open(&tampered, b"repo").is_err());
    }
}
