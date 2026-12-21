// SPDX-License-Identifier: GPL-3.0-or-later
//! A sampled guard for the worker's writable bind mount. It is deliberately
//! independent of controller polling, and does not replace filesystem quotas.
use std::{path::Path, time::Duration};

pub(super) const MIN_BYTES: u64 = 1 << 20;
pub(super) const MAX_BYTES: u64 = 2 << 30;
#[cfg(any(target_os = "linux", test))]
const MAX_ENTRIES: usize = 100_000;

#[cfg(any(target_os = "linux", test))]
struct Budget {
    bytes: u64,
    entries: usize,
}

#[cfg(any(target_os = "linux", test))]
impl Budget {
    fn charge(&mut self, size: u64) -> Option<()> {
        self.entries = self.entries.checked_sub(1)?;
        self.bytes = self.bytes.checked_sub(size)?;
        Some(())
    }
}

#[cfg(target_os = "linux")]
pub(super) fn inspect(root: &Path) -> std::io::Result<()> {
    inspect_with_limit(root, MAX_BYTES)
}

#[cfg(target_os = "linux")]
fn inspect_with_limit(root: &Path, limit_bytes: u64) -> std::io::Result<()> {
    use std::{
        fs::{self, File},
        io::{self, ErrorKind},
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    fn open(path: &Path) -> io::Result<File> {
        File::options()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
            .open(path)
    }
    fn walk(dir: File, device: u64, depth: u8, budget: &mut Budget) -> io::Result<()> {
        if depth > 64 || dir.metadata()?.dev() != device {
            return Err(ErrorKind::InvalidData.into());
        }
        // Pin every parent. A concurrent rename must never turn a walk into
        // a traversal of the host via an intermediate symlink.
        for entry in fs::read_dir(super::workspace::pinned(&dir))? {
            let entry = entry?;
            let meta = match entry.metadata() {
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    // Churn must not allow an unbounded scan of vanished names.
                    budget.charge(0).ok_or(ErrorKind::QuotaExceeded)?;
                    continue;
                }
                result => result?,
            };
            let size = meta.len().max(meta.blocks().saturating_mul(512));
            budget.charge(size).ok_or(ErrorKind::QuotaExceeded)?;
            if meta.is_dir() {
                match open(&entry.path()) {
                    Ok(child) => walk(child, device, depth + 1, budget)?,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }
    let dir = open(root)?;
    let device = dir.metadata()?.dev();
    walk(
        dir,
        device,
        0,
        &mut Budget {
            bytes: limit_bytes.min(MAX_BYTES),
            entries: MAX_ENTRIES,
        },
    )
}

pub(super) async fn headroom(root: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || {
            super::disk_available(&root).is_some_and(|n| n >= super::workspace_gc::RESERVE)
        })
        .await
        .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        true
    }
}

pub(super) async fn within(root: &Path) -> bool {
    within_limit(root, MAX_BYTES).await
}

pub(super) async fn within_limit(root: &Path, limit_bytes: u64) -> bool {
    #[cfg(target_os = "linux")]
    {
        let path = root.to_owned();
        if !tokio::task::spawn_blocking(move || inspect_with_limit(&path, limit_bytes))
            .await
            .is_ok_and(|r| r.is_ok())
        {
            return false;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = limit_bytes;
    headroom(root).await
}

pub(super) async fn watch(root: Option<&Path>) {
    watch_with_limit(root.map(|path| (path, MAX_BYTES))).await
}

pub(super) async fn watch_with_limit(workspace: Option<(&Path, u64)>) {
    let Some((root, limit_bytes)) = workspace else {
        return std::future::pending().await;
    };
    let disk = async {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if !headroom(root).await {
                break;
            }
        }
    };
    let workspace = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if !within_limit(root, limit_bytes).await {
                break;
            }
        }
    };
    tokio::select! { _ = disk => (), _ = workspace => () }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_bytes_and_entry_count_independently() {
        let mut budget = Budget {
            bytes: MAX_BYTES,
            entries: MAX_ENTRIES,
        };
        budget.charge(MAX_BYTES - 1).unwrap();
        budget.charge(1).unwrap();
        assert!(budget.charge(1).is_none());
        let mut empty = Budget {
            bytes: MAX_BYTES,
            entries: 1,
        };
        empty.charge(0).unwrap();
        assert!(empty.charge(0).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn workspace_limit_counts_exact_bytes_and_cannot_raise_the_node_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let output = std::fs::File::create(root.join("output")).unwrap();
        let bytes = 1_048_577;
        output.set_len(bytes).unwrap();
        inspect_with_limit(root, bytes).unwrap();
        output.set_len(bytes + 1).unwrap();
        assert_eq!(
            inspect_with_limit(root, bytes).unwrap_err().kind(),
            std::io::ErrorKind::QuotaExceeded
        );
        inspect(root).unwrap();
        output.set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(
            inspect_with_limit(root, u64::MAX).unwrap_err().kind(),
            std::io::ErrorKind::QuotaExceeded
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn scan_counts_nested_sparse_files_and_does_not_follow_links() {
        use std::{fs, os::unix::fs::symlink};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("attempt");
        let nested = root.join("repo");
        fs::create_dir_all(&nested).unwrap();
        fs::File::create(tmp.path().join("outside"))
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        symlink(tmp.path(), root.join("link")).unwrap();
        fs::File::create(root.join("one"))
            .unwrap()
            .set_len(MAX_BYTES / 2)
            .unwrap();
        inspect(&root).unwrap();
        fs::File::create(nested.join("two"))
            .unwrap()
            .set_len(MAX_BYTES / 2 + 1)
            .unwrap();
        assert_eq!(
            inspect(&root).unwrap_err().kind(),
            std::io::ErrorKind::QuotaExceeded
        );
        fs::remove_file(nested.join("two")).unwrap();
        let deep = (1..64).fold(nested, |p, _| p.join("d"));
        fs::create_dir_all(&deep).unwrap();
        inspect(&root).unwrap();
        fs::create_dir(deep.join("too-deep")).unwrap();
        assert_eq!(
            inspect(&root).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
}
