// SPDX-License-Identifier: GPL-3.0-or-later
//! Domain primitives shared by Jewel services.

use jiff::Timestamp as JiffTimestamp;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

mod health;
pub mod policy;
pub mod registry;
pub use health::{HealthCheck, HealthProbe};
mod schedule;
pub use schedule::Schedule;

pub const DEFAULT_JOB_MINUTES: i64 = 30;
pub const MAX_WORKFLOW_MINUTES: i64 = 360;

pub fn workflow_value_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.starts_with("JEWEL_")
        && name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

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
id_type!(ExternalIdentityId);
id_type!(ImportJobId);
id_type!(ImportItemId);
pub type Timestamp = JiffTimestamp;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum MergeMethod {
    #[default]
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

impl TryFrom<String> for MergeMethod {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "merge" => Ok(Self::Merge),
            "squash" => Ok(Self::Squash),
            "rebase" => Ok(Self::Rebase),
            _ => Err("invalid merge method"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ExternalProvider {
    Github,
    Gitee,
}

impl ExternalProvider {
    pub const fn host(self) -> &'static str {
        match self {
            Self::Github => "github.com",
            Self::Gitee => "gitee.com",
        }
    }

    pub const fn authorization_endpoint(self) -> &'static str {
        match self {
            Self::Github => "https://github.com/login/oauth/authorize",
            Self::Gitee => "https://gitee.com/oauth/authorize",
        }
    }

    pub const fn token_endpoint(self) -> &'static str {
        match self {
            Self::Github => "https://github.com/login/oauth/access_token",
            Self::Gitee => "https://gitee.com/oauth/token",
        }
    }

    pub const fn login_scopes(self) -> &'static [&'static str] {
        match self {
            Self::Github => &["read:user", "user:email"],
            Self::Gitee => &["user_info"],
        }
    }

    pub const fn import_scopes(self, history: bool) -> &'static [&'static str] {
        match self {
            Self::Github => &["repo", "read:org"],
            Self::Gitee if history => &[
                "user_info",
                "projects",
                "groups",
                "pull_requests",
                "issues",
                "notes",
            ],
            Self::Gitee => &["user_info", "projects", "groups"],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OAuthValidationError {
    #[error("OAuth client id is required")]
    MissingClientId,
    #[error("OAuth redirect URI must use HTTPS or loopback HTTP")]
    InvalidRedirectUri,
    #[error("OAuth state and PKCE challenge are required")]
    MissingStateOrChallenge,
    #[error("OAuth state does not match the pending session")]
    StateMismatch,
}

pub fn build_oauth_authorization_url(
    provider: ExternalProvider,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    import_history: Option<bool>,
) -> Result<String, OAuthValidationError> {
    if client_id.trim().is_empty() {
        return Err(OAuthValidationError::MissingClientId);
    }
    if state.trim().is_empty() || code_challenge.trim().is_empty() {
        return Err(OAuthValidationError::MissingStateOrChallenge);
    }
    if !(redirect_uri.starts_with("https://")
        || redirect_uri.starts_with("http://127.0.0.1")
        || redirect_uri.starts_with("http://[::1]"))
    {
        return Err(OAuthValidationError::InvalidRedirectUri);
    }
    let scopes = match import_history {
        Some(history) => provider.import_scopes(history),
        None => provider.login_scopes(),
    };
    let query = [
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("state", state),
        ("code_challenge_method", "S256"),
        ("code_challenge", code_challenge),
        ("scope", &scopes.join(" ")),
    ]
    .into_iter()
    .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
    .collect::<Vec<_>>()
    .join("&");
    Ok(format!("{}?{query}", provider.authorization_endpoint()))
}

pub fn validate_oauth_state(expected: &str, received: &str) -> Result<(), OAuthValidationError> {
    if !expected.is_empty() && expected == received {
        Ok(())
    } else {
        Err(OAuthValidationError::StateMismatch)
    }
}

fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .flat_map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                vec![byte as char]
            }
            other => format!("%{other:02X}").chars().collect(),
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalIdentity {
    pub id: ExternalIdentityId,
    pub user_id: UserId,
    pub provider: ExternalProvider,
    pub provider_user_id: String,
    pub login: String,
    pub verified_emails: Vec<String>,
    pub linked_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportState {
    Queued,
    Running,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ImportJob {
    pub id: ImportJobId,
    pub user_id: UserId,
    pub provider: ExternalProvider,
    pub state: ImportState,
    pub cursor: Option<String>,
    pub imported: u64,
    pub skipped: u64,
    pub failed: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ImportItem {
    pub id: ImportItemId,
    pub job_id: ImportJobId,
    pub source_url: String,
    pub target_owner: String,
    pub target_name: String,
    pub state: ImportState,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ImportValidationError {
    #[error("source URL must use HTTPS")]
    InsecureSource,
    #[error("source host is not an allowed provider")]
    SourceHostNotAllowed,
    #[error("source URL contains credentials or a redirect target")]
    SourceCredentials,
    #[error("repository name is unsafe")]
    UnsafeRepositoryName,
}

pub fn validate_import_source(
    provider: ExternalProvider,
    source_url: &str,
) -> Result<(), ImportValidationError> {
    let prefix = "https://";
    let rest = source_url
        .strip_prefix(prefix)
        .ok_or(ImportValidationError::InsecureSource)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return Err(ImportValidationError::SourceCredentials);
    }
    if !authority.eq_ignore_ascii_case(provider.host()) {
        return Err(ImportValidationError::SourceHostNotAllowed);
    }
    let mut parts = rest.split('/').skip(1);
    validate_import_repository_name(parts.next().unwrap_or_default())?;
    let repo = parts.next().unwrap_or_default();
    validate_import_repository_name(repo.strip_suffix(".git").unwrap_or(repo))?;
    if parts.next().is_some() || rest.contains(['?', '#']) {
        return Err(ImportValidationError::UnsafeRepositoryName);
    }
    Ok(())
}

pub fn validate_import_repository_name(name: &str) -> Result<(), ImportValidationError> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.is_empty()
        || name.len() > 100
        || name.starts_with(['.', '-'])
        || name.ends_with('.')
        || name.to_ascii_lowercase().ends_with(".git")
        || matches!(stem.as_str(), "aux" | "con" | "prn" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit())
        || name.contains("..")
        || name.contains(['/', '\\', '\0'])
        || !name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        return Err(ImportValidationError::UnsafeRepositoryName);
    }
    Ok(())
}

pub fn mirror_clone_argv(
    provider: ExternalProvider,
    source_url: &str,
    destination: &str,
) -> Result<Vec<String>, ImportValidationError> {
    validate_import_source(provider, source_url)?;
    validate_import_repository_name(destination)?;
    Ok(vec![
        "git".into(),
        "-c".into(),
        "protocol.file.allow=never".into(),
        "-c".into(),
        "protocol.ext.allow=never".into(),
        "-c".into(),
        "transfer.fsckObjects=true".into(),
        "-c".into(),
        "http.followRedirects=false".into(),
        "clone".into(),
        "--mirror".into(),
        "--".into(),
        source_url.into(),
        destination.into(),
    ])
}

pub fn redact_import_text(value: &str, tokens: &[&str]) -> String {
    let mut output = value.to_owned();
    for token in tokens.iter().copied().filter(|token| !token.is_empty()) {
        output = output.replace(token, "[REDACTED]");
    }
    output
}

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
    Push,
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
        Push | CreatePullRequest => {
            matches!(role, Role::Owner | Role::Maintainer | Role::Developer)
        }
        Review => matches!(role, Role::Owner | Role::Maintainer | Role::Developer),
        Merge => matches!(role, Role::Owner | Role::Maintainer),
        Admin => matches!(role, Role::Owner),
    }
}

macro_rules! run_states {
    ($($state:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
        #[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
        #[serde(rename_all = "PascalCase")]
        pub enum RunState { $($state),+ }

        impl RunState {
            pub const ALL: &'static [Self] = &[$(Self::$state),+];

            pub fn as_str(self) -> &'static str {
                match self { $(Self::$state => stringify!($state)),+ }
            }

            // SQLite stores the literal state name, never a JSON string.
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $(stringify!($state) => Some(Self::$state),)+ _ => None }
            }
        }
    };
}

run_states! {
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

impl RunState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::RolledBack | Self::Cancelled)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DomainError {
    #[error("invalid run transition from {from:?} to {to:?}")]
    InvalidTransition { from: RunState, to: RunState },
}

pub fn transition(from: RunState, to: RunState) -> Result<RunState, DomainError> {
    use RunState::*;
    let allowed = match (from, to) {
        (_, Paused | Cancelled | NeedsHuman) => !from.is_terminal() && from != Merged && from != to,
        (Created, Queued)
        | (Queued, Planning)
        | (Planning | Rework, Working)
        | (Working, PrCreated)
        | (PrCreated, Reviewing)
        | (Reviewing, Rework | Approved | MergeConflict)
        | (MergeConflict, Rework)
        | (Approved, Merging)
        | (Merging, Merged | MergeConflict)
        | (Merged, Deploying)
        | (Deploying, Verifying | DeployFailed)
        | (Verifying, Succeeded | VerifyFailed)
        | (DeployFailed | VerifyFailed, RollingBack)
        | (RollingBack, RolledBack)
        | (Paused, Queued | Reviewing | Working) => true,
        _ => false,
    };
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
    fn every_run_transition_obeys_lifecycle_and_gate_invariants() {
        use RunState::*;
        for &from in RunState::ALL {
            for &to in RunState::ALL {
                // Check the entry conditions of each destination, including
                // every negative case, independently of the outgoing edges.
                let allowed = match to {
                    Created => false,
                    Queued => matches!(from, Created | Paused),
                    Planning => from == Queued,
                    Working => matches!(from, Planning | Rework | Paused),
                    PrCreated => from == Working,
                    Reviewing => matches!(from, PrCreated | Paused),
                    Rework => matches!(from, Reviewing | MergeConflict),
                    MergeConflict => matches!(from, Reviewing | Merging),
                    Approved => from == Reviewing,
                    Merging => from == Approved,
                    Merged => from == Merging,
                    Deploying => from == Merged,
                    Verifying | DeployFailed => from == Deploying,
                    Succeeded | VerifyFailed => from == Verifying,
                    RollingBack => matches!(from, DeployFailed | VerifyFailed),
                    RolledBack => from == RollingBack,
                    Paused | Cancelled | NeedsHuman => {
                        !matches!(from, Merged | Succeeded | RolledBack | Cancelled) && from != to
                    }
                };
                let expected = allowed
                    .then_some(to)
                    .ok_or(DomainError::InvalidTransition { from, to });
                assert_eq!(transition(from, to), expected, "{from:?} -> {to:?}");
            }
        }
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

    #[test]
    fn imports_are_limited_to_provider_hosts_and_safe_clone_flags() {
        assert!(
            validate_import_source(ExternalProvider::Github, "https://github.com/acme/api").is_ok()
        );
        assert!(
            validate_import_source(ExternalProvider::Github, "https://gitee.com/acme/api").is_err()
        );
        let args = mirror_clone_argv(ExternalProvider::Gitee, "https://gitee.com/acme/api", "api")
            .unwrap();
        assert!(args.contains(&"protocol.file.allow=never".to_owned()));
        assert!(args.contains(&"protocol.ext.allow=never".to_owned()));
        assert!(validate_import_repository_name("../api").is_err());
        for path in [
            "owner/repo?token=x",
            "owner/repo#x",
            "owner/repo/extra",
            "owner/..",
            "owner/.git",
            "owner/CON.txt",
            "owner/-flag",
            "owner/%2F",
        ] {
            assert!(validate_import_source(
                ExternalProvider::Github,
                &format!("https://github.com/{path}")
            )
            .is_err());
        }
    }

    #[test]
    fn oauth_authorization_uses_minimal_or_import_scopes_and_pkce() {
        let login = build_oauth_authorization_url(
            ExternalProvider::Github,
            "client",
            "https://jewel.example.com/oauth/callback",
            "state-1",
            "challenge-1",
            None,
        )
        .unwrap();
        assert!(login.starts_with("https://github.com/login/oauth/authorize?"));
        assert!(login.contains("scope=read%3Auser%20user%3Aemail"));
        assert!(!login.contains("repo"));
        assert!(login.contains("code_challenge_method=S256"));
        let migration = build_oauth_authorization_url(
            ExternalProvider::Gitee,
            "client",
            "https://jewel.example.com/oauth/callback",
            "state-1",
            "challenge-1",
            Some(true),
        )
        .unwrap();
        assert!(migration.contains("projects"));
        assert!(migration.contains("pull_requests"));
    }

    #[test]
    fn oauth_state_and_redirect_validation_rejects_unsafe_values() {
        assert!(validate_oauth_state("state", "state").is_ok());
        assert_eq!(
            validate_oauth_state("state", "other"),
            Err(OAuthValidationError::StateMismatch)
        );
        assert_eq!(
            build_oauth_authorization_url(
                ExternalProvider::Github,
                "client",
                "http://evil.example.com/callback",
                "state",
                "challenge",
                None,
            ),
            Err(OAuthValidationError::InvalidRedirectUri)
        );
    }

    #[test]
    fn import_logs_redact_tokens() {
        assert_eq!(
            redact_import_text("Authorization: Bearer abc", &["abc"]),
            "Authorization: Bearer [REDACTED]"
        );
    }
}
