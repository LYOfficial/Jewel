// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe foundations for bare Git repository management.
use std::path::{Path, PathBuf};
use thiserror::Error;
#[derive(Debug, Error)]
pub enum GitError {
    #[error("repository path escapes the data directory")]
    PathEscape,
    #[error("git operation failed: {0}")]
    Operation(String),
}
pub fn bare_repo_path(data_dir: &Path, owner: &str, name: &str) -> Result<PathBuf, GitError> {
    if owner.is_empty()
        || name.is_empty()
        || [owner, name]
            .iter()
            .any(|part| part.contains('/') || part.contains('\\') || part.contains(".."))
    {
        return Err(GitError::PathEscape);
    }
    Ok(data_dir
        .join("repos")
        .join(owner)
        .join(format!("{name}.git")))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_path_escape() {
        assert!(bare_repo_path(Path::new("/data"), "a", "../x").is_err());
    }
}
