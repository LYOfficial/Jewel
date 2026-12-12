// SPDX-License-Identifier: GPL-3.0-or-later
//! Domain primitives shared by Jewel services.

use jiff::Timestamp as JiffTimestamp;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

macro_rules! id_type {
    ($name:ident) => {
        #[derive(
            Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);
        impl $name {
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }
            pub const fn from_uuid(value: Uuid) -> Self {
                Self(value)
            }
            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }
        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

id_type!(UserId);
id_type!(OrgId);
id_type!(RepoId);
id_type!(RunId);
id_type!(TaskId);
id_type!(ServerId);
id_type!(DeploymentId);
id_type!(IssueId);
id_type!(PullRequestId);
id_type!(ReviewId);
pub type Timestamp = JiffTimestamp;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct User {
    pub id: UserId,
    pub username: String,
    pub display_name: String,
    /// Reserved for M11 external identity linking.
    pub external_id: Option<String>,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Organization {
    pub id: OrgId,
    pub name: String,
    pub slug: String,
    pub created_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Maintainer,
    Developer,
    Reporter,
    Guest,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Membership {
    pub org_id: OrgId,
    pub user_id: UserId,
    pub role: Role,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Repository {
    pub id: RepoId,
    pub org_id: OrgId,
    pub name: String,
    pub default_branch: String,
    pub is_archived: bool,
    /// Reserved for M11 repository mirroring/provider integration.
    pub external_id: Option<String>,
    pub created_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueState {
    Open,
    Closed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub id: IssueId,
    pub repo_id: RepoId,
    pub author_id: UserId,
    pub title: String,
    pub body: String,
    pub state: IssueState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Reserved for M11 labels, milestones, and external issue links.
    pub external_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PullRequest {
    pub id: PullRequestId,
    pub repo_id: RepoId,
    pub author_id: UserId,
    pub title: String,
    pub body: String,
    pub source_branch: String,
    pub target_branch: String,
    pub state: PullRequestState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Reserved for M11 checks, linked issues, and merge metadata.
    pub external_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewDecision {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub id: ReviewId,
    pub pull_request_id: PullRequestId,
    pub reviewer_id: UserId,
    pub decision: ReviewDecision,
    pub body: String,
    pub submitted_at: Timestamp,
    /// Reserved for M11 inline comments and automated review provenance.
    pub external_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Permission {
    Read,
    CreateIssue,
    CreatePullRequest,
    Review,
    Merge,
    Admin,
}

pub fn allows(role: Role, permission: Permission) -> bool {
    use Permission::*;
    match permission {
        Read => true,
        CreateIssue => !matches!(role, Role::Guest),
        CreatePullRequest => matches!(role, Role::Owner | Role::Maintainer | Role::Developer),
        Review => matches!(role, Role::Owner | Role::Maintainer | Role::Developer),
        Merge => matches!(role, Role::Owner | Role::Maintainer),
        Admin => matches!(role, Role::Owner),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum RunState {
    Created,
    Queued,
    Planning,
    Working,
    PrCreated,
    Reviewing,
    Rework,
    Approved,
    Merging,
    Merged,
    Deploying,
    Verifying,
    Succeeded,
    MergeConflict,
    DeployFailed,
    VerifyFailed,
    RollingBack,
    RolledBack,
    Paused,
    Cancelled,
    NeedsHuman,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DomainError {
    #[error("invalid run transition from {from:?} to {to:?}")]
    InvalidTransition { from: RunState, to: RunState },
}

pub fn transition(from: RunState, to: RunState) -> Result<RunState, DomainError> {
    use RunState::*;
    let allowed = matches!(
        (from, to),
        (Created, Queued)
            | (Queued, Planning)
            | (Planning, Working)
            | (Working, PrCreated)
            | (PrCreated, Reviewing)
            | (Reviewing, Rework)
            | (Reviewing, Approved)
            | (Reviewing, MergeConflict)
            | (Rework, Working)
            | (MergeConflict, Rework)
            | (Approved, Merging)
            | (Merging, Merged)
            | (Merged, Deploying)
            | (Deploying, Verifying)
            | (Verifying, Succeeded)
            | (Deploying, DeployFailed)
            | (Verifying, VerifyFailed)
            | (DeployFailed, RollingBack)
            | (VerifyFailed, RollingBack)
            | (RollingBack, RolledBack)
            | (Created, Paused)
            | (Queued, Paused)
            | (Planning, Paused)
            | (Working, Paused)
            | (Reviewing, Paused)
            | (Paused, Queued)
            | (Paused, Cancelled)
            | (Paused, Working)
            | (Created, Cancelled)
            | (Queued, Cancelled)
            | (Planning, Cancelled)
            | (Working, Cancelled)
            | (Reviewing, Cancelled)
            | (Merging, NeedsHuman)
            | (Deploying, NeedsHuman)
            | (Verifying, NeedsHuman)
            | (_, NeedsHuman)
    );
    allowed
        .then_some(to)
        .ok_or(DomainError::InvalidTransition { from, to })
}

pub fn redact(value: &str) -> String {
    let sensitive = ["key", "token", "secret", "password"];
    if value.split_once('=').is_some_and(|(name, _)| {
        sensitive
            .iter()
            .any(|part| name.to_ascii_lowercase().contains(part))
    }) {
        return "[REDACTED]".to_owned();
    }
    value.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids_are_uuidv7() {
        assert_eq!(RepoId::new().as_uuid().get_version_num(), 7);
    }
    #[test]
    fn illegal_transition_is_rejected() {
        assert!(transition(RunState::Created, RunState::Succeeded).is_err());
    }
    #[test]
    fn sensitive_values_are_redacted() {
        assert_eq!(redact("api_key=secret"), "[REDACTED]");
    }

    #[test]
    fn permissions_follow_role_boundaries() {
        assert!(allows(Role::Guest, Permission::Read));
        assert!(!allows(Role::Guest, Permission::CreateIssue));
        assert!(allows(Role::Developer, Permission::CreatePullRequest));
        assert!(!allows(Role::Developer, Permission::Merge));
        assert!(allows(Role::Maintainer, Permission::Merge));
        assert!(allows(Role::Owner, Permission::Admin));
    }
}
