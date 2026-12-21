// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe foundations for bare Git repository management.
use jewel_core::MergeMethod;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;
mod handoff;
mod linear;
mod review_diff;
mod tag_edit;
mod tag_page;
pub use handoff::{handoff_base, handoff_checkout, prepare_handoff, HandoffCommit};
pub use linear::prepare_linear;
pub use review_diff::{child_diff, DiffFile};
pub use tag_edit::{edit_tag, TagEdit};
#[derive(Debug, Error)]
pub enum GitError {
    #[error("git_storage_full")]
    StorageFull,
    #[error("repository path escapes the data directory")]
    PathEscape,
    #[error("git operation failed: {0}")]
    Operation(String),
    #[error("repository does not exist")]
    NotFound,
    #[error("invalid ref name")]
    InvalidRef,
    #[error("protected branch cannot be updated directly")]
    ProtectedBranch,
    #[error("repository write access revoked")]
    AccessRevoked,
    #[error("tag_authorization_unavailable")]
    TagAuthorizationUnavailable,
    #[error("agent token may only update the agent branch prefix")]
    AgentBranch,
    #[error("merge conflicts in {0:?}")]
    MergeConflict(Vec<String>),
    #[error("rebase_unavailable")]
    RebaseUnavailable,
    #[error("compare-and-swap update rejected")]
    CasRejected,
    #[error("invalid repository path")]
    InvalidPath,
    #[error("changed path limit exceeded")]
    ChangedPathLimit,
    #[error("workflow file limit exceeded")]
    WorkflowFileLimit,
    #[error("file path is occupied")]
    PathOccupied,
    #[error("object is not a text blob")]
    NotText,
    #[error("invalid checkpoint input: {0}")]
    InvalidValue(String),
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TreeEntry {
    pub name: String,
    pub kind: String,
    pub mode: String,
    pub object_id: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct CommitSummary {
    pub id: String,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct BranchSummary {
    pub name: String,
    pub object_id: String,
    pub author: String,
    pub committed_at: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TagSummary {
    pub name: String,
    pub object_id: String,
    pub annotated: bool,
    pub commit_id: Option<String>,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct DiffSummary {
    pub source_branch: String,
    pub target_branch: String,
    pub source_oid: String,
    pub target_oid: String,
    pub patch: String,
    pub files: Vec<DiffFile>,
}

#[derive(Debug, Clone)]
pub struct FileChange {
    pub path: String,
    pub content: Option<String>,
    pub previous_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct CommitResult {
    pub commit_id: String,
    pub branch: String,
    pub previous_head: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct CheckpointResult {
    pub ref_name: String,
    pub commit_id: String,
    #[schema(required = true)]
    pub previous_commit: Option<String>,
}
pub fn bare_repo_path(data_dir: &Path, owner: &str, name: &str) -> Result<PathBuf, GitError> {
    if owner.is_empty()
        || name.is_empty()
        || [owner, name].iter().any(|part| {
            part == &"."
                || part == &".."
                || part.contains('/')
                || part.contains('\\')
                || part.contains("..")
                || part.chars().any(|character| {
                    !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
                })
        })
    {
        return Err(GitError::PathEscape);
    }
    Ok(data_dir
        .join("repos")
        .join(owner)
        .join(format!("{name}.git")))
}

/// Create a bare repository using an argument-array command invocation.
pub fn init_bare(data_dir: &Path, owner: &str, name: &str) -> Result<PathBuf, GitError> {
    init_bare_with_branch(data_dir, owner, name, "main")
}

pub fn init_bare_with_branch(
    data_dir: &Path,
    owner: &str,
    name: &str,
    default_branch: &str,
) -> Result<PathBuf, GitError> {
    let path = bare_repo_path(data_dir, owner, name)?;
    init_bare_at(&path, default_branch)?;
    Ok(path)
}

/// Initialize a fresh bare repository at a caller-controlled staging path.
pub fn init_bare_at(path: &Path, default_branch: &str) -> Result<(), GitError> {
    validate_branch(default_branch)?;
    std::fs::create_dir_all(path.parent().ok_or(GitError::PathEscape)?)
        .map_err(|e| GitError::Operation(e.to_string()))?;
    std::fs::create_dir(path).map_err(|e| GitError::Operation(e.to_string()))?;
    // In particular, inherited GIT_DIR, object storage and init templates
    // must not redirect writes outside the private staging directory.
    let mut git = Command::new("git");
    git.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "COMSPEC",
        "PATHEXT",
    ] {
        if let Some(value) = std::env::var_os(key) {
            git.env(key, value);
        }
    }
    let output = git
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "init",
            "--bare",
            "--template=",
            "--initial-branch",
            default_branch,
            "--",
        ])
        .arg(path)
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if !output.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(())
}

pub fn validate_branch(branch: &str) -> Result<(), GitError> {
    if branch.is_empty()
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.contains("..")
        || branch.contains(['\\', ' ', '~', '^', ':', '?', '*', '['])
        || branch.chars().any(char::is_control)
        || branch.ends_with('.')
        || branch.contains("@{")
        || branch
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
    {
        return Err(GitError::InvalidRef);
    }
    Ok(())
}

pub fn validate_push_ref(
    ref_name: &str,
    agent: bool,
    protected_branches: &[&str],
) -> Result<(), GitError> {
    let branch = ref_name
        .strip_prefix("refs/heads/")
        .ok_or(GitError::InvalidRef)?;
    validate_branch(branch)?;
    if protected_branches.contains(&branch) {
        return Err(GitError::ProtectedBranch);
    }
    if agent && !branch.starts_with("agent/") {
        return Err(GitError::AgentBranch);
    }
    Ok(())
}

pub fn update_ref_cas(
    repo: &Path,
    ref_name: &str,
    new_oid: &str,
    expected_old: Option<&str>,
) -> Result<(), GitError> {
    if !(ref_name.starts_with("refs/heads/") || ref_name.starts_with("refs/jewel/runs/"))
        || ref_name.contains(['\0', ' ', '\n', '\r', '\t'])
    {
        return Err(GitError::InvalidRef);
    }
    check_oid(new_oid)?;
    let current = match expected_old {
        None => optional_ref(repo, ref_name)?,
        Some("") => None,
        Some(old) => {
            check_oid(old)?;
            Some(old.to_owned())
        }
    };
    let commands = match current {
        Some(old) => format!("update {ref_name} {new_oid} {old}\n"),
        None => format!("create {ref_name} {new_oid}\n"),
    };
    publish_refs(repo, &commands, |_| Ok(()))
}

/// Append a redacted Agent checkpoint to a private, non-business ref.
///
/// The checkpoint ref is deliberately separate from `refs/heads/*`. Each
/// commit has the previous checkpoint as its parent and the final ref update
/// uses CAS, so concurrent writers cannot silently rewrite the chain.
pub fn append_checkpoint(
    repo: &Path,
    run_id: &str,
    business_commit: &str,
    files: &[FileChange],
    message: &str,
    expected_old: Option<&str>,
) -> Result<CheckpointResult, GitError> {
    append_checkpoint_checked(
        repo,
        run_id,
        business_commit,
        files,
        message,
        expected_old,
        |_, _| Ok(()),
    )
}

/// Recheck controller policy after object creation but before moving either ref.
pub fn append_checkpoint_checked(
    repo: &Path,
    run_id: &str,
    business_commit: &str,
    files: &[FileChange],
    message: &str,
    expected_old: Option<&str>,
    before_publish: impl FnOnce(&Path, &CheckpointResult) -> Result<(), GitError>,
) -> Result<CheckpointResult, GitError> {
    validate_checkpoint_run_id(run_id)?;
    if files.is_empty() || message.trim().is_empty() || !full_oid(business_commit) {
        return Err(GitError::InvalidValue("invalid checkpoint input".into()));
    }
    let ref_name = format!("refs/jewel/runs/{run_id}");
    let current = optional_ref(repo, &ref_name)?;
    if current.as_deref() != expected_old
        || branch_head(repo, &format!("agent/{run_id}"))? != business_commit
    {
        return Err(GitError::CasRejected);
    }
    let result = prepare_checkpoint(repo, ref_name, current, files, message)?;
    result.publish(
        repo,
        &format!("verify refs/heads/agent/{run_id} {business_commit}"),
        |path| before_publish(path, &result),
    )?;
    Ok(result)
}

/// The caller serializes all publishers for this run until reconciliation.
/// Verify under a ref lock: a surviving update-ref process may still own the
/// lock after the controller exits. A plain read could discard its intent.
pub fn reconcile_checkpoint(
    repo: &Path,
    run: &str,
    previous: Option<&str>,
    checkpoint: &str,
) -> Result<bool, GitError> {
    validate_checkpoint_run_id(run)?;
    check_oid(checkpoint)?;
    if let Some(parent) = previous {
        check_oid(parent)?;
    }
    let name = format!("refs/jewel/runs/{run}");
    let head = optional_ref(repo, &name)?;
    let published = head.as_deref() == Some(checkpoint);
    if published {
        let parents = run_git(repo, &["show", "-s", "--format=%P", checkpoint, "--"], None)?;
        if parents.trim() != previous.unwrap_or_default() {
            return Err(GitError::CasRejected);
        }
    } else if head.as_deref() != previous {
        return Err(GitError::CasRejected);
    }
    let oid = head.unwrap_or_else(|| "0".repeat(checkpoint.len()));
    publish_refs(repo, &format!("verify {name} {oid}\n"), |_| Ok(()))?;
    Ok(published)
}

impl CheckpointResult {
    fn publish(
        &self,
        repo: &Path,
        business_command: &str,
        before_publish: impl FnOnce(&Path) -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        let write = match &self.previous_commit {
            Some(old) => format!("update {} {} {old}", self.ref_name, self.commit_id),
            None => format!("create {} {}", self.ref_name, self.commit_id),
        };
        let commands = format!("{business_command}\n{write}\n");
        publish_refs(repo, &commands, before_publish)
    }
}

fn prepare_checkpoint(
    repo: &Path,
    ref_name: String,
    current: Option<String>,
    files: &[FileChange],
    message: &str,
) -> Result<CheckpointResult, GitError> {
    for file in files {
        validate_relative_path(&file.path)?;
        if file.content.is_none() || file.path.len() > 256 {
            return Err(GitError::InvalidPath);
        }
        if file
            .content
            .as_ref()
            .is_some_and(|content| content.len() > 4 * 1024 * 1024)
        {
            return Err(GitError::Operation("checkpoint file is too large".into()));
        }
    }
    let index_path =
        std::env::temp_dir().join(format!("jewel-checkpoint-{}", uuid::Uuid::now_v7()));
    let index = index_path.to_string_lossy().into_owned();
    let result = (|| {
        // Each bundle is a snapshot. Never inherit files from legacy checkpoints.
        run_git(repo, &["read-tree", "--empty"], Some((&index, "")))?;
        for file in files {
            let content = file.content.as_deref().ok_or(GitError::InvalidPath)?;
            let blob = hash_blob(repo, content)?;
            let cache_info = format!("100644,{blob},{}", file.path);
            run_git(
                repo,
                &["update-index", "--add", "--cacheinfo", &cache_info],
                Some((&index, "")),
            )?;
        }
        let tree = run_git(repo, &["write-tree"], Some((&index, "")))?;
        let mut args = vec!["commit-tree", tree.trim()];
        if let Some(parent) = current.as_deref() {
            args.extend(["-p", parent]);
        }
        args.extend(["-m", message]);
        let commit = Command::new("git")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Jewel Agent")
            .env("GIT_AUTHOR_EMAIL", "agent@localhost")
            .env("GIT_COMMITTER_NAME", "Jewel Agent")
            .env("GIT_COMMITTER_EMAIL", "agent@localhost")
            .output()
            .map_err(|error| GitError::Operation(error.to_string()))?;
        if !commit.status.success() {
            return Err(GitError::Operation(
                String::from_utf8_lossy(&commit.stderr).trim().to_owned(),
            ));
        }
        let commit_id = String::from_utf8_lossy(&commit.stdout).trim().to_owned();
        Ok(CheckpointResult {
            ref_name,
            commit_id,
            previous_commit: current,
        })
    })();
    let _ = std::fs::remove_file(index_path);
    result
}

/// Apply a batch of file changes to a branch without creating a worktree.
///
/// The temporary index is derived from the expected commit, then written as a
/// tree and committed. The final ref update is compare-and-swap, so a stale
/// browser editor cannot overwrite a newer push.
pub fn commit_files_cas(
    repo: &Path,
    branch: &str,
    expected_head: &str,
    message: &str,
    author_name: &str,
    author_email: &str,
    changes: &[FileChange],
) -> Result<CommitResult, GitError> {
    commit_edit_cas(
        repo,
        EditTarget {
            branch,
            create_from: None,
            create_only: &[],
            before_publish: &|_| Ok(()),
        },
        expected_head,
        message,
        author_name,
        author_email,
        changes,
    )
}

pub struct EditTarget<'a> {
    pub branch: &'a str,
    pub create_from: Option<&'a str>,
    pub create_only: &'a [String],
    pub before_publish: &'a dyn Fn(&Path) -> Result<(), GitError>,
}

pub fn validate_new_path(path: &str) -> Result<(), GitError> {
    validate_relative_path(path)?;
    if path.is_empty()
        || path.len() > 1024
        || path.split('/').count() > 16
        || path.chars().any(char::is_control)
        || path.contains([':', '<', '>', '"', '|', '?', '*'])
        || path.split('/').any(|part| {
            part.len() > 255
                || part.trim() != part
                || part.ends_with('.')
                || part.eq_ignore_ascii_case(".git")
                || part.eq_ignore_ascii_case("git~1")
        })
    {
        return Err(GitError::InvalidPath);
    }
    Ok(())
}

/// Check an immutable tree, including every ancestor. A missing leaf alone is
/// not sufficient: Git must never replace a file, symlink or submodule by a directory.
pub fn check_new_file(repo: &Path, head: &str, path: &str) -> Result<(), GitError> {
    check_oid(head)?;
    validate_new_path(path)?;
    // -t reports exactly the existing ancestor trees, but omits a blocking
    // non-directory parent. Check the first unresolved component explicitly.
    let entries = run_git(
        repo,
        &["--literal-pathspecs", "ls-tree", "-tz", head, "--", path],
        None,
    )?;
    let mut prefixes = path
        .match_indices('/')
        .map(|(i, _)| &path[..i])
        .chain([path]);
    for entry in entries.split_terminator('\0') {
        let Some((meta, name)) = entry.split_once('\t') else {
            return Err(GitError::InvalidPath);
        };
        if !meta.starts_with("040000 tree ") || prefixes.next() != Some(name) {
            return Err(GitError::PathOccupied);
        }
    }
    let missing = prefixes.next().ok_or(GitError::PathOccupied)?;
    if missing != path
        && !run_git(
            repo,
            &["--literal-pathspecs", "ls-tree", "-z", head, "--", missing],
            None,
        )?
        .is_empty()
    {
        return Err(GitError::PathOccupied);
    }
    Ok(())
}

fn check_additions(create_only: &[String], changes: &[FileChange]) -> Result<(), GitError> {
    for path in create_only {
        let overlaps = |other: &str| {
            other == path
                || other.strip_prefix(path).is_some_and(|s| s.starts_with('/'))
                || path.strip_prefix(other).is_some_and(|s| s.starts_with('/'))
        };
        let mut matching = changes.iter().filter(|change| {
            overlaps(&change.path) || change.previous_path.as_deref().is_some_and(overlaps)
        });
        if !matching.next().is_some_and(|change| {
            change.path == *path
                && change.previous_path.is_none()
                && change
                    .content
                    .as_ref()
                    .is_some_and(|text| !text.contains('\0'))
        }) || matching.next().is_some()
        {
            return Err(GitError::InvalidPath);
        }
    }
    Ok(())
}

/// An absent default branch alone is insufficient: another branch or tag may
/// already contain history. Check again while holding the target ref lock.
pub fn check_initial_branch(repo: &Path, branch: &str) -> Result<(), GitError> {
    check_empty_refs(repo, branch, false)
}

fn check_empty_refs(repo: &Path, branch: &str, prepared: bool) -> Result<(), GitError> {
    validate_branch(branch)?;
    if branch.starts_with("agent/")
        || run_git(repo, &["symbolic-ref", "--no-recurse", "HEAD"], None)?
            .trim_end_matches(['\r', '\n'])
            != format!("refs/heads/{branch}")
    {
        return Err(GitError::ProtectedBranch);
    }
    reject_symbolic_ref(repo, &format!("refs/heads/{branch}"))?;
    let refs = git_output(repo, "for-each-ref", &["--count=1", "--format=%(refname)"])?;
    if !refs.status.success() || !refs.stdout.is_empty() || !refs.stderr.is_empty() {
        return Err(GitError::CasRejected);
    }
    // for-each-ref silently omits dangling symbolic refs. In our files
    // backend the only loose file allowed during prepare is our own lock.
    let lock = repo.join(format!("refs/heads/{branch}.lock"));
    let mut dirs = vec![repo.join("refs")];
    let mut remaining = 4096;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).map_err(|_| GitError::CasRejected)? {
            if remaining == 0 {
                return Err(GitError::CasRejected);
            }
            remaining -= 1;
            let entry = entry.map_err(|_| GitError::CasRejected)?;
            let kind = entry.file_type().map_err(|_| GitError::CasRejected)?;
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if !prepared || !kind.is_file() || entry.path() != lock {
                return Err(GitError::CasRejected);
            }
        }
    }
    Ok(())
}

/// Caller holds the same per-repository reservation as receive-pack.
pub fn commit_initial_cas(
    repo: &Path,
    branch: &str,
    message: &str,
    author_name: &str,
    author_email: &str,
    changes: &[FileChange],
    before_publish: impl FnOnce(&Path) -> Result<(), GitError>,
) -> Result<CommitResult, GitError> {
    check_initial_branch(repo, branch)?;
    let mut paths = Vec::with_capacity(changes.len());
    for change in changes {
        validate_new_path(&change.path)?;
        paths.push(change.path.clone());
    }
    check_additions(&paths, changes)?;
    let commit_id = prepare_commit(repo, None, message, author_name, author_email, changes)?;
    let commands = format!("create refs/heads/{branch} {commit_id}\n");
    publish_refs(repo, &commands, |locked| {
        check_empty_refs(locked, branch, true)?;
        before_publish(locked)
    })?;
    Ok(CommitResult {
        commit_id,
        branch: branch.to_owned(),
        previous_head: String::new(),
    })
}

/// For a protected source, create only the finished topic branch, in the
/// same Git transaction that verifies the editor's original base.
pub fn commit_edit_cas(
    repo: &Path,
    target: EditTarget<'_>,
    expected_head: &str,
    message: &str,
    author_name: &str,
    author_email: &str,
    changes: &[FileChange],
) -> Result<CommitResult, GitError> {
    let EditTarget {
        branch,
        create_from,
        create_only,
        before_publish,
    } = target;
    check_oid(expected_head)?;
    validate_push_ref(&format!("refs/heads/{branch}"), false, &["main"])?;
    let current_head = branch_head(repo, create_from.unwrap_or(branch))?;
    if current_head != expected_head {
        return Err(GitError::CasRejected);
    }
    check_additions(create_only, changes)?;
    for path in create_only {
        check_new_file(repo, expected_head, path)?;
    }
    let commit_id = prepare_commit(
        repo,
        Some(expected_head),
        message,
        author_name,
        author_email,
        changes,
    )?;
    let commands = if let Some(source) = create_from {
        format!(
            "verify refs/heads/{source} {expected_head}\ncreate refs/heads/{branch} {commit_id}\n"
        )
    } else {
        format!("update refs/heads/{branch} {commit_id} {expected_head}\n")
    };
    publish_refs(repo, &commands, before_publish)?;
    Ok(CommitResult {
        commit_id,
        branch: branch.to_owned(),
        previous_head: expected_head.to_owned(),
    })
}

/// Build objects before acquiring the database writer lock. Both refs move in
/// one Git transaction, or neither moves if the worker saw a stale checkout.
pub struct AgentPublication {
    repo: PathBuf,
    business_command: String,
    base: String,
    revision: String,
    checkpoint: CheckpointResult,
}

impl AgentPublication {
    /// The new commit still has the human checkout as its parent. Only the
    /// expected public PR head differs, and only on rework.
    pub fn after_handoff(mut self, original: &str) -> Result<Self, GitError> {
        check_oid(original)?;
        if !git_output(
            &self.repo,
            "--no-replace-objects",
            &["merge-base", "--is-ancestor", original, &self.base],
        )?
        .status
        .success()
        {
            return Err(GitError::CasRejected);
        }
        if rev_parse(&self.repo, &format!("{}^{{tree}}", self.revision))?
            == rev_parse(&self.repo, &format!("{original}^{{tree}}"))?
        {
            return Err(GitError::InvalidValue("empty combined diff".into()));
        }
        if self.checkpoint.previous_commit.is_some() {
            let run = self
                .checkpoint
                .ref_name
                .strip_prefix("refs/jewel/runs/")
                .ok_or(GitError::InvalidRef)?;
            self.business_command =
                format!("update refs/heads/agent/{run} {} {original}", self.revision);
        }
        Ok(self)
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn checkpoint(&self) -> &CheckpointResult {
        &self.checkpoint
    }

    /// The receipt is armed only by the live publisher under the SQLite writer
    /// lock. A surviving update-ref cannot commit after recovery removes it.
    pub fn publish(&self, attempt: &str) -> Result<(), GitError> {
        self.publish_checked(attempt, |_| Ok(()))
    }

    pub fn publish_checked(
        &self,
        attempt: &str,
        before_publish: impl FnOnce(&Path) -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        let receipt = publication_ref(attempt)?;
        publish_refs(
            &self.repo,
            &format!("create {receipt} {}\n", self.base),
            |_| Ok(()),
        )?;
        let command = format!(
            "{}\nupdate {receipt} {} {}",
            self.business_command, self.revision, self.base
        );
        self.checkpoint
            .publish(&self.repo, &command, before_publish)
    }
}

fn publication_ref(attempt: &str) -> Result<String, GitError> {
    validate_checkpoint_run_id(attempt)?;
    Ok(format!("refs/jewel/publications/{attempt}"))
}

fn optional_ref(repo: &Path, name: &str) -> Result<Option<String>, GitError> {
    let out = git_output(repo, "show-ref", &["--verify", "--hash", "--quiet", name])?;
    match out.status.code() {
        Some(1) => {
            // show-ref also reports a dangling symbolic receipt as missing.
            reject_symbolic_ref(repo, name)?;
            Ok(None)
        }
        Some(0) => direct_ref(repo, name).map(Some),
        _ => Err(GitError::InvalidRef),
    }
}

/// Never publish from recovery. Both linear histories must agree with the
/// attempt receipt, including when either ref has since advanced.
pub fn reconcile_publication(
    repo: &Path,
    attempt: &str,
    run: &str,
    base: &str,
    revision: &str,
    previous: Option<&str>,
    checkpoint: &str,
) -> Result<bool, GitError> {
    validate_checkpoint_run_id(run)?;
    for oid in [base, revision, checkpoint].into_iter().chain(previous) {
        check_oid(oid)?;
    }
    let receipt = publication_ref(attempt)?;
    let published = match optional_ref(repo, &receipt)?.as_deref() {
        Some(oid) if oid == revision => true,
        Some(oid) if oid == base => {
            publish_refs(repo, &format!("delete {receipt} {base}\n"), |_| Ok(()))?;
            false
        }
        None => false,
        _ => return Err(GitError::CasRejected),
    };
    for (name, expected, parent) in [
        (format!("refs/heads/agent/{run}"), revision, Some(base)),
        (format!("refs/jewel/runs/{run}"), checkpoint, previous),
    ] {
        let head = optional_ref(repo, &name)?;
        if !published && (head.is_none() || head.as_deref() == parent) {
            continue;
        }
        let head = head.ok_or(GitError::CasRejected)?;
        let actual = run_git(
            repo,
            &[
                "--no-replace-objects",
                "show",
                "-s",
                "--format=%P",
                expected,
                "--",
            ],
            None,
        )?;
        if actual.trim() != parent.unwrap_or_default() {
            return Err(GitError::CasRejected);
        }
        let contains = git_output(
            repo,
            "--no-replace-objects",
            &["merge-base", "--is-ancestor", expected, &head],
        )?;
        if contains.status.code() != Some(if published { 0 } else { 1 }) {
            return Err(GitError::CasRejected);
        }
    }
    Ok(published)
}

pub fn prepare_agent_publication(
    repo: &Path,
    run: &str,
    base: &str,
    previous: Option<String>,
    changes: &[FileChange],
    bundle: impl FnOnce(&str) -> Result<Vec<FileChange>, GitError>,
) -> Result<AgentPublication, GitError> {
    validate_checkpoint_run_id(run)?;
    if !full_oid(base)
        || previous.as_deref().is_some_and(|s| !full_oid(s))
        || changes.is_empty()
        || changes
            .iter()
            .any(|change| change.content.is_none() || change.previous_path.is_some())
    {
        return Err(GitError::InvalidValue("invalid agent changes".into()));
    }
    let revision = prepare_commit(
        repo,
        Some(base),
        &format!("Apply Agent changes for {run}"),
        "Jewel Agent",
        "agent@localhost",
        changes,
    )?;
    if rev_parse(repo, &format!("{revision}^{{tree}}"))?
        == rev_parse(repo, &format!("{base}^{{tree}}"))?
    {
        return Err(GitError::InvalidValue("empty agent diff".into()));
    }
    let files = bundle(&revision)?;
    if files.is_empty() {
        return Err(GitError::InvalidValue("missing checkpoint".into()));
    }
    let branch = format!("refs/heads/agent/{run}");
    let business_command = if previous.is_some() {
        format!("update {branch} {revision} {base}")
    } else {
        format!("create {branch} {revision}")
    };
    let checkpoint = prepare_checkpoint(
        repo,
        format!("refs/jewel/runs/{run}"),
        previous,
        &files,
        &format!("Checkpoint for {revision}"),
    )?;
    Ok(AgentPublication {
        repo: repo.into(),
        business_command,
        base: base.into(),
        revision,
        checkpoint,
    })
}

fn existing_mode(repo: &Path, head: &str, path: &str) -> Result<Option<&'static str>, GitError> {
    if path.is_empty() {
        return Err(GitError::InvalidPath);
    }
    let entry = run_git(
        repo,
        &["--literal-pathspecs", "ls-tree", "-z", head, "--", path],
        None,
    )?;
    match entry.split(' ').next() {
        Some("") => Ok(None),
        Some("100644") => Ok(Some("100644")),
        Some("100755") => Ok(Some("100755")),
        _ => Err(GitError::NotText),
    }
}

fn prepare_commit(
    repo: &Path,
    parent: Option<&str>,
    message: &str,
    author_name: &str,
    author_email: &str,
    changes: &[FileChange],
) -> Result<String, GitError> {
    if message.trim().is_empty()
        || author_name.trim().is_empty()
        || author_email.trim().is_empty()
        || changes.is_empty()
    {
        return Err(GitError::Operation("invalid commit input".into()));
    }
    let mut touched = std::collections::BTreeSet::new();
    for change in changes {
        validate_relative_path(&change.path)?;
        if change.path.is_empty() || !touched.insert(change.path.as_str()) {
            return Err(GitError::InvalidPath);
        }
        if let Some(previous_path) = &change.previous_path {
            validate_relative_path(previous_path)?;
            if change.content.is_none() || !touched.insert(previous_path.as_str()) {
                return Err(GitError::InvalidPath);
            }
        }
        if let Some(content) = &change.content {
            if content.len() > 4 * 1024 * 1024 {
                return Err(GitError::Operation("file is too large to commit".into()));
            }
        }
    }
    let index_path = std::env::temp_dir().join(format!("jewel-index-{}", uuid::Uuid::now_v7()));
    let index = index_path.to_string_lossy().into_owned();
    let result = (|| {
        run_git(
            repo,
            &["read-tree", parent.unwrap_or("--empty")],
            Some((&index, "")),
        )?;
        for change in changes {
            let old = change.previous_path.as_deref().unwrap_or(&change.path);
            let mode = parent
                .map(|head| existing_mode(repo, head, old))
                .transpose()?
                .flatten();
            // --force-remove still requires a worktree on some Git versions.
            // Mode zero removes a literal NUL-delimited path from the index.
            if change.previous_path.is_some() || change.content.is_none() {
                let head = parent.ok_or(GitError::InvalidPath)?;
                mode.ok_or(GitError::NotFound)?;
                if change.previous_path.is_some() {
                    check_new_file(repo, head, &change.path)?;
                }
                let removal = format!("0 {}\t{old}\0", "0".repeat(head.len()));
                run_git(
                    repo,
                    &["update-index", "-z", "--index-info"],
                    Some((&index, &removal)),
                )?;
            }
            if let Some(content) = &change.content {
                let blob = hash_blob(repo, content)?;
                let cache_info = format!("{},{blob},{}", mode.unwrap_or("100644"), change.path);
                run_git(
                    repo,
                    &["update-index", "--add", "--cacheinfo", &cache_info],
                    Some((&index, "")),
                )?;
            }
        }
        let tree = run_git(repo, &["write-tree"], Some((&index, "")))?;
        let mut command = Command::new("git");
        command.args(["commit-tree", tree.trim()]);
        if let Some(head) = parent {
            command.args(["-p", head]);
        }
        let commit = command
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(["-m", message])
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", author_name)
            .env("GIT_AUTHOR_EMAIL", author_email)
            .env("GIT_COMMITTER_NAME", author_name)
            .env("GIT_COMMITTER_EMAIL", author_email)
            .output()
            .map_err(|error| GitError::Operation(error.to_string()))?;
        if !commit.status.success() {
            return Err(GitError::Operation(
                String::from_utf8_lossy(&commit.stderr).trim().to_owned(),
            ));
        }
        let commit_id = String::from_utf8_lossy(&commit.stdout).trim().to_owned();
        Ok(commit_id)
    })();
    let _ = std::fs::remove_file(&index_path);
    result
}

/// Calculate the tree that would land on the target without publishing a ref.
pub fn merge_tree(
    repo: &Path,
    source_branch: &str,
    target_branch: &str,
    expected_source: &str,
    expected_target: &str,
) -> Result<String, GitError> {
    validate_branch(source_branch)?;
    validate_branch(target_branch)?;
    let source_ref = format!("refs/heads/{source_branch}");
    let target_ref = format!("refs/heads/{target_branch}");
    let source = direct_ref(repo, &source_ref)?;
    let target = direct_ref(repo, &target_ref)?;
    if source != expected_source || target != expected_target || source == target {
        return Err(GitError::CasRejected);
    }
    let result = merge_objects(repo, &target, &source);
    if matches!(result, Err(GitError::MergeConflict(_))) {
        let verify = format!("verify {source_ref} {source}\nverify {target_ref} {target}\n");
        publish_refs(repo, &verify, |_| Ok(()))?;
    }
    result
}

fn merge_objects(repo: &Path, target: &str, source: &str) -> Result<String, GitError> {
    let preview = Command::new("git")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            target,
            source,
        ])
        .current_dir(repo)
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    // Only status 1 denotes a conflict. A Git failure must not spend a rework attempt.
    if !matches!(preview.status.code(), Some(0 | 1)) {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&preview.stderr).trim().to_owned(),
        ));
    }
    let mut fields = preview.stdout.split(|byte| *byte == 0);
    let tree = std::str::from_utf8(fields.next().unwrap_or_default())
        .unwrap_or_default()
        .trim();
    if !matches!(tree.len(), 40 | 64) || !tree.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(GitError::Operation("invalid merge-tree result".into()));
    }
    if !preview.status.success() {
        let paths = fields
            .take_while(|path| !path.is_empty())
            .take(64)
            .map(|path| String::from_utf8_lossy(path).chars().take(512).collect())
            .collect();
        return Err(GitError::MergeConflict(paths));
    }
    Ok(tree.to_owned())
}

pub fn merge_bare_ref(
    repo: &Path,
    source_branch: &str,
    target_branch: &str,
    expected_source: &str,
    expected_target: &str,
    message: &str,
) -> Result<String, GitError> {
    let tree = merge_tree(
        repo,
        source_branch,
        target_branch,
        expected_source,
        expected_target,
    )?;
    let commit = prepare_merge(repo, expected_source, expected_target, &tree, message)?;
    publish_merge(
        repo,
        (source_branch, target_branch),
        expected_source,
        expected_target,
        &commit,
        None,
        |_| Ok(()),
    )?;
    Ok(commit)
}

/// Materialize the exact tested tree without moving either branch.
pub fn prepare_merge(
    repo: &Path,
    source: &str,
    target: &str,
    tree: &str,
    message: &str,
) -> Result<String, GitError> {
    for oid in [source, target, tree] {
        check_oid(oid)?;
    }
    commit_tree(repo, tree, &[target, source], message)
}

fn commit_tree(
    repo: &Path,
    tree: &str,
    parents: &[&str],
    message: &str,
) -> Result<String, GitError> {
    let commit = Command::new("git")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["commit-tree", tree])
        .args(parents.iter().flat_map(|parent| ["-p", *parent]))
        .args(["-m", message])
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Jewel")
        .env("GIT_AUTHOR_EMAIL", "jewel@localhost")
        .env("GIT_COMMITTER_NAME", "Jewel")
        .env("GIT_COMMITTER_EMAIL", "jewel@localhost")
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if !commit.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&commit.stderr).trim().to_owned(),
        ));
    }
    let new_oid = String::from_utf8_lossy(&commit.stdout).trim().to_owned();
    check_oid(&new_oid)?;
    Ok(new_oid)
}

fn receipt_ref(attempt: &str) -> Result<String, GitError> {
    validate_checkpoint_run_id(attempt)?;
    Ok(format!("refs/jewel/merges/{attempt}"))
}

/// A pending receipt points at the old base. Recovery can fence a surviving
/// update-ref process by deleting exactly this value, never a completed merge.
pub fn arm_merge(repo: &Path, attempt: &str, target: &str) -> Result<(), GitError> {
    check_oid(target)?;
    let name = receipt_ref(attempt)?;
    publish_refs(repo, &format!("create {name} {target}\n"), |_| Ok(()))
}

fn disarm_merge(repo: &Path, attempt: &str, target: &str) -> Result<(), GitError> {
    check_oid(target)?;
    let name = receipt_ref(attempt)?;
    publish_refs(repo, &format!("delete {name} {target}\n"), |_| Ok(()))
}

fn merge_receipt(repo: &Path, attempt: &str) -> Result<Option<String>, GitError> {
    optional_ref(repo, &receipt_ref(attempt)?)
}

/// Resolve only an exact publication. A partial ref transaction or a rewritten
/// target requires operator inspection, never a new merge or deployment.
pub fn reconcile_merge(
    repo: &Path,
    (attempt, method): (&str, MergeMethod),
    branch: &str,
    commit: &str,
    tree: &str,
    source: &str,
    target: &str,
) -> Result<bool, GitError> {
    for oid in [commit, tree, source, target] {
        check_oid(oid)?;
    }
    let published = match merge_receipt(repo, attempt)?.as_deref() {
        Some(oid) if oid == commit => true,
        Some(oid) if oid == target => {
            disarm_merge(repo, attempt, target)?;
            false
        }
        None => false,
        _ => return Err(GitError::CasRejected),
    };
    if method != MergeMethod::Merge {
        let pin = optional_ref(repo, &linear::source_ref(attempt, method)?)?;
        if pin.as_deref() != published.then_some(source) {
            return Err(GitError::CasRejected);
        }
    }
    let head = branch_head(repo, branch)?;
    if !published && head == target {
        return Ok(false);
    }
    let actual = run_git(
        repo,
        &[
            "--no-replace-objects",
            "show",
            "-s",
            "--format=%T %P",
            commit,
            "--",
        ],
        None,
    )?;
    let parents = match method {
        MergeMethod::Merge => format!("{target} {source}"),
        MergeMethod::Squash => target.to_owned(),
        MergeMethod::Rebase => linear::verify_replay(repo, source, target, commit)?,
    };
    if actual.trim() != format!("{tree} {parents}") {
        return Err(GitError::CasRejected);
    }
    let contains = git_output(
        repo,
        "--no-replace-objects",
        &["merge-base", "--is-ancestor", commit, &head],
    )?;
    match (published, contains.status.code()) {
        (true, Some(0)) => Ok(true),
        (false, Some(1)) => Ok(false),
        _ => Err(GitError::CasRejected),
    }
}

/// The PR receipt, reviewed source and target are locked in one transaction.
pub fn publish_merge(
    repo: &Path,
    (source_branch, target_branch): (&str, &str),
    source: &str,
    target: &str,
    new_oid: &str,
    attempt: Option<(&str, MergeMethod)>,
    before_publish: impl FnOnce(&Path) -> Result<(), GitError>,
) -> Result<(), GitError> {
    validate_branch(source_branch)?;
    validate_branch(target_branch)?;
    for oid in [source, target, new_oid] {
        check_oid(oid)?;
    }
    let source_ref = format!("refs/heads/{source_branch}");
    let target_ref = format!("refs/heads/{target_branch}");
    let mut commands =
        format!("verify {source_ref} {source}\nupdate {target_ref} {new_oid} {target}\n");
    if let Some((id, method)) = attempt {
        commands.push_str(&format!("update {} {new_oid} {target}\n", receipt_ref(id)?));
        if method != MergeMethod::Merge {
            let pin = linear::source_ref(id, method)?;
            commands.push_str(&format!("create {pin} {source}\n"));
        }
    }
    publish_refs(repo, &commands, before_publish)
}

/// Read policy only from an exact Git object. Absence is distinct from a
/// malformed file, a symlink or an unreadable tree.
pub fn owners_file(repo: &Path, oid: &str) -> Result<String, GitError> {
    check_oid(oid)?;
    let entry = git_output(repo, "ls-tree", &["-lz", oid, "--", ".jewel/owners"])?;
    if !entry.status.success() {
        return Err(GitError::NotFound);
    }
    if entry.stdout.is_empty() {
        return Ok(String::new());
    }
    let fields: Vec<_> = std::str::from_utf8(&entry.stdout)
        .map_err(|_| GitError::InvalidPath)?
        .split_ascii_whitespace()
        .collect();
    if !matches!(fields.as_slice(), ["100644" | "100755", "blob", _, size, ".jewel/owners\0"] if size.parse::<usize>().is_ok_and(|n| n <= 32768))
    {
        return Err(GitError::InvalidPath);
    }
    read_blob(repo, oid, ".jewel/owners", 32768)
}

fn check_oid(oid: &str) -> Result<(), GitError> {
    if !full_oid(oid) {
        return Err(GitError::InvalidRef);
    }
    Ok(())
}

/// Compare the PR head to the common ancestor, excluding target-only edits.
pub fn pull_request_paths(
    repo: &Path,
    target: &str,
    source: &str,
) -> Result<Vec<String>, GitError> {
    check_oid(target)?;
    check_oid(source)?;
    let base = run_git(repo, &["merge-base", "--all", target, source], None)?;
    // An ambiguous base must not silently suppress a path-sensitive check.
    merge_paths(repo, base.trim(), source)
}

/// Compare the actual merge result to its first parent. Disabling rename
/// detection includes both the removed and added path, even for binary files.
pub fn merge_paths(repo: &Path, base: &str, tree: &str) -> Result<Vec<String>, GitError> {
    use std::io::Read;
    check_oid(base)?;
    check_oid(tree)?;
    let mut child = Command::new("git")
        .current_dir(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            base,
            tree,
            "--",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes);
    let status = child
        .wait()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    // Closing the pipe at the bound may also make Git exit unsuccessfully.
    // The bytes already read are sufficient proof of a permanent limit error.
    if bytes.len() > 1024 * 1024 {
        return Err(GitError::ChangedPathLimit);
    }
    if read.is_err() || !status.success() || (!bytes.is_empty() && !bytes.ends_with(&[0])) {
        return Err(GitError::InvalidPath);
    }
    if bytes.iter().filter(|&&b| b == 0).count() > 10_000 {
        return Err(GitError::ChangedPathLimit);
    }
    let names = std::str::from_utf8(&bytes).map_err(|_| GitError::InvalidPath)?;
    let mut paths = Vec::new();
    for path in names.split_terminator('\0') {
        if path.is_empty() {
            return Err(GitError::InvalidPath);
        }
        paths.push(path.to_owned());
    }
    Ok(paths)
}

/// Inspect actual paths and modes rather than parsing quoted diff headers.
pub fn changed_text_paths(repo: &Path, base: &str, tree: &str) -> Result<Vec<String>, GitError> {
    for oid in [base, tree] {
        check_oid(oid)?;
    }
    let output = git_output(
        repo,
        "diff",
        &[
            "--no-ext-diff",
            "--no-renames",
            "--raw",
            "-z",
            base,
            tree,
            "--",
        ],
    )?;
    if !output.status.success() {
        return Err(GitError::NotFound);
    }
    let mut fields = output.stdout.split(|&b| b == 0);
    let mut paths = Vec::new();
    while let Some(header) = fields.next().filter(|h| !h.is_empty()) {
        let header = std::str::from_utf8(header).map_err(|_| GitError::InvalidPath)?;
        if !matches!(header.split_whitespace().nth(1), Some("100644" | "100755"))
            || paths.len() >= 16
        {
            return Err(GitError::InvalidPath);
        }
        let path = std::str::from_utf8(fields.next().ok_or(GitError::InvalidPath)?)
            .map_err(|_| GitError::InvalidPath)?;
        validate_relative_path(path)?;
        paths.push(path.to_owned());
    }
    if paths.is_empty() {
        return Err(GitError::InvalidPath);
    }
    Ok(paths)
}

/// Produce a bounded unified diff between two branch heads in a bare repository.
pub fn diff_branches(
    repo: &Path,
    source_branch: &str,
    target_branch: &str,
    max_bytes: usize,
) -> Result<DiffSummary, GitError> {
    validate_branch(source_branch)?;
    validate_branch(target_branch)?;
    let source_oid = branch_head(repo, source_branch)?;
    let target_oid = branch_head(repo, target_branch)?;
    diff_revisions(
        repo,
        source_branch,
        target_branch,
        source_oid,
        target_oid,
        max_bytes,
    )
}

/// Replay a recorded review even if the source branch was subsequently removed.
pub fn diff_revisions(
    repo: &Path,
    source_branch: &str,
    target_branch: &str,
    source_oid: String,
    target_oid: String,
    max_bytes: usize,
) -> Result<DiffSummary, GitError> {
    diff_summary(
        repo,
        (source_branch, target_branch),
        source_oid,
        target_oid,
        None,
        max_bytes,
    )
}

/// Show what would land on the target using the tree returned by [`merge_tree`]
/// for these heads. Keep the original commit IDs for [`with_review_heads`].
pub fn diff_merge_tree(
    repo: &Path,
    branches: (&str, &str),
    source_oid: String,
    target_oid: String,
    tree: &str,
    max_bytes: usize,
) -> Result<DiffSummary, GitError> {
    diff_summary(
        repo,
        branches,
        source_oid,
        target_oid,
        Some(tree),
        max_bytes,
    )
}

fn diff_summary(
    repo: &Path,
    (source_branch, target_branch): (&str, &str),
    source_oid: String,
    target_oid: String,
    tree: Option<&str>,
    max_bytes: usize,
) -> Result<DiffSummary, GitError> {
    for oid in [source_oid.as_str(), target_oid.as_str()]
        .into_iter()
        .chain(tree)
    {
        if !full_oid(oid) || oid.len() != target_oid.len() {
            return Err(GitError::InvalidRef);
        }
    }
    let (files, patch) =
        review_diff::read(repo, &target_oid, tree.unwrap_or(&source_oid), max_bytes)?;
    Ok(DiffSummary {
        source_branch: source_branch.to_owned(),
        target_branch: target_branch.to_owned(),
        source_oid,
        target_oid,
        patch,
        files,
    })
}

fn rev_parse(repo: &Path, reference: &str) -> Result<String, GitError> {
    let output = Command::new("git")
        .args([
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
            reference,
        ])
        .current_dir(repo)
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if !output.status.success() {
        return Err(GitError::NotFound);
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Run `git upload-pack` for a validated bare repository. The caller owns the
/// resulting pipes; no shell is involved and the repository path is bounded.
pub fn upload_pack(
    data_dir: &Path,
    owner: &str,
    name: &str,
) -> Result<std::process::Child, GitError> {
    let path = bare_repo_path(data_dir, owner, name)?;
    if !path.is_dir() {
        return Err(GitError::NotFound);
    }
    Command::new("git")
        .args([
            "upload-pack",
            "--strict",
            "--",
            path.to_string_lossy().as_ref(),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| GitError::Operation(e.to_string()))
}

/// Run `git receive-pack` for a validated bare repository.
pub fn receive_pack(
    data_dir: &Path,
    owner: &str,
    name: &str,
) -> Result<std::process::Child, GitError> {
    let path = bare_repo_path(data_dir, owner, name)?;
    if !path.is_dir() {
        return Err(GitError::NotFound);
    }
    Command::new("git")
        .args(["receive-pack", "--", path.to_string_lossy().as_ref()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| GitError::Operation(e.to_string()))
}

/// List the immediate entries of a committed tree without creating a worktree.
pub fn list_tree(repo: &Path, reference: &str, path: &str) -> Result<Vec<TreeEntry>, GitError> {
    let treeish = treeish(reference, path)?;
    // ls-tree accepts commits, including a gitlink that happens to point to
    // another commit in this object store. Only descend into actual trees.
    if !path.is_empty() {
        let kind = git_output(repo, "cat-file", &["-t", &treeish])?;
        if !kind.status.success() || kind.stdout != b"tree\n" {
            return Err(GitError::NotFound);
        }
    }
    let output = git_output(repo, "ls-tree", &["-z", treeish.as_str()])?;
    if !output.status.success() {
        return Err(GitError::NotFound);
    }
    let mut entries = Vec::new();
    for record in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let text = String::from_utf8(record.to_vec())
            .map_err(|_| GitError::Operation("invalid git tree output".into()))?;
        let (metadata, name) = text
            .split_once('\t')
            .ok_or_else(|| GitError::Operation("invalid git tree entry".into()))?;
        let mut fields = metadata.split_whitespace();
        let mode = fields
            .next()
            .ok_or_else(|| GitError::Operation("invalid git tree mode".into()))?;
        let kind = fields
            .next()
            .ok_or_else(|| GitError::Operation("invalid git tree type".into()))?;
        let object_id = fields
            .next()
            .ok_or_else(|| GitError::Operation("invalid git tree object".into()))?;
        entries.push(TreeEntry {
            name: name.to_owned(),
            kind: kind.to_owned(),
            mode: mode.to_owned(),
            object_id: object_id.to_owned(),
        });
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(entries)
}

/// A conflict snapshot must describe a regular file in the same immutable
/// tree as its contents. In particular, a symlink's target is not source code.
pub fn read_edit_snapshot(
    repo: &Path,
    head: &str,
    path: &str,
    max_bytes: usize,
) -> Result<(&'static str, String), GitError> {
    check_oid(head)?;
    validate_relative_path(path)?;
    let mode = existing_mode(repo, head, path)?.ok_or(GitError::NotFound)?;
    Ok((mode, read_blob(repo, head, path, max_bytes)?))
}

/// Read a UTF-8 blob from a committed tree with a bounded response size.
pub fn read_blob(
    repo: &Path,
    reference: &str,
    path: &str,
    max_bytes: usize,
) -> Result<String, GitError> {
    let treeish = treeish(reference, path)?;
    let oid = rev_parse(repo, &treeish).map_err(|_| GitError::NotText)?;
    check_oid(&oid)?;
    let kind = git_output(repo, "cat-file", &["-t", &oid])?;
    if !kind.status.success() || String::from_utf8_lossy(&kind.stdout).trim() != "blob" {
        return Err(GitError::NotText);
    }
    let size = run_git(repo, &["cat-file", "-s", &oid], None)?;
    if size.trim().parse::<u64>().map_err(|_| GitError::NotText)? > max_bytes as u64 {
        return Err(GitError::Operation("file is too large to display".into()));
    }
    let output = git_output(repo, "cat-file", &["blob", &oid])?;
    if !output.status.success() {
        return Err(GitError::NotFound);
    }
    if output.stdout.contains(&0) {
        return Err(GitError::NotText);
    }
    String::from_utf8(output.stdout).map_err(|_| GitError::NotText)
}

pub fn commit_history(
    repo: &Path,
    reference: &str,
    path: &str,
    limit: usize,
) -> Result<Vec<CommitSummary>, GitError> {
    read_history(repo, reference, path, 0, limit.clamp(1, 100))
}

/// Keep the original tip for every page: resuming from the last displayed
/// commit would silently drop parallel parents of a merge.
pub fn commit_page(
    repo: &Path,
    tip: &str,
    path: &str,
    offset: usize,
    limit: usize,
) -> Result<(Vec<CommitSummary>, bool), GitError> {
    check_oid(tip)?;
    let limit = limit.clamp(1, 100);
    let mut items = read_history(repo, tip, path, offset, limit + 1)?;
    let more = items.len() > limit;
    items.truncate(limit);
    Ok((items, more))
}

fn read_history(
    repo: &Path,
    reference: &str,
    path: &str,
    offset: usize,
    count: usize,
) -> Result<Vec<CommitSummary>, GitError> {
    use std::io::Read;
    use std::process::Stdio;
    validate_reference(reference)?;
    validate_relative_path(path)?;
    // Git parses --skip as a signed integer. Never allow a wrapped offset
    // to restart the history at page one.
    if offset > i32::MAX as usize {
        return Err(GitError::InvalidRef);
    }
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "--literal-pathspecs",
            "log",
            "--no-show-signature",
            "-z",
            "--format=%H%x00%an%x00%ae%x00%aI%x00%s",
            &format!("-n{count}"),
            &format!("--skip={offset}"),
            reference,
            "--",
        ]);
    if !path.is_empty() {
        command.arg(path);
    }
    const MAX_BYTES: usize = 2 * 1024 * 1024;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes);
    let status = child
        .wait()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if bytes.len() > MAX_BYTES {
        return Err(GitError::Operation("commit history too large".into()));
    }
    if read.is_err() || !status.success() {
        return Err(GitError::NotFound);
    }
    let invalid = || GitError::Operation("invalid git log output".into());
    let text = String::from_utf8_lossy(&bytes);
    let mut fields = text.split_terminator('\0');
    let mut items = Vec::with_capacity(count);
    while let Some(id) = fields.next() {
        if !full_oid(id) || items.len() >= count {
            return Err(invalid());
        }
        items.push(CommitSummary {
            id: id.into(),
            author_name: fields.next().ok_or_else(invalid)?.into(),
            author_email: fields.next().ok_or_else(invalid)?.into(),
            authored_at: fields.next().ok_or_else(invalid)?.into(),
            subject: fields.next().ok_or_else(invalid)?.into(),
        });
    }
    Ok(items)
}

pub fn branches(repo: &Path) -> Result<Vec<BranchSummary>, GitError> {
    let format = concat!(
        "--format=%(if)%(symref)%(then)%(else)%(refname:strip=2)%00%(objectname)%00",
        "%(authorname)%00%(committerdate:iso8601-strict)%00%(subject)%(end)"
    );
    let output = git_output(repo, "for-each-ref", &[format, "refs/heads/"])?;
    if !output.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    parse_lines(&output.stdout, |line| {
        let fields: Vec<_> = line.splitn(5, '\0').collect();
        if fields.len() != 5 {
            return Err(GitError::Operation("invalid git branch output".into()));
        }
        Ok(BranchSummary {
            name: fields[0].into(),
            object_id: fields[1].into(),
            author: fields[2].into(),
            committed_at: fields[3].into(),
            subject: fields[4].into(),
        })
    })
}

/// Keep the ref object distinct from the peeled commit. Tags of blobs and
/// trees are legitimate, but have no history to browse. A lightweight tag
/// carries no timestamp of its own, so report its target's date if available.
pub fn tags(
    repo: &Path,
    offset: usize,
    limit: usize,
    query: &str,
) -> Result<(Vec<TagSummary>, bool), GitError> {
    if query.chars().count() > 128 || query.chars().any(char::is_control) {
        return Err(GitError::InvalidRef);
    }
    let query = query.trim().to_lowercase();
    let limit = limit.clamp(1, 100);
    if let Some(page) = tag_page::grouped(repo, offset, limit, &query) {
        return Ok(page);
    }
    sorted_tags(repo, offset, limit, &query)
}

fn sorted_tags(
    repo: &Path,
    offset: usize,
    limit: usize,
    query: &str,
) -> Result<(Vec<TagSummary>, bool), GitError> {
    use std::io::BufReader;
    use std::process::Stdio;
    let format = concat!(
        "--format=%(if)%(symref)%(then)%(else)%(refname:strip=2)%00%(objectname)%00",
        "%(objecttype)%00%(*objecttype)%00%(*objectname)%00%(creatordate:iso8601-strict)%(end)"
    );
    // --count includes empty records emitted for symbolic refs. Read one
    // matching record beyond the page instead, without capturing the full list.
    let mut child = Command::new("git")
        .current_dir(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "for-each-ref",
            "--sort=refname",
            "--sort=-creatordate",
            format,
            "refs/tags/",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let page = read_tag_page(&mut reader, offset, limit, query);
    // When we saw EOF, require a successful exit. Otherwise we already
    // have the lookahead or a parser error; stop and reap the producer.
    let stopped = !matches!(page, Ok((_, false))) && child.kill().is_ok();
    drop(reader);
    let status = child
        .wait()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if !stopped && !status.success() {
        return Err(GitError::Operation("cannot read tags".into()));
    }
    page
}

fn read_tag_page(
    reader: &mut impl std::io::BufRead,
    mut offset: usize,
    limit: usize,
    query: &str,
) -> Result<(Vec<TagSummary>, bool), GitError> {
    use std::io::{BufRead, Read};
    let mut line = Vec::new();
    let mut items = Vec::with_capacity(limit);
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(8192)
            .read_until(b'\n', &mut line)
            .map_err(|e| GitError::Operation(e.to_string()))?
            == 0
        {
            return Ok((items, false));
        }
        let row = line.strip_suffix(b"\n").ok_or(GitError::InvalidRef)?;
        if row.is_empty() {
            continue;
        }
        let row = std::str::from_utf8(row).map_err(|_| GitError::InvalidRef)?;
        let (name, _) = row.split_once('\0').ok_or(GitError::InvalidRef)?;
        if !query.is_empty() && !name.to_lowercase().contains(query) {
            continue;
        }
        if offset > 0 {
            offset -= 1;
            continue;
        }
        if items.len() == limit {
            return Ok((items, true));
        }
        items.push(parse_tag(row)?);
    }
}

fn parse_tag(row: &str) -> Result<TagSummary, GitError> {
    let fields: Vec<_> = row.split('\0').collect();
    let [name, oid, kind, target, peeled, date] = fields[..] else {
        return Err(GitError::InvalidRef);
    };
    let commit_id = match (kind, target) {
        ("commit", _) => Some(oid.into()),
        ("tag", "commit") => Some(peeled.into()),
        _ => None,
    };
    Ok(TagSummary {
        name: name.into(),
        object_id: oid.into(),
        annotated: kind == "tag",
        commit_id,
        created_at: (!date.is_empty()).then(|| date.into()),
    })
}

pub fn branch_head(repo: &Path, branch: &str) -> Result<String, GitError> {
    validate_branch(branch)?;
    direct_ref(repo, &format!("refs/heads/{branch}"))
}

/// Freeze the exact direct branch pair until the caller has finished publishing
/// the default. Verification alone never moves a branch or writes a reflog.
pub fn with_branch_pair(
    repo: &Path,
    current: (&str, &str),
    target: (&str, &str),
    publish: impl FnOnce(&Path) -> Result<(), GitError>,
) -> Result<(), GitError> {
    if current.0 == target.0 {
        return Err(GitError::InvalidRef);
    }
    with_verified_branches(repo, &[current, target], publish)
}

/// Hold the direct branch at the reviewed revision through a binding transaction.
pub fn with_branch_at(
    repo: &Path,
    branch: &str,
    revision: &str,
    publish: impl FnOnce(&Path) -> Result<(), GitError>,
) -> Result<(), GitError> {
    with_verified_branches(repo, &[(branch, revision)], publish)
}

fn with_verified_branches(
    repo: &Path,
    branches: &[(&str, &str)],
    publish: impl FnOnce(&Path) -> Result<(), GitError>,
) -> Result<(), GitError> {
    let mut commands = String::new();
    for &(branch, oid) in branches {
        validate_branch(branch)?;
        check_oid(oid)?;
        if branch_head(repo, branch)? != oid
            || run_git(repo, &["cat-file", "-t", oid], None)?.trim() != "commit"
        {
            return Err(GitError::CasRejected);
        }
        commands.push_str(&format!("verify refs/heads/{branch} {oid}\n"));
    }
    publish_refs(repo, &commands, publish)
}

// Resolve the name, object and symbolic target in one observation. A literal
// for-each-ref pattern can also match descendants, so compare the full name.
fn direct_ref(repo: &Path, name: &str) -> Result<String, GitError> {
    let output = git_output(
        repo,
        "for-each-ref",
        &[
            "--count=1",
            "--format=%(refname)%00%(objectname)%00%(symref)",
            name,
        ],
    )?;
    let line = std::str::from_utf8(&output.stdout).map_err(|_| GitError::InvalidRef)?;
    let mut fields = line.trim_end_matches('\n').split('\0');
    if !output.status.success() || fields.next() != Some(name) {
        return Err(GitError::NotFound);
    }
    let oid = fields.next().ok_or(GitError::InvalidRef)?;
    if fields.next() != Some("") {
        return Err(GitError::ProtectedBranch);
    }
    check_oid(oid)?;
    Ok(oid.into())
}

/// Shorten a direct branch only when `browse_commit` will still read the same ref.
pub fn browse_branch_name(head: &str) -> Result<&str, GitError> {
    let branch = head
        .strip_prefix("refs/heads/")
        .ok_or(GitError::InvalidRef)?;
    validate_branch(branch)?;
    Ok(if branch.starts_with("refs/") || full_oid(branch) {
        head
    } else {
        branch
    })
}

/// Resolve only code visible on a direct branch or tag. A known object ID
/// alone grants no access to a Run's private checkpoint or a dangling commit.
pub fn browse_commit(repo: &Path, reference: &str) -> Result<String, GitError> {
    if let Some(tag) = reference.strip_prefix("refs/tags/") {
        validate_branch(tag)?;
        let oid = direct_ref(repo, reference)?;
        return rev_parse(repo, &format!("{oid}^{{commit}}"));
    }
    if let Some(branch) = reference.strip_prefix("refs/heads/") {
        return branch_head(repo, branch);
    }
    if reference.starts_with("refs/") {
        return Err(GitError::InvalidRef);
    }
    if !full_oid(reference) {
        return branch_head(repo, reference);
    }
    let oid = rev_parse(repo, &format!("{reference}^{{commit}}"))?;
    if !oid.eq_ignore_ascii_case(reference) {
        return Err(GitError::NotFound);
    }
    let visible = git_output(
        repo,
        "for-each-ref",
        &[
            &format!("--contains={oid}"),
            "--format=%(if)%(symref)%(then)%(else)1%(end)",
            "refs/heads/",
            "refs/tags/",
        ],
    )?;
    if !visible.status.success() || !visible.stdout.contains(&b'1') {
        return Err(GitError::NotFound);
    }
    Ok(oid)
}

pub fn checkpoint_head(repo: &Path, run_id: &str) -> Result<String, GitError> {
    validate_checkpoint_run_id(run_id)?;
    optional_ref(repo, &format!("refs/jewel/runs/{run_id}"))?.ok_or(GitError::NotFound)
}

fn full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Only resolve canonical commit IDs on this Run's private, linear chain.
pub fn verify_checkpoint(repo: &Path, run_id: &str, commit: &str) -> Result<(), GitError> {
    if !full_oid(commit) {
        return Err(GitError::InvalidRef);
    }
    let head = checkpoint_head(repo, run_id)?;
    if head.len() != commit.len()
        // merge-base peels annotated tags. Only the commit itself is a valid page or replay key.
        || !rev_parse(repo, &format!("{commit}^{{commit}}"))?.eq_ignore_ascii_case(commit)
        || !git_output(repo, "merge-base", &["--is-ancestor", commit, &head])?
            .status
            .success()
    {
        return Err(GitError::NotFound);
    }
    Ok(())
}

pub fn checkpoint_history(
    repo: &Path,
    run_id: &str,
    limit: usize,
) -> Result<Vec<CommitSummary>, GitError> {
    commit_history(repo, &checkpoint_head(repo, run_id)?, "", limit)
}

fn validate_checkpoint_run_id(run_id: &str) -> Result<(), GitError> {
    if run_id.is_empty()
        || run_id.len() > 128
        || !run_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err(GitError::InvalidRef);
    }
    Ok(())
}

fn reject_symbolic_ref(repo: &Path, name: &str) -> Result<(), GitError> {
    let symbolic = git_output(repo, "symbolic-ref", &["-q", "--no-recurse", name])?;
    if symbolic.status.code() != Some(1) {
        return Err(GitError::ProtectedBranch);
    }
    Ok(())
}

/// Pin both direct heads while recording a decision on an inspected diff.
/// The transaction only verifies refs; the callback must not change them.
pub fn with_review_heads<T>(
    repo: &Path,
    diff: &DiffSummary,
    record: impl FnOnce() -> T,
) -> Result<T, GitError> {
    validate_branch(&diff.source_branch)?;
    validate_branch(&diff.target_branch)?;
    if !full_oid(&diff.source_oid) || !full_oid(&diff.target_oid) {
        return Err(GitError::InvalidRef);
    }
    let commands = format!(
        "verify refs/heads/{} {}\nverify refs/heads/{} {}\n",
        diff.source_branch, diff.source_oid, diff.target_branch, diff.target_oid
    );
    let mut result = None;
    publish_refs(repo, &commands, |_| {
        result = Some(record());
        Ok(())
    })?;
    result.ok_or(GitError::CasRejected)
}

/// Keep all ref locks from verification through the final policy check.
/// Only internal, unquoted full names and object IDs are accepted. Git's
/// --no-deref alone may still allow replacing an alias with a direct ref.
/// An explicit `start` makes EOF abort, including on callback error or panic.
fn publish_refs(
    repo: &Path,
    commands: &str,
    before_publish: impl FnOnce(&Path) -> Result<(), GitError>,
) -> Result<(), GitError> {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let mut refs = Vec::new();
    for line in commands.lines() {
        let fields: Vec<_> = line.split(' ').collect();
        let name = match fields.as_slice() {
            ["create" | "delete" | "verify", name, oid] if full_oid(oid) => *name,
            ["update", name, new, old] if full_oid(new) && full_oid(old) => *name,
            _ => return Err(GitError::InvalidRef),
        };
        validate_branch(name.strip_prefix("refs/").ok_or(GitError::InvalidRef)?)?;
        refs.push(name);
    }
    let mut child = Command::new("git")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["update-ref", "--no-deref", "--stdin"])
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut step = |command: &str, expected: &str| {
            let mut line = String::new();
            if writeln!(input, "{command}").is_err()
                || output.read_line(&mut line).is_err()
                || line.trim_end() != expected
            {
                return Err(GitError::CasRejected);
            }
            Ok(())
        };
        step("start", "start: ok")?;
        // Some Git versions reject dangling aliases at prepare, others lock
        // them for replacement. Classify both consistently; never skip the
        // locked check when prepare succeeds.
        let prepared = step(&format!("{commands}prepare"), "prepare: ok");
        for name in refs {
            reject_symbolic_ref(repo, name)?;
        }
        prepared?;
        before_publish(repo)?;
        step("commit", "commit: ok")
    }));
    let status = child.wait();
    match result {
        Ok(result) => result?,
        Err(payload) => std::panic::resume_unwind(payload),
    }
    if !status
        .map_err(|e| GitError::Operation(e.to_string()))?
        .success()
    {
        return Err(GitError::CasRejected);
    }
    Ok(())
}

pub fn create_branch_cas(
    repo: &Path,
    branch: &str,
    from_head: &str,
    before_publish: impl FnOnce(&Path) -> Result<(), GitError>,
) -> Result<BranchSummary, GitError> {
    validate_push_ref(&format!("refs/heads/{branch}"), false, &["main"])?;
    let head = branch_head(repo, from_head)?;
    check_oid(&head)?;
    let commands =
        format!("verify refs/heads/{from_head} {head}\ncreate refs/heads/{branch} {head}\n");
    publish_refs(repo, &commands, before_publish)?;
    branches(repo)?
        .into_iter()
        .find(|item| item.name == branch)
        .ok_or(GitError::NotFound)
}

fn git_output(repo: &Path, command: &str, args: &[&str]) -> Result<std::process::Output, GitError> {
    Command::new("git")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([command])
        .args(args)
        .current_dir(repo)
        .output()
        .map_err(|error| GitError::Operation(error.to_string()))
}

fn run_git(repo: &Path, args: &[&str], index: Option<(&str, &str)>) -> Result<String, GitError> {
    let mut command = Command::new("git");
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    command.args(args).current_dir(repo);
    if let Some((index_path, _)) = index {
        command.env("GIT_INDEX_FILE", index_path);
    }
    let output = if let Some((_, input)) = index.filter(|(_, input)| !input.is_empty()) {
        with_input(&mut command, input)?
    } else {
        command
            .output()
            .map_err(|error| GitError::Operation(error.to_string()))?
    };
    if !output.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git_with_input(
    repo: &Path,
    args: &[&str],
    content: &str,
) -> Result<std::process::Output, GitError> {
    with_input(
        Command::new("git")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(args)
            .current_dir(repo),
        content,
    )
}

fn with_input(command: &mut Command, content: &str) -> Result<std::process::Output, GitError> {
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            let sent = child.stdin.take().unwrap().write_all(content.as_bytes());
            let output = child.wait_with_output()?;
            sent?;
            Ok(output)
        })
        .map_err(|error| GitError::Operation(error.to_string()))
}

fn hash_blob(repo: &Path, content: &str) -> Result<String, GitError> {
    let output = git_with_input(repo, &["hash-object", "-w", "--stdin"], content)?;
    if !output.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn treeish(reference: &str, path: &str) -> Result<String, GitError> {
    validate_reference(reference)?;
    validate_relative_path(path)?;
    if path.is_empty() {
        Ok(reference.to_owned())
    } else {
        Ok(format!("{reference}:{path}"))
    }
}

fn validate_reference(reference: &str) -> Result<(), GitError> {
    if reference.is_empty()
        || reference.contains(['\0', ' ', '\n', '\r', '\t'])
        || reference.starts_with('-')
    {
        return Err(GitError::InvalidRef);
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), GitError> {
    if path.is_empty() {
        return Ok(());
    }
    if path.starts_with('/')
        || path.contains(['\\', '\0'])
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(GitError::InvalidPath);
    }
    Ok(())
}

fn parse_lines<T>(
    bytes: &[u8],
    parser: impl Fn(&str) -> Result<T, GitError>,
) -> Result<Vec<T>, GitError> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.is_empty())
        .map(parser)
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_path_escape() {
        assert!(bare_repo_path(Path::new("/data"), "a", "../x").is_err());
    }

    #[test]
    fn valid_path_is_bounded() {
        assert_eq!(
            bare_repo_path(Path::new("/data"), "alice", "demo").unwrap(),
            Path::new("/data/repos/alice/demo.git")
        );
    }

    #[test]
    fn branch_policy_protects_main_and_limits_agents() {
        assert!(validate_push_ref("refs/heads/main", false, &["main"]).is_err());
        assert!(validate_push_ref("refs/heads/agent/run-1", true, &["main"]).is_ok());
        assert!(validate_push_ref("refs/heads/main", true, &["main"]).is_err());
        assert!(validate_branch("bad..name").is_err());
    }

    #[test]
    fn checkpoint_ref_is_append_only_and_cas_protected() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("jewel-checkpoint-{unique}"));
        std::fs::create_dir_all(&root).unwrap();
        let repo = root.join("repo.git");
        assert!(Command::new("git")
            .args(["init", "--bare", repo.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success());
        let tree = git_with_input(&repo, &["mktree"], "").unwrap();
        let tree = String::from_utf8(tree.stdout).unwrap();
        let business = run_git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit-tree",
                tree.trim(),
                "-m",
                "business",
            ],
            None,
        )
        .unwrap();
        let business = business.trim();
        update_ref_cas(&repo, "refs/heads/agent/run-1", business, Some("")).unwrap();
        assert!(matches!(
            append_checkpoint_checked(
                &repo,
                "run-1",
                business,
                &[FileChange {
                    path: "plan.md".into(),
                    content: Some("unpublished".into()),
                    previous_path: None,
                }],
                "interrupted checkpoint",
                None,
                |locked, pending| {
                    assert!(locked.join("refs/heads/agent/run-1.lock").exists());
                    assert!(locked.join("refs/jewel/runs/run-1.lock").exists());
                    assert!(
                        reconcile_checkpoint(locked, "run-1", None, &pending.commit_id).is_err()
                    );
                    Err(GitError::StorageFull)
                },
            ),
            Err(GitError::StorageFull)
        ));
        assert!(matches!(
            checkpoint_head(&repo, "run-1"),
            Err(GitError::NotFound)
        ));
        assert_eq!(branch_head(&repo, "agent/run-1").unwrap(), business);
        let first = append_checkpoint(
            &repo,
            "run-1",
            business,
            &[FileChange {
                path: "transcript.ndjson".into(),
                content: Some("{\"text\":\"safe\"}\n".into()),
                previous_path: None,
            }],
            "checkpoint 1",
            None,
        )
        .unwrap();
        assert!(append_checkpoint(
            &repo,
            "run-1",
            business,
            &[FileChange {
                path: "plan.md".into(),
                content: Some("plan".into()),
                previous_path: None,
            }],
            "stale checkpoint",
            None,
        )
        .is_err());
        let second = append_checkpoint(
            &repo,
            "run-1",
            business,
            &[FileChange {
                path: "plan.md".into(),
                content: Some("plan".into()),
                previous_path: None,
            }],
            "checkpoint 2",
            Some(&first.commit_id),
        )
        .unwrap();
        assert_eq!(
            second.previous_commit.as_deref(),
            Some(first.commit_id.as_str())
        );
        assert_eq!(second.ref_name, "refs/jewel/runs/run-1");
        assert!(
            reconcile_checkpoint(&repo, "run-1", Some(&first.commit_id), &second.commit_id)
                .unwrap()
        );
        assert!(reconcile_checkpoint(&repo, "run-1", None, &second.commit_id).is_err());
        assert!(reconcile_checkpoint(&repo, "run-1", None, &first.commit_id).is_err());
        assert!(!reconcile_checkpoint(&repo, "run-1", Some(&second.commit_id), business).unwrap());
        assert!(!reconcile_checkpoint(&repo, "empty", None, business).unwrap());
        verify_checkpoint(&repo, "run-1", &first.commit_id).unwrap();
        let tag = git_with_input(
            &repo,
            &["mktag"],
            &format!("object {}\ntype commit\ntag alias\ntagger Test <test@example.org> 1700000000 +0000\n\nalias\n", first.commit_id),
        ).unwrap();
        assert!(tag.status.success());
        let alias = String::from_utf8(tag.stdout).unwrap();
        assert!(matches!(
            verify_checkpoint(&repo, "run-1", alias.trim()),
            Err(GitError::NotFound)
        ));
        assert!(verify_checkpoint(&repo, "run-1", business).is_err());
        assert!(verify_checkpoint(&repo, "run-1", "HEAD").is_err());
        assert_eq!(branch_head(&repo, "agent/run-1").unwrap(), business);
        // Losing either CAS must preserve BOTH old heads, including on first publish.
        let prepare = |base: &str, previous: Option<String>, content: &str| {
            prepare_agent_publication(
                &repo,
                "run-2",
                base,
                previous,
                &[FileChange {
                    path: "version.txt".into(),
                    content: Some(content.into()),
                    previous_path: None,
                }],
                |revision| {
                    Ok(vec![FileChange {
                        path: "plan.md".into(),
                        content: Some(revision.into()),
                        previous_path: None,
                    }])
                },
            )
            .unwrap()
        };
        let late = prepare(business, None, "late");
        let inspect = |p: &AgentPublication, id: &str| {
            reconcile_publication(
                &repo,
                id,
                "run-2",
                &p.base,
                p.revision(),
                p.checkpoint().previous_commit.as_deref(),
                &p.checkpoint().commit_id,
            )
        };
        let receipt = publication_ref("interrupted").unwrap();
        run_git(&repo, &["update-ref", &receipt, business, ""], None).unwrap();
        assert!(!inspect(&late, "interrupted").unwrap());
        let command = format!(
            "{}\nupdate {receipt} {} {business}",
            late.business_command, late.revision
        );
        assert!(late
            .checkpoint
            .publish(&repo, &command, |_| Ok(()))
            .is_err());
        let initial = prepare(business, None, "v1");
        assert!(matches!(
            initial.publish_checked("full", |locked| {
                assert!(locked.join("refs/jewel/publications/full.lock").exists());
                Err(GitError::StorageFull)
            }),
            Err(GitError::StorageFull)
        ));
        assert!(!inspect(&initial, "full").unwrap());
        let alias = "refs/jewel/runs/run-2";
        run_git(
            &repo,
            &["symbolic-ref", alias, "refs/jewel/runs/run-1"],
            None,
        )
        .unwrap();
        assert!(checkpoint_history(&repo, "run-2", 10).is_err());
        assert!(verify_checkpoint(&repo, "run-2", &first.commit_id).is_err());
        assert!(initial.publish("alias").is_err());
        assert!(inspect(&initial, "alias").is_err());
        assert_eq!(checkpoint_head(&repo, "run-1").unwrap(), second.commit_id);
        assert!(branch_head(&repo, "agent/run-2").is_err());
        run_git(&repo, &["symbolic-ref", "--delete", alias], None).unwrap();
        initial.publish("initial").unwrap();
        let (source, snapshot) = (
            initial.revision.clone(),
            initial.checkpoint.commit_id.clone(),
        );
        assert!(inspect(&initial, "initial").unwrap());
        assert!(inspect(&initial, "missing").is_err());
        assert!(matches!(late.publish("late"), Err(GitError::CasRejected)));
        assert!(!inspect(&late, "late").unwrap());
        assert_eq!(
            read_blob(&repo, &snapshot, "plan.md", 1024).unwrap(),
            source
        );
        let stale = prepare(&source, Some(first.commit_id), "stale");
        assert!(matches!(
            stale.publish("old-snapshot"),
            Err(GitError::CasRejected)
        ));
        assert!(!inspect(&stale, "old-snapshot").unwrap());
        assert_eq!(branch_head(&repo, "agent/run-2").unwrap(), source);
        let stale = prepare(business, Some(snapshot.clone()), "stale");
        assert!(matches!(
            stale.publish("old-base"),
            Err(GitError::CasRejected)
        ));
        assert!(!inspect(&stale, "old-base").unwrap());
        assert_eq!(checkpoint_head(&repo, "run-2").unwrap(), snapshot);
        let retry = prepare(&source, Some(snapshot.clone()), "v2");
        retry.publish("retry").unwrap();
        assert!(inspect(&retry, "retry").unwrap());
        assert!(inspect(&initial, "initial").unwrap());
        let (revision, new_snapshot) = (&retry.revision, &retry.checkpoint.commit_id);
        assert_eq!(rev_parse(&repo, &format!("{revision}^1")).unwrap(), source);
        assert_eq!(
            rev_parse(&repo, &format!("{new_snapshot}^1")).unwrap(),
            snapshot
        );
        run_git(
            &repo,
            &[
                "update-ref",
                "refs/jewel/runs/run-2",
                &snapshot,
                new_snapshot,
            ],
            None,
        )
        .unwrap();
        assert!(inspect(&retry, "retry").is_err());
        run_git(
            &repo,
            &[
                "update-ref",
                "refs/jewel/runs/run-2",
                new_snapshot,
                &snapshot,
            ],
            None,
        )
        .unwrap();
        run_git(
            &repo,
            &["update-ref", "refs/heads/agent/run-2", &source, revision],
            None,
        )
        .unwrap();
        assert!(inspect(&retry, "retry").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn browsing_reads_tree_blob_history_and_branches() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("jewel-git-{unique}"));
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let repo = root.join("repo.git");
        let init = Command::new("git")
            .args(["init", "--bare", repo.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(init.status.success());

        let clone = Command::new("git")
            .args(["clone", repo.to_str().unwrap(), worktree.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(clone.status.success());
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(worktree.join("README.md"), "hello\n").unwrap();
        std::fs::write(
            worktree.join("src/lib.rs"),
            "pub fn answer() -> u8 { 42 }\n",
        )
        .unwrap();
        for args in [
            vec!["config", "user.name", "Jewel Test"],
            vec!["config", "user.email", "test@jewel.invalid"],
            vec!["add", "."],
            vec!["commit", "-m", "initial commit"],
            vec!["push", "origin", "HEAD:main"],
        ] {
            let result = Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }

        let entries = list_tree(&repo, "main", "").unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["README.md", "src"]
        );
        assert_eq!(list_tree(&repo, "main", "src").unwrap()[0].name, "lib.rs");
        assert_eq!(
            read_blob(&repo, "main", "README.md", 1024).unwrap(),
            "hello\n"
        );
        assert_eq!(commit_history(&repo, "main", "", 10).unwrap().len(), 1);
        assert_eq!(branches(&repo).unwrap()[0].name, "main");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_pages_keep_merge_parents_and_filter_before_skipping() {
        let root = std::env::temp_dir().join(format!("jewel-log-{}", uuid::Uuid::now_v7()));
        let repo = init_bare(&root, "alice", "demo").unwrap();
        let git = |args: &[&str]| run_git(&repo, args, None).unwrap().trim().to_owned();
        git(&["config", "user.name", "History Test"]);
        git(&["config", "user.email", "history@example.org"]);
        let tree = |text: &str| {
            let blob = hash_blob(&repo, text).unwrap();
            let record = format!("100644 blob {blob}\tfile[1]\n");
            let out = git_with_input(&repo, &["mktree"], &record).unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        let a = tree("one");
        let b = tree("two");
        let base = git(&["commit-tree", &a, "-m", "base"]);
        let left = git(&["commit-tree", &b, "-p", &base, "-m", "left\tside"]);
        let right = git(&["commit-tree", &a, "-p", &base, "-m", "right"]);
        let tip = git(&["commit-tree", &b, "-p", &left, "-p", &right, "-m", "merge"]);
        let (mut first, more) = commit_page(&repo, &tip, "", 0, 2).unwrap();
        assert!(more);
        let (last, more) = commit_page(&repo, &tip, "", 2, 2).unwrap();
        assert!(!more);
        first.extend(last);
        assert_eq!(first, commit_history(&repo, &tip, "", 100).unwrap());
        assert_eq!(first.len(), 4);
        assert_eq!(first[0].id, tip);
        assert!(first
            .iter()
            .any(|c| c.id == left && c.subject == "left\tside"));
        assert!(first.iter().any(|c| c.id == right));
        let (items, more) = commit_page(&repo, &tip, "file[1]", 1, 1).unwrap();
        assert_eq!(items[0].id, base);
        assert!(!more);
        assert_eq!(
            commit_page(&repo, &tip, "file1", 0, 1).unwrap(),
            (vec![], false)
        );
        assert!(commit_page(&repo, &tip, "", usize::MAX, 5).is_err());
        let huge =
            git_with_input(&repo, &["commit-tree", &a], &"x".repeat(2 * 1024 * 1024)).unwrap();
        assert!(huge.status.success());
        let huge = String::from_utf8(huge.stdout).unwrap();
        assert!(
            matches!(commit_page(&repo, huge.trim(), "", 0, 1), Err(GitError::Operation(reason)) if reason == "commit history too large")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tag_pages_skip_aliases_filter_before_offset_and_stop_at_lookahead() {
        let root = std::env::temp_dir().join(format!("jewel-tags-{}", uuid::Uuid::now_v7()));
        let repo = init_bare(&root, "alice", "demo").unwrap();
        let blob = hash_blob(&repo, "file").unwrap();
        let mut refs = String::new();
        for name in [
            "a",
            "b/Version-01",
            "c",
            "d/version-02",
            "e/vErSiOn-03",
            "f",
        ] {
            refs.push_str(&format!("create refs/tags/{name} {blob}\n"));
        }
        let out = git_with_input(&repo, &["update-ref", "--stdin"], &refs).unwrap();
        assert!(out.status.success());
        run_git(
            &repo,
            &["symbolic-ref", "refs/tags/0/version", "refs/tags/a"],
            None,
        )
        .unwrap();
        let (items, more) = tags(&repo, 0, 2, "  VERSION ").unwrap();
        assert!(more);
        assert_eq!(
            items.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["b/Version-01", "d/version-02"]
        );
        let (items, more) = tags(&repo, 2, 1, "/version").unwrap();
        assert!(!more);
        assert_eq!(items[0].name, "e/vErSiOn-03");
        assert_eq!(tags(&repo, 0, 25, "*").unwrap(), (vec![], false));
        assert_eq!(tags(&repo, usize::MAX, 100, "").unwrap(), (vec![], false));
        assert!(tags(&repo, 0, 25, &"x".repeat(129)).is_err());
        std::fs::remove_dir_all(root).unwrap();

        let record = format!("v1\0{blob}\0blob\0\0\0\n");
        let data = format!("{record}{record}{}", "x".repeat(8193));
        let mut input = data.as_bytes();
        assert!(read_tag_page(&mut input, 0, 1, "").unwrap().1);
        assert_eq!(input.len(), 8193);
        assert!(read_tag_page(&mut input, 0, 1, "").is_err());
    }

    #[test]
    fn code_history_requires_a_live_direct_root_and_never_descends_into_gitlinks() {
        let repo = std::env::temp_dir().join(format!("jewel-browse-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| run_git(&repo, args, None).unwrap().trim().to_owned();
        git(&["init", "--bare"]);
        git(&["config", "user.name", "Demo"]);
        git(&["config", "user.email", "demo@example.org"]);
        let tree = |input: &str| {
            let output = git_with_input(&repo, &["mktree"], input).unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let empty = tree("");
        let private = git(&["commit-tree", &empty, "-m", "checkpoint"]);
        let link = tree(&format!("160000 commit {private}\tsubmodule\n"));
        let base = git(&["commit-tree", &link, "-m", "base"]);
        let tip = git(&["commit-tree", &link, "-p", &base, "-m", "tip"]);
        git(&["update-ref", "refs/heads/topic/one", &tip]);
        git(&["update-ref", "refs/jewel/runs/test", &private]);
        assert!(list_tree(&repo, &base, "submodule").is_err());
        assert!(browse_commit(&repo, &private).is_err());
        assert!(browse_commit(&repo, "topic").is_err());
        assert_eq!(browse_commit(&repo, &base).unwrap(), base);
        git(&["tag", "-a", "topic/one", "-m", "release", &base]);
        assert_eq!(branches(&repo).unwrap()[0].name, "topic/one");
        assert_eq!(browse_commit(&repo, "topic/one").unwrap(), tip);
        assert_eq!(browse_commit(&repo, "refs/tags/topic/one").unwrap(), base);
        git(&["update-ref", "-d", "refs/heads/topic/one"]);
        assert!(browse_commit(&repo, &tip).is_err());
        assert_eq!(browse_commit(&repo, &base).unwrap(), base);
        git(&["tag", "-d", "topic/one"]);
        assert!(browse_commit(&repo, &base).is_err());
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn browsing_rejects_unsafe_paths_and_refs() {
        assert!(list_tree(Path::new("/tmp/repo.git"), "main", "../secret").is_err());
        assert!(read_blob(Path::new("/tmp/repo.git"), "-c", "README.md", 1024).is_err());
        assert!(commit_history(Path::new("/tmp/repo.git"), "main", "src//lib.rs", 10).is_err());
    }

    #[test]
    fn path_approvals_inspect_exact_trees_and_renames() {
        let root = std::env::temp_dir().join(format!(
            "jewel-paths-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".jewel")).unwrap();
        let git = |args: &[&str]| run_git(&root, args, None).unwrap().trim().to_owned();
        git(&["init", "-q"]);
        std::fs::write(root.join(".jewel/owners"), "protected/ @admin\n").unwrap();
        std::fs::create_dir(root.join("protected")).unwrap();
        std::fs::write(root.join("protected/old.bin"), [0, 1, 255]).unwrap();
        git(&["add", "."]);
        let base = git(&["write-tree"]);
        assert_eq!(
            owners_file(&root, &base).unwrap().trim(),
            "protected/ @admin"
        );
        std::fs::remove_file(root.join(".jewel/owners")).unwrap();
        std::fs::rename(root.join("protected/old.bin"), root.join("new name.bin")).unwrap();
        git(&["add", "-A"]);
        let tree = git(&["write-tree"]);
        assert_eq!(owners_file(&root, &tree).unwrap(), "");
        assert_eq!(
            merge_paths(&root, &base, &tree).unwrap(),
            [".jewel/owners", "new name.bin", "protected/old.bin"]
        );
        std::fs::write(root.join(".jewel/owners"), vec![b'a'; 32769]).unwrap();
        git(&["add", "."]);
        assert!(owners_file(&root, &git(&["write-tree"])).is_err());
        let blob = git(&["rev-parse", &format!("{base}:.jewel/owners")]);
        git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},.jewel/owners"),
        ]);
        assert!(owners_file(&root, &git(&["write-tree"])).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merge_diff_shows_only_changes_landing_on_target_and_pins_both_heads() {
        let repo = std::env::temp_dir().join(format!("jewel-merge-diff-{}", uuid::Uuid::now_v7()));
        init_bare_at(&repo, "main").unwrap();
        let file = |path: &str, content: &str| FileChange {
            path: path.into(),
            content: Some(content.into()),
            previous_path: None,
        };
        let commit = |parent: Option<&str>, changes: &[FileChange]| {
            prepare_commit(&repo, parent, "edit", "Demo", "demo@localhost", changes).unwrap()
        };
        let base = commit(None, &[file("readme", "title\nline\nline\nbefore\n")]);
        let target = commit(
            Some(&base),
            &[
                file("target-only", "keep me\n"),
                file("readme", "new title\nline\nline\nbefore\n"),
            ],
        );
        update_ref_cas(&repo, "refs/heads/main", &target, Some("")).unwrap();
        update_ref_cas(&repo, "refs/heads/topic", &base, Some("")).unwrap();
        let review = |source: &str| {
            let tree = merge_tree(&repo, "topic", "main", source, &target).unwrap();
            diff_merge_tree(
                &repo,
                ("topic", "main"),
                source.into(),
                target.clone(),
                &tree,
                1024,
            )
            .unwrap()
        };
        let behind = review(&base);
        assert!(behind.files.is_empty() && behind.patch.is_empty());

        let source = commit(Some(&base), &[file("readme", "title\nline\nline\nafter\n")]);
        update_ref_cas(&repo, "refs/heads/topic", &source, Some(&base)).unwrap();
        assert!(with_review_heads(&repo, &behind, || panic!("signed a stale source")).is_err());
        let diff = review(&source);
        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path, "readme");
        assert!(!diff.patch.contains("target-only"));
        assert!(diff.patch.contains("\n new title\n"));
        assert!(diff.patch.contains("\n-before\n+after\n"));
        assert_eq!(diff.source_oid, source);
        assert_eq!(diff.target_oid, target);
        with_review_heads(&repo, &diff, || ()).unwrap();
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn branch_diff_is_bounded_and_contains_real_changes() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("jewel-git-diff-{unique}"));
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let repo = root.join("repo.git");
        assert!(Command::new("git")
            .args(["init", "--bare", repo.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success());
        assert!(Command::new("git")
            .args(["clone", repo.to_str().unwrap(), worktree.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success());
        for args in [
            vec!["config", "user.name", "Jewel Test"],
            vec!["config", "user.email", "test@jewel.invalid"],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .output()
                .unwrap()
                .status
                .success());
        }
        std::fs::write(worktree.join("README.md"), "before\n").unwrap();
        for args in [
            vec!["add", "."],
            vec!["commit", "-m", "base"],
            vec!["push", "origin", "HEAD:main"],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .output()
                .unwrap()
                .status
                .success());
        }
        assert!(Command::new("git")
            .args(["checkout", "-b", "agent/run-1"])
            .current_dir(&worktree)
            .output()
            .unwrap()
            .status
            .success());
        std::fs::write(worktree.join("README.md"), "after\n").unwrap();
        for args in [
            vec!["add", "."],
            vec!["commit", "-m", "change"],
            vec!["push", "origin", "HEAD:agent/run-1"],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .output()
                .unwrap()
                .status
                .success());
        }
        let diff = diff_branches(&repo, "agent/run-1", "main", 1024).unwrap();
        assert!(diff.patch.contains("-before") && diff.patch.contains("+after"));
        assert!(diff_branches(&repo, "agent/run-1", "main", 1).is_err());
        with_review_heads(&repo, &diff, || {
            for name in ["agent/run-1", "main"] {
                assert!(repo.join(format!("refs/heads/{name}.lock")).exists());
            }
        })
        .unwrap();
        let merge = |source: &str, target: &str| {
            merge_bare_ref(
                &repo,
                "agent/run-1",
                "main",
                source,
                target,
                "merge reviewed change",
            )
        };
        assert!(matches!(
            merge(&diff.target_oid, &diff.target_oid),
            Err(GitError::CasRejected)
        ));
        assert!(matches!(
            merge(&diff.source_oid, &diff.source_oid),
            Err(GitError::CasRejected)
        ));
        assert_eq!(branch_head(&repo, "main").unwrap(), diff.target_oid);
        create_branch_cas(&repo, "parallel", "main", |_| Ok(())).unwrap();
        let parallel = commit_files_cas(
            &repo,
            "parallel",
            &diff.target_oid,
            "parallel edit",
            "Demo",
            "demo@localhost",
            &[FileChange {
                path: "README.md".into(),
                content: Some("parallel\n".into()),
                previous_path: None,
            }],
        )
        .unwrap();
        let source = &diff.source_oid;
        let base = &diff.target_oid;
        // A replacement that hides the entire proposal must affect neither
        // the displayed patch nor the tested tree and approval paths.
        let git = |args: &[&str]| run_git(&repo, args, None).unwrap().trim().to_owned();
        git(&["update-ref", &format!("refs/replace/{source}"), base]);
        assert_eq!(
            diff_branches(&repo, "agent/run-1", "main", 1024).unwrap(),
            diff
        );
        assert_eq!(
            pull_request_paths(&repo, base, source).unwrap(),
            ["README.md"]
        );
        let tree = merge_tree(&repo, "agent/run-1", "main", source, base).unwrap();
        assert_eq!(tree, git(&["rev-parse", &format!("{source}^{{tree}}")]));
        let merged = prepare_merge(&repo, source, base, &tree, "reviewed").unwrap();
        let publish = |attempt: &str| {
            publish_merge(
                &repo,
                ("agent/run-1", "main"),
                source,
                base,
                &merged,
                Some((attempt, MergeMethod::Merge)),
                |_| Ok(()),
            )
        };
        let recover = |attempt: &str| {
            reconcile_merge(
                &repo,
                (attempt, MergeMethod::Merge),
                "main",
                &merged,
                &tree,
                source,
                base,
            )
        };
        assert!(!recover("never-armed").unwrap());
        let receipt = "refs/jewel/merges/alias";
        for target in ["refs/heads/main", "refs/heads/missing"] {
            git(&["symbolic-ref", receipt, target]);
            assert!(arm_merge(&repo, "alias", base).is_err());
            assert!(publish("alias").is_err());
            assert!(recover("alias").is_err());
            assert_eq!(git(&["symbolic-ref", receipt]), target);
            git(&["symbolic-ref", "--delete", receipt]);
        }
        assert!(branch_head(&repo, "missing").is_err());
        arm_merge(&repo, "held", base).unwrap();
        for (name, oid) in [
            ("refs/heads/agent/run-1", source),
            ("refs/heads/main", base),
            ("refs/jewel/merges/held", base),
        ] {
            git(&["update-ref", "refs/heads/same-id", oid]);
            git(&["symbolic-ref", name, "refs/heads/same-id"]);
            if name.starts_with("refs/heads/") {
                assert!(merge_tree(&repo, "agent/run-1", "main", source, base).is_err());
            }
            assert!(publish("held").is_err());
            assert_eq!(git(&["symbolic-ref", name]), "refs/heads/same-id");
            assert_eq!(git(&["rev-parse", "refs/heads/same-id"]), *oid);
            git(&["update-ref", "--no-deref", name, oid]);
        }
        let denied = publish_merge(
            &repo,
            ("agent/run-1", "main"),
            source,
            base,
            &merged,
            Some(("held", MergeMethod::Merge)),
            |locked| {
                for name in [
                    "refs/heads/agent/run-1",
                    "refs/heads/main",
                    "refs/jewel/merges/held",
                ] {
                    assert!(locked.join(format!("{name}.lock")).exists());
                }
                Err(GitError::StorageFull)
            },
        );
        assert!(matches!(denied, Err(GitError::StorageFull)));
        assert!(!recover("held").unwrap());
        arm_merge(&repo, "old", base).unwrap();
        assert!(!recover("old").unwrap());
        arm_merge(&repo, "next", base).unwrap();
        assert!(publish("old").is_err());
        assert_eq!(branch_head(&repo, "main").unwrap(), *base);
        publish("next").unwrap();
        assert!(with_review_heads(&repo, &diff, || panic!("signed a stale target")).is_err());
        assert!(recover("next").unwrap());
        assert!(recover("no-proof").is_err());
        let next = ("next", MergeMethod::Merge);
        assert!(reconcile_merge(&repo, next, "main", &merged, &tree, base, source).is_err());
        assert!(reconcile_merge(&repo, next, "main", &merged, base, source, base).is_err());
        assert!(reconcile_merge(&repo, next, "parallel", &merged, &tree, source, base).is_err());
        assert!(!reconcile_merge(
            &repo,
            ("no-proof", MergeMethod::Merge),
            "parallel",
            &merged,
            &tree,
            source,
            base
        )
        .unwrap());
        assert_eq!(
            diff_revisions(
                &repo,
                "agent/run-1",
                "main",
                diff.source_oid.clone(),
                diff.target_oid.clone(),
                1024
            )
            .unwrap(),
            diff
        );
        assert!(matches!(
            merge_bare_ref(&repo, "parallel", "main", &parallel.commit_id, &merged, "conflicting change"),
            Err(GitError::MergeConflict(paths)) if paths == ["README.md"]
        ));
        assert_eq!(branch_head(&repo, "parallel").unwrap(), parallel.commit_id);
        assert_eq!(branch_head(&repo, "main").unwrap(), merged);
        assert_eq!(
            run_git(&repo, &["show", "-s", "--format=%P", &merged], None)
                .unwrap()
                .trim(),
            format!("{} {}", diff.target_oid, diff.source_oid)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn initial_commit_requires_an_empty_repo_and_creates_one_root() {
        let root = std::env::temp_dir().join(format!("jewel-initial-{}", uuid::Uuid::now_v7()));
        let repo = init_bare_with_branch(&root, "owner", "demo", "release/start").unwrap();
        let branch = "release/start";
        let changes = ["docs/empty", "README.md"].map(|path| FileChange {
            path: path.into(),
            content: Some(String::new()),
            previous_path: None,
        });
        let seed = |guard: &dyn Fn(&Path) -> Result<(), GitError>| {
            commit_initial_cas(
                &repo,
                branch,
                "initial",
                "Editor",
                "user@localhost",
                &changes,
                guard,
            )
        };
        let allow = |_: &Path| Ok(());
        run_git(
            &repo,
            &["symbolic-ref", "HEAD", "refs/heads/agent/reserved"],
            None,
        )
        .unwrap();
        assert!(matches!(
            check_initial_branch(&repo, "agent/reserved"),
            Err(GitError::ProtectedBranch)
        ));
        run_git(
            &repo,
            &["symbolic-ref", "HEAD", "refs/heads/release/start"],
            None,
        )
        .unwrap();
        run_git(
            &repo,
            &["symbolic-ref", "refs/heads/other", "refs/heads/missing"],
            None,
        )
        .unwrap();
        assert!(matches!(seed(&allow), Err(GitError::CasRejected)));
        run_git(
            &repo,
            &["symbolic-ref", "--delete", "refs/heads/other"],
            None,
        )
        .unwrap();
        assert!(matches!(
            check_initial_branch(&repo, "main"),
            Err(GitError::ProtectedBranch)
        ));
        let tag = hash_blob(&repo, "tag").unwrap();
        run_git(&repo, &["tag", "data", &tag], None).unwrap();
        assert!(matches!(seed(&allow), Err(GitError::CasRejected)));
        run_git(&repo, &["tag", "-d", "data"], None).unwrap();
        assert!(matches!(
            seed(&|_| Err(GitError::StorageFull)),
            Err(GitError::StorageFull)
        ));
        assert!(branches(&repo).unwrap().is_empty());
        let result = seed(&allow).unwrap();
        assert!(result.previous_head.is_empty());
        assert_eq!(
            run_git(&repo, &["rev-list", "--parents", "HEAD"], None)
                .unwrap()
                .trim(),
            result.commit_id
        );
        assert_eq!(
            read_blob(&repo, &result.commit_id, "docs/empty", 8).unwrap(),
            ""
        );
        assert!(matches!(seed(&allow), Err(GitError::CasRejected)));
        assert_eq!(branch_head(&repo, branch).unwrap(), result.commit_id);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn topic_edits_pin_the_source_and_preserve_modes() {
        let repo = std::env::temp_dir().join(format!("jewel-topic-{}", uuid::Uuid::now_v7()));
        assert!(Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(&repo)
            .output()
            .unwrap()
            .status
            .success());
        let blob = hash_blob(&repo, "first\n").unwrap();
        let tree = git_with_input(
            &repo,
            &["mktree"],
            &format!("100755 blob {blob}\trun\n120000 blob {blob}\tlink\n"),
        )
        .unwrap();
        let tree = String::from_utf8(tree.stdout).unwrap();
        let base = run_git(
            &repo,
            &[
                "-c",
                "user.name=User",
                "-c",
                "user.email=user@localhost",
                "commit-tree",
                tree.trim(),
                "-m",
                "initial",
            ],
            None,
        )
        .unwrap();
        let base = base.trim();
        update_ref_cas(&repo, "refs/heads/main", base, Some("")).unwrap();
        let edit = |branch, path: &str| {
            commit_edit_cas(
                &repo,
                EditTarget {
                    branch,
                    create_from: Some("main"),
                    create_only: &[],
                    before_publish: &|_| {
                        if branch == "blocked" {
                            Err(GitError::StorageFull)
                        } else {
                            Ok(())
                        }
                    },
                },
                base,
                "edit",
                "User",
                "user@localhost",
                &[FileChange {
                    path: path.into(),
                    content: Some("second\n".into()),
                    previous_path: None,
                }],
            )
        };
        assert!(matches!(
            edit("main", "run"),
            Err(GitError::ProtectedBranch)
        ));
        assert!(matches!(edit("topic", "link"), Err(GitError::NotText)));
        assert!(matches!(edit("blocked", "run"), Err(GitError::StorageFull)));
        assert!(branch_head(&repo, "blocked").is_err());
        assert_eq!(branch_head(&repo, "main").unwrap(), base);
        for path in ["run", "link", "run/file", "link/file"] {
            assert!(matches!(
                check_new_file(&repo, base, path),
                Err(GitError::PathOccupied)
            ));
        }
        for path in [
            "",
            "/file",
            "../file",
            "a//b",
            "a/.GiT/config",
            "git~1/a",
            "x\\y",
            "a\nb",
            "file.",
            "C:/file",
        ] {
            assert!(matches!(
                check_new_file(&repo, base, path),
                Err(GitError::InvalidPath)
            ));
        }
        let new_path = "docs/[v1]/新 文件.md";
        let new_file = |path: &str| FileChange {
            path: path.to_owned(),
            content: Some(String::new()),
            previous_path: None,
        };
        let add = |changes: &[FileChange]| {
            commit_edit_cas(
                &repo,
                EditTarget {
                    branch: "new-files",
                    create_from: Some("main"),
                    create_only: &[changes[0].path.clone()],
                    before_publish: &|_| Ok(()),
                },
                base,
                "add",
                "User",
                "user@localhost",
                changes,
            )
        };
        assert!(matches!(
            add(&[new_file("run")]),
            Err(GitError::PathOccupied)
        ));
        for bad in [new_path, "docs", "docs/[v1]/新 文件.md/child"] {
            assert!(matches!(
                add(&[new_file(new_path), new_file(bad)]),
                Err(GitError::InvalidPath)
            ));
        }
        assert!(branch_head(&repo, "new-files").is_err());
        let added = add(&[new_file(new_path)]).unwrap().commit_id;
        assert_eq!(
            read_edit_snapshot(&repo, &added, new_path, 0).unwrap(),
            ("100644", String::new())
        );
        for path in [new_path, "docs", "docs/[v1]", "docs/[v1]/新 文件.md/child"] {
            assert!(matches!(
                check_new_file(&repo, &added, path),
                Err(GitError::PathOccupied)
            ));
        }
        check_new_file(&repo, &added, "docs/[v1]/another.md").unwrap();
        let rename = |destination: &str| FileChange {
            path: destination.into(),
            previous_path: Some("run".into()),
            content: Some("executable\n".into()),
        };
        let apply = |changes: &[FileChange]| {
            commit_files_cas(
                &repo,
                "new-files",
                &added,
                "reorganize",
                "User",
                "user@localhost",
                changes,
            )
        };
        let delete = |file: &str| FileChange {
            path: file.into(),
            content: None,
            previous_path: None,
        };
        assert!(matches!(
            apply(&[rename(new_path)]),
            Err(GitError::PathOccupied)
        ));
        assert!(matches!(
            apply(&[rename("new"), delete("missing")]),
            Err(GitError::NotFound)
        ));
        assert!(matches!(
            apply(&[rename("new"), delete("run")]),
            Err(GitError::InvalidPath)
        ));
        assert_eq!(branch_head(&repo, "new-files").unwrap(), added);
        let dest = "bin/[run] 新";
        let moved = apply(&[rename(dest), delete(new_path)]).unwrap().commit_id;
        assert_eq!(
            read_edit_snapshot(&repo, &moved, dest, 32).unwrap(),
            ("100755", "executable\n".into())
        );
        for old in [new_path, "run"] {
            assert_eq!(existing_mode(&repo, &moved, old).unwrap(), None);
        }
        assert!(!repo.join("index").exists());
        assert!(branch_head(&repo, "topic").is_err());
        let first = edit("topic", "run").unwrap();
        assert_eq!(branch_head(&repo, "main").unwrap(), base);
        assert_eq!(rev_parse(&repo, "refs/heads/topic^").unwrap(), base);
        assert_eq!(
            existing_mode(&repo, &first.commit_id, "run").unwrap(),
            Some("100755")
        );
        assert_eq!(
            read_edit_snapshot(&repo, &first.commit_id, "run", 7).unwrap(),
            ("100755", "second\n".to_owned())
        );
        for path in ["link", "missing"] {
            assert!(read_edit_snapshot(&repo, &first.commit_id, path, 1024).is_err());
        }
        assert!(matches!(edit("topic", "run"), Err(GitError::CasRejected)));
        update_ref_cas(&repo, "refs/heads/main", &first.commit_id, Some(base)).unwrap();
        assert!(matches!(edit("stale", "run"), Err(GitError::CasRejected)));
        assert!(branch_head(&repo, "stale").is_err());
        assert!(read_blob(&repo, "main", "run", 6).is_err());
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn editor_commit_updates_branch_and_rejects_stale_head() {
        let unique = uuid::Uuid::now_v7().to_string();
        let root = std::env::temp_dir().join(format!("jewel-editor-{unique}"));
        let worktree = root.join("worktree");
        let repo = root.join("repo.git");
        std::fs::create_dir_all(&worktree).unwrap();
        assert!(Command::new("git")
            .args(["init", "--bare", repo.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success());
        assert!(Command::new("git")
            .args(["clone", repo.to_str().unwrap(), worktree.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success());
        std::fs::write(worktree.join("README.md"), "before\n").unwrap();
        for args in [
            vec!["config", "user.name", "Test User"],
            vec!["config", "user.email", "test@example.com"],
            vec!["add", "README.md"],
            vec!["commit", "-m", "initial"],
            vec!["push", "origin", "HEAD:main"],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .output()
                .unwrap()
                .status
                .success());
        }
        let head = branch_head(&repo, "main").unwrap();
        with_branch_at(&repo, "main", &head, |locked| {
            assert!(run_git(
                locked,
                &["update-ref", "-d", "refs/heads/main", &head],
                None
            )
            .is_err());
            Ok(())
        })
        .unwrap();
        assert_eq!(branch_head(&repo, "main").unwrap(), head);
        assert!(matches!(
            with_branch_at(&repo, "main", &"0".repeat(40), |_| panic!("stale release")),
            Err(GitError::CasRejected)
        ));
        let aborted = std::panic::catch_unwind(|| {
            create_branch_cas(&repo, "agent/editor", "main", |_| {
                panic!("policy check failed")
            })
        });
        assert!(aborted.is_err());
        assert!(!repo.join("refs/heads/agent/editor.lock").exists());
        assert!(branch_head(&repo, "agent/editor").is_err());
        create_branch_cas(&repo, "agent/editor", "main", |_| Ok(())).unwrap();
        let result = commit_files_cas(
            &repo,
            "agent/editor",
            &head,
            "edit README",
            "Web User",
            "web@example.com",
            &[FileChange {
                path: "README.md".into(),
                content: Some("after\n".into()),
                previous_path: None,
            }],
        )
        .unwrap();
        assert_eq!(
            read_blob(&repo, &result.commit_id, "README.md", 1024).unwrap(),
            "after\n"
        );
        let stale =
            format!("verify refs/heads/agent/editor {head}\ncreate refs/heads/topic {head}\n");
        assert!(matches!(
            publish_refs(&repo, &stale, |_| panic!("stale source locked")),
            Err(GitError::CasRejected)
        ));
        assert!(branch_head(&repo, "topic").is_err());
        assert!(matches!(
            commit_files_cas(
                &repo,
                "agent/editor",
                &head,
                "stale",
                "Web User",
                "web@example.com",
                &[FileChange {
                    path: "README.md".into(),
                    content: Some("stale\n".into()),
                    previous_path: None,
                }],
            ),
            Err(GitError::CasRejected)
        ));
        std::fs::remove_dir_all(root).unwrap();
    }
}
