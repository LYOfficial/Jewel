// SPDX-License-Identifier: GPL-3.0-or-later
//! Serialize Git cache mutations on the deployment node. A cached base may be
//! pinned by a disconnected controller, so never evict it to admit a new repo.
use super::{file_digest, valid, MAX};
use crate::{disk_available, next_session_id, state_file_lock, workspace_gc};
use anyhow::{ensure, Result};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const INCOMING: u64 = 256 << 20;
const CACHE: u64 = 512 << 20;
const RESERVE: u64 = 1 << 30;
const EXPIRE: Duration = Duration::from_secs(24 * 3600);
const MARKER: &[u8] = b"jewel-git-incoming-v1\n";

#[derive(Debug, thiserror::Error)]
#[error("Git staging quota or disk reserve exceeded")]
pub(super) struct Full;

pub(super) fn lock(root: &Path) -> Result<File> {
    let dir = root.join("git-build");
    regular(&dir.join("quota.lock"))?;
    let guard = state_file_lock(&dir.join("quota")).map_err(anyhow::Error::msg)?;
    for sub in ["incoming", "cache"] {
        let path = dir.join(sub);
        fs::create_dir_all(&path)?;
        ensure!(path.symlink_metadata()?.is_dir());
    }
    Ok(guard)
}

// Reject links and special files before opening a transfer or its sidecars.
fn regular(path: &Path) -> Result<Option<fs::Metadata>> {
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    ensure!(meta.is_file());
    #[cfg(unix)]
    ensure!(std::os::unix::fs::MetadataExt::nlink(&meta) == 1);
    Ok(Some(meta))
}

pub(super) fn validate(path: &Path, extensions: &[&str]) -> Result<()> {
    for ext in extensions {
        regular(&path.with_extension(ext))?;
    }
    Ok(())
}

fn usage(dir: &Path) -> Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if let Some(meta) = regular(&path)? {
            total = total.saturating_add(meta.len());
        }
    }
    Ok(total)
}

fn fits(used: u64, growth: u64, limit: u64) -> bool {
    growth <= limit.saturating_sub(used)
}

fn space(dir: &Path, growth: u64) -> Result<()> {
    ensure!(
        disk_available(dir).is_some_and(|n| n >= RESERVE.saturating_add(growth)),
        Full
    );
    Ok(())
}

fn marked(lock: &Path) -> Result<bool> {
    Ok(regular(lock)?.is_some_and(|m| m.len() == MARKER.len() as u64) && fs::read(lock)? == MARKER)
}

// Only a newly created transfer lock carries our marker. Legacy and unknown
// files count against the quota but never qualify for automatic deletion.
fn expire(dir: &Path, current: &Path) -> Result<()> {
    let mut removed = 0;
    for entry in fs::read_dir(dir)? {
        let lock = entry?.path();
        if lock.extension().is_none_or(|x| x != "lock")
            || !lock
                .file_stem()
                .and_then(|x| x.to_str())
                .is_some_and(|s| valid(s, 64))
        {
            continue;
        }
        let file = lock.with_extension("");
        if file == current || regular(&lock)?.is_none_or(|m| m.len() != MARKER.len() as u64) {
            continue;
        }
        let mut handle = File::options().read(true).write(true).open(&lock)?;
        let mut marker = [0; MARKER.len()];
        if handle.try_lock().is_err() || handle.read_exact(&mut marker).is_err() || marker != MARKER
        {
            continue;
        }
        let paths = [&file, &file.with_extension("part"), &lock];
        let mut stale = true;
        for path in paths {
            if let Some(meta) = regular(path)? {
                stale &= meta.modified()?.elapsed().unwrap_or_default() >= EXPIRE;
            }
        }
        if stale {
            for path in paths {
                if regular(path)?.is_some() {
                    fs::remove_file(path)?;
                }
            }
            removed += 1;
            if removed == 16 {
                break;
            }
        }
    }
    Ok(())
}

pub(super) fn incoming(file: &Path, total: u64, prepare: bool) -> Result<()> {
    ensure!((1..=MAX).contains(&total));
    let dir = file.parent().unwrap();
    let part = file.with_extension("part");
    let lock = file.with_extension("lock");
    let published = regular(file)?;
    let partial = regular(&part)?;
    let fresh = regular(&lock)?.is_none() && published.is_none() && partial.is_none();
    if prepare {
        expire(dir, file)?;
    }
    let complete = prepare
        && published.is_some_and(|m| m.len() == total)
        && file_digest(file).ok().as_deref() == file.file_name().and_then(|s| s.to_str());
    if !complete {
        let mut growth = total.saturating_sub(partial.map_or(0, |m| m.len()));
        if fresh {
            growth += MARKER.len() as u64;
        }
        ensure!(fits(usage(dir)?, growth, INCOMING), Full);
        space(dir, growth)?;
    }
    if fresh {
        File::create_new(lock)?.write_all(MARKER)?;
    } else if marked(&lock)? {
        File::options()
            .write(true)
            .open(lock)?
            .set_modified(std::time::SystemTime::now())?;
    }
    Ok(())
}

pub(super) fn finish(file: &Path) -> Result<()> {
    if regular(file)?.is_some() {
        ensure!(file_digest(file).ok().as_deref() == file.file_name().and_then(|s| s.to_str()));
        fs::remove_file(file)?;
    }
    let lock = file.with_extension("lock");
    if marked(&lock)? && regular(&file.with_extension("part"))?.is_none() {
        fs::remove_file(lock)?;
    }
    Ok(())
}

pub(super) struct Scratch {
    pub path: PathBuf,
    lease: Option<workspace_gc::Lease>,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            if !self.path.parent().unwrap().is_symlink()
                && lease.owns(&self.path)
                && fs::remove_dir_all(&self.path).is_ok()
            {
                lease.release();
            }
        }
    }
}

pub(super) fn sweep_scratch(root: &Path) -> Result<()> {
    let dir = root.join("git-build");
    let pressure = disk_available(&dir).is_some_and(|bytes| bytes < 2 << 30);
    workspace_gc::sweep_in(&dir.join("scratch"), &dir.join("scratch-leases"), pressure)?;
    Ok(())
}

pub(super) fn scratch(root: &Path, archive_size: u64) -> Result<Scratch> {
    // Temporary bare repo, next bundle, and tar coexist until publication.
    let dir = root.join("git-build");
    sweep_scratch(root)?;
    space(&dir, 3 * MAX + archive_size)?;
    let parent = dir.join("scratch");
    fs::create_dir_all(&parent)?;
    ensure!(parent.symlink_metadata()?.is_dir());
    let path = parent.join(format!("archive-1-{}", next_session_id()));
    fs::create_dir(&path)?;
    match workspace_gc::Lease::claim_in(&dir.join("scratch-leases"), &path) {
        Ok(Some(lease)) => Ok(Scratch {
            path,
            lease: Some(lease),
        }),
        result => {
            let _ = fs::remove_dir(path);
            result?;
            anyhow::bail!("scratch lease unavailable")
        }
    }
}

pub(super) fn cache_fits(cache: &Path, size: u64) -> Result<bool> {
    let dir = cache.parent().unwrap();
    let checksum = cache.with_extension("sha256");
    let replaced =
        regular(cache)?.map_or(0, |m| m.len()) + regular(&checksum)?.map_or(0, |m| m.len());
    Ok(fits(
        usage(dir)?,
        (size + 64).saturating_sub(replaced),
        CACHE,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn abandoned_scratch_requires_its_own_unlocked_lease() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dir = root.join("git-build");
        let path = dir.join("scratch/archive-1-1234567890123456789");
        fs::create_dir_all(&path)?;
        let leases = dir.join("scratch-leases");
        let lease = workspace_gc::Lease::claim_in(&leases, &path)?.unwrap();
        let marker = leases.join(path.file_name().unwrap());
        File::options()
            .write(true)
            .open(&marker)?
            .set_modified(SystemTime::now() - EXPIRE)?;
        let legacy = dir.join("scratch/archive-1-1234567890123456790");
        fs::create_dir(&legacy)?;
        sweep_scratch(root)?;
        assert!(path.is_dir());
        drop(lease);
        sweep_scratch(root)?;
        assert!(!path.exists() && !marker.exists() && legacy.is_dir());
        Ok(())
    }

    #[test]
    fn expiration_protects_active_current_and_legacy_transfers() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let [live, current, legacy, stale, recent] =
            ['a', 'b', 'c', 'd', 'e'].map(|c| dir.join(c.to_string().repeat(64)));
        for file in [&live, &current, &legacy, &stale, &recent] {
            let lock = file.with_extension("lock");
            fs::write(&lock, if file == &legacy { b"" } else { MARKER })?;
            let part = file.with_extension("part");
            fs::write(&part, b"data")?;
            for path in [lock, part] {
                File::options()
                    .write(true)
                    .open(path)?
                    .set_modified(SystemTime::now() - EXPIRE)?;
            }
        }
        fs::write(&recent, b"data")?;
        let held = state_file_lock(&live).map_err(anyhow::Error::msg)?;
        expire(dir, &current)?;
        assert!(!stale.with_extension("part").exists());
        for file in [&live, &current, &legacy, &recent] {
            assert!(file.with_extension("part").exists());
        }
        drop(held);
        expire(dir, &current)?;
        assert!(!live.with_extension("lock").exists());
        assert!(recent.is_file());
        Ok(())
    }

    #[test]
    fn cache_budget_accounts_for_replacement_without_evicting_other_bases() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let current = tmp.path().join("a".repeat(64));
        let other = tmp.path().join("b".repeat(64));
        fs::write(&current, b"base")?;
        fs::write(current.with_extension("sha256"), [0; 64])?;
        fs::write(&other, b"pinned")?;
        assert!(cache_fits(&current, CACHE - 64 - 6)?);
        assert!(!cache_fits(&current, CACHE - 64 - 5)?);
        assert_eq!(fs::read(other)?, b"pinned");
        Ok(())
    }
}
