// SPDX-License-Identifier: GPL-3.0-or-later
//! A sampled guard for the worker's writable bind mount. It is deliberately
//! independent of controller polling, and does not replace filesystem quotas.
use std::{path::Path, time::Duration};

#[cfg(any(target_os = "linux", test))]
const MAX_BYTES: u64 = 2 << 30;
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
            bytes: MAX_BYTES,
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
    #[cfg(target_os = "linux")]
    {
        let path = root.to_owned();
        if !tokio::task::spawn_blocking(move || inspect(&path))
            .await
            .is_ok_and(|r| r.is_ok())
        {
            return false;
        }
    }
    headroom(root).await
}

pub(super) async fn watch(root: Option<&Path>) {
    let Some(root) = root else {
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
            if !within(root).await {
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
