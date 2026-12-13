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
    let path = bare_repo_path(data_dir, owner, name)?;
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
    Ok(path)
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
}
