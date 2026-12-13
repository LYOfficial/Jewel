// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe foundations for bare Git repository management.
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;
#[derive(Debug, Error)]
pub enum GitError {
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
    #[error("agent token may only update the agent branch prefix")]
    AgentBranch,
    #[error("merge has conflicts: {0}")]
    MergeConflict(String),
    #[error("compare-and-swap update rejected")]
    CasRejected,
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
    validate_branch(default_branch)?;
    std::fs::create_dir_all(path.parent().ok_or(GitError::PathEscape)?)
        .map_err(|e| GitError::Operation(e.to_string()))?;
    let output = Command::new("git")
        .args(["init", "--bare", "--", path.to_string_lossy().as_ref()])
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if !output.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    let head = Command::new("git")
        .args([
            "symbolic-ref",
            "HEAD",
            &format!("refs/heads/{default_branch}"),
        ])
        .current_dir(&path)
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if !head.status.success() {
        return Err(GitError::Operation(
            String::from_utf8_lossy(&head.stderr).trim().to_owned(),
        ));
    }
    Ok(path)
}

pub fn validate_branch(branch: &str) -> Result<(), GitError> {
    if branch.is_empty()
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.contains("..")
        || branch.contains(['\\', '\0', ' '])
        || branch
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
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
    if !ref_name.starts_with("refs/heads/") {
        return Err(GitError::InvalidRef);
    }
    let mut command = Command::new("git");
    command.args(["update-ref", ref_name, new_oid]);
    if let Some(expected_old) = expected_old {
        command.arg(expected_old);
    }
    let output = command
        .current_dir(repo)
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if output.status.success() {
        Ok(())
    } else if String::from_utf8_lossy(&output.stderr).contains("cannot lock ref") {
        Err(GitError::CasRejected)
    } else {
        Err(GitError::Operation(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

pub fn merge_bare_ref(
    repo: &Path,
    source_branch: &str,
    target_branch: &str,
    message: &str,
) -> Result<String, GitError> {
    validate_branch(source_branch)?;
    validate_branch(target_branch)?;
    let source_ref = format!("refs/heads/{source_branch}");
    let target_ref = format!("refs/heads/{target_branch}");
    let source = rev_parse(repo, &source_ref)?;
    let target = rev_parse(repo, &target_ref)?;
    let preview = Command::new("git")
        .args(["merge-tree", "--write-tree", &target, &source])
        .current_dir(repo)
        .output()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    let stdout = String::from_utf8_lossy(&preview.stdout);
    let tree = stdout.lines().next().unwrap_or_default().trim();
    if !preview.status.success() || tree.len() != 40 || stdout.contains("CONFLICT") {
        return Err(GitError::MergeConflict(stdout.trim().to_owned()));
    }
    let commit = Command::new("git")
        .args([
            "commit-tree",
            tree,
            "-p",
            &target,
            "-p",
            &source,
            "-m",
            message,
        ])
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
    update_ref_cas(repo, &target_ref, &new_oid, Some(&target))?;
    Ok(new_oid)
}

fn rev_parse(repo: &Path, reference: &str) -> Result<String, GitError> {
    let output = Command::new("git")
        .args(["rev-parse", "--verify", reference])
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
}
