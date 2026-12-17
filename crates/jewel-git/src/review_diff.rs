// SPDX-License-Identifier: GPL-3.0-or-later
use super::{DiffSummary, GitError};
use serde::Serialize;
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct DiffFile {
    pub path: String,
    /// Zero-based line index of the file header in the unmodified patch.
    pub start: usize,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
}

pub(super) fn read(
    repo: &Path,
    target: &str,
    source: &str,
    limit: usize,
) -> Result<(Vec<DiffFile>, String), GitError> {
    // A single invocation produces names and hunks in the same order. Git's
    // printable headers alone cannot identify paths with spaces or quoting.
    let mut child = Command::new("git")
        .current_dir(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--raw",
            "-z",
            "--patch",
            "--no-color",
            "--no-textconv",
            "--no-ext-diff",
            "--no-renames",
            "--submodule=short",
            "--unified=3",
            "--binary",
            target,
            source,
            "--",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    let max = limit.saturating_add(2 * 1024 * 1024);
    let mut bytes = Vec::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(max.saturating_add(1) as u64)
        .read_to_end(&mut bytes);
    let status = child
        .wait()
        .map_err(|e| GitError::Operation(e.to_string()))?;
    if result.is_err() || bytes.len() > max {
        return Err(too_large());
    }
    if !status.success() {
        return Err(GitError::NotFound);
    }
    if bytes.is_empty() {
        return Ok((vec![], String::new()));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| GitError::NotText)?;
    let (raw, patch) = text.split_once("\0\0").ok_or(GitError::InvalidPath)?;
    if patch.len() > limit {
        return Err(too_large());
    }
    let files = index(raw, patch)?;
    Ok((files, patch.to_owned()))
}

fn too_large() -> GitError {
    GitError::Operation("diff is too large to display".into())
}

/// Decode the worker's `git show --format=%H%x00%P --raw -z --patch`.
/// Only a direct, single-parent child of this checkout may supply evidence.
pub fn child_diff<'a>(
    text: &'a str,
    base: &str,
    revision: &str,
    paths: &[String],
) -> Option<(Vec<DiffFile>, &'a str)> {
    let (commit, rest) = text.split_once('\0')?;
    let (parents, diff) = rest.split_once("\0\n")?;
    if base == revision
        || !super::full_oid(base)
        || !super::full_oid(revision)
        || base.len() != revision.len()
        || commit != revision
        || parents != base
        || !(1..=16).contains(&paths.len())
    {
        return None;
    }
    let (raw, patch) = diff.split_once("\0\0")?;
    let mut entries = raw.split('\0');
    for path in paths {
        let fields: Vec<_> = entries.next()?.split_ascii_whitespace().collect();
        if !matches!(
            fields.as_slice(),
            [":000000", "100644", _, _, "A"]
                | [":100644" | ":100755", "100644" | "100755", _, _, "M"]
        ) || entries.next()? != path
        {
            return None;
        }
    }
    if entries.next().is_some()
        || patch.contains('\0')
        || !patch.ends_with('\n')
        || patch
            .lines()
            .any(|l| l.starts_with("Binary files ") || l == "GIT binary patch")
    {
        return None;
    }
    let files = index(raw, patch).ok()?;
    Some((files, patch))
}

fn index(raw: &str, patch: &str) -> Result<Vec<DiffFile>, GitError> {
    let mut records = raw.split('\0');
    let mut files = Vec::new();
    let mut hunk = false;
    let mut second_half = false;
    for (start, line) in patch.lines().enumerate() {
        if line.starts_with("diff --git ") {
            hunk = false;
            // A type change (e.g. regular file to symlink) has one raw
            // record but separate deletion and creation patches.
            if second_half {
                second_half = false;
                continue;
            }
            let record = records
                .next()
                .filter(|r| r.starts_with(':'))
                .ok_or(GitError::InvalidPath)?;
            second_half = record.ends_with(" T");
            if files.len() >= 10000 {
                return Err(too_large());
            }
            let path = records
                .next()
                .filter(|p| !p.is_empty())
                .ok_or(GitError::InvalidPath)?;
            files.push(DiffFile {
                path: path.to_owned(),
                start,
                additions: 0,
                deletions: 0,
                binary: false,
            });
            continue;
        }
        let file = files.last_mut().ok_or(GitError::InvalidPath)?;
        if line.starts_with("@@ ") {
            hunk = true;
        } else if line == "GIT binary patch" {
            file.binary = true;
        } else if hunk {
            file.additions += usize::from(line.starts_with('+'));
            file.deletions += usize::from(line.starts_with('-'));
        }
    }
    if second_half || records.next().is_some() {
        return Err(GitError::InvalidPath);
    }
    Ok(files)
}

impl DiffSummary {
    /// `source` denotes added lines; `target` denotes deleted lines. Context,
    /// mode changes, binary patches and missing-newline markers are not anchors.
    pub fn changed_line(&self, path: &str, side: &str, number: u32) -> bool {
        let Some(i) = self.files.iter().position(|file| file.path == path) else {
            return false;
        };
        let file = &self.files[i];
        if file.binary || number == 0 {
            return false;
        }
        let (prefix, range) = match side {
            "source" => ('+', 2),
            "target" => ('-', 1),
            _ => return false,
        };
        let count = self
            .files
            .get(i + 1)
            .map_or(usize::MAX, |next| next.start - file.start);
        let mut cursor = None;
        for row in self.patch.lines().skip(file.start).take(count) {
            if row.starts_with("diff --git ") {
                cursor = None;
            } else if row.starts_with("@@ ") {
                cursor = row
                    .split_ascii_whitespace()
                    .nth(range)
                    .and_then(|s| s.strip_prefix(prefix))
                    .and_then(|s| s.split(',').next()?.parse::<u32>().ok());
            } else if let Some(line) = cursor {
                if row.starts_with(prefix) && line == number {
                    return true;
                }
                if row.starts_with(prefix) || row.starts_with(' ') {
                    cursor = line.checked_add(1);
                }
            }
        }
        false
    }
}

#[test]
fn type_changes_share_a_path_and_do_not_shift_following_files() {
    let patch = "diff --git a/link b/link\n@@ -1 +0,0 @@\n-old\ndiff --git a/link b/link\n--- /dev/null\n+++ b/link\n@@ -0,0 +1 @@\n+new\ndiff --git a/z b/z\n@@ -0,0 +1 @@\n+last\n";
    let files = index(":100644 120000 a b T\0link\0:A\0z", patch).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!((files[0].additions, files[0].deletions), (1, 1));
    assert_eq!(files[1].start, 8);
    assert_eq!(files[1].path, "z");
}

#[test]
fn anchors_are_changed_lines_in_the_exact_file_and_side() {
    let patch = "diff --git a/one b/one\n--- a/one\n+++ b/one\n@@ -1,2 +1,3 @@\n first\n+second\n--- old\n+++ new\n\\ No newline at end of file\n@@ -16 +17 @@\n-old\n+new\ndiff --git a/b b/b\nGIT binary patch\nliteral 2\n";
    let diff = DiffSummary {
        source_branch: String::new(),
        target_branch: String::new(),
        source_oid: String::new(),
        target_oid: String::new(),
        files: index(":M\0空 格\0:M\0b", patch).unwrap(),
        patch: patch.into(),
    };
    assert_eq!((diff.files[0].additions, diff.files[0].deletions), (3, 2));
    assert!(diff.files[1].binary);
    for (side, number) in [
        ("source", 2),
        ("source", 3),
        ("target", 2),
        ("target", 16),
        ("source", 17),
    ] {
        assert!(diff.changed_line("空 格", side, number));
        assert!(!diff.changed_line("b", side, number));
    }
    for (side, number) in [
        ("source", 0),
        ("source", 1),
        ("target", 3),
        ("source", 16),
        ("target", 17),
        ("other", 2),
    ] {
        assert!(!diff.changed_line("空 格", side, number));
    }
    assert!(index(":M\0one", patch).is_err());
}
