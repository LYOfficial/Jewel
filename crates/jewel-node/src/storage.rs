// SPDX-License-Identifier: GPL-3.0-or-later
//! Serialize disk admission across SSH processes. Never expire a published
//! artifact or evict a Git base pinned by a disconnected controller.
use crate::{
    disk_available, file_digest, git_build::MAX, next_session_id, state_file_lock, workspace_gc,
    NodeRequestError,
};
use anyhow::{ensure, Result};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const INCOMING: u64 = 256 << 20;
const CACHE: u64 = 512 << 20;
const ARTIFACTS: u64 = 8 << 30;
const RESERVE: u64 = 1 << 30;
const EXPIRE: Duration = Duration::from_secs(24 * 3600);
const MARKER: &[u8] = b"jewel-git-incoming-v1\n";
const PARTIAL: &[u8] = b"jewel-artifact-part-v1\n";
pub(super) const JOB: &[u8] = b"jewel-job-v1:00000000000000000000000000000000";

#[derive(Debug, thiserror::Error)]
#[error("storage quota or disk reserve exceeded")]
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

fn marked(lock: &Path, marker: &[u8]) -> Result<bool> {
    Ok(regular(lock)?.is_some_and(|m| m.len() == marker.len() as u64) && fs::read(lock)? == marker)
}

#[derive(Clone, Copy)]
enum Area {
    Incoming,
    Artifacts,
    Jobs,
}

impl Area {
    fn marker(self) -> &'static [u8] {
        match self {
            Self::Incoming => MARKER,
            Self::Artifacts => PARTIAL,
            Self::Jobs => JOB,
        }
    }
}

// Only a newly created transfer lock carries our marker. Legacy and unknown
// files count against the quota but never qualify for automatic deletion.
fn expire(dir: &Path, current: &Path, area: Area) -> Result<()> {
    let mut removed = 0;
    for entry in fs::read_dir(dir)? {
        let lock = entry?.path();
        if lock.extension().is_none_or(|x| x != "lock") {
            continue;
        }
        let stem = lock
            .file_stem()
            .and_then(|x| x.to_str())
            .unwrap_or_default();
        let job = !matches!(area, Area::Incoming) && stem.starts_with("job-");
        if !crate::git_build::valid(if job { &stem[4..] } else { stem }, 64) {
            continue;
        }
        let expected = if job {
            JOB
        } else if matches!(area, Area::Incoming) {
            MARKER
        } else {
            PARTIAL
        };
        let file = lock.with_extension("");
        let Some(meta) = regular(&lock)? else {
            continue;
        };
        if file == current
            || meta.len() != expected.len() as u64
            || meta.modified()?.elapsed().unwrap_or_default() < EXPIRE
        {
            continue;
        }
        let mut handle = File::options().read(true).write(true).open(&lock)?;
        let mut marker = vec![0; expected.len()];
        if handle.try_lock().is_err()
            || handle.read_exact(&mut marker).is_err()
            || (if job {
                super::job_artifacts::receipt(&marker).is_none()
            } else {
                marker != expected
            })
        {
            continue;
        }
        let part = file.with_extension("part");
        let paths: &[&Path] = match area {
            Area::Incoming => &[&file, &part, &lock],
            Area::Artifacts | Area::Jobs if job && regular(&file)?.is_some() => {
                // The receipt also fences deletion of the published copy.
                if !part.exists() {
                    continue;
                }
                &[&part]
            }
            Area::Artifacts | Area::Jobs => &[&part, &lock],
        };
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
    admit(file, total, prepare, Area::Incoming)
}

// Lock order for Git materialization: Git quota, artifact quota, digest.
// Relay and job uploads only need the latter two. Never acquire in reverse.
pub(super) fn artifact_lock(file: &Path) -> Result<File> {
    let dir = file.parent().unwrap();
    fs::create_dir_all(dir)?;
    ensure!(dir.symlink_metadata()?.is_dir());
    regular(&dir.join("quota.lock"))?;
    let guard = state_file_lock(&dir.join("quota")).map_err(anyhow::Error::msg)?;
    validate(file, &["", "part", "lock"])?;
    Ok(guard)
}

pub(super) fn artifact(file: &Path, total: u64, prepare: bool) -> Result<File, NodeRequestError> {
    let guard = artifact_lock(file)
        .map_err(|_| NodeRequestError::Deployment("invalid artifact storage".into()))?;
    admit(file, total, prepare, Area::Artifacts).map_err(admission_error)?;
    Ok(guard)
}

pub(super) fn admit_job(file: &Path, total: u64) -> Result<(), NodeRequestError> {
    admit(file, total, false, Area::Jobs).map_err(admission_error)
}

fn admission_error(error: anyhow::Error) -> NodeRequestError {
    if error.is::<Full>() {
        NodeRequestError::StorageFull
    } else {
        NodeRequestError::Deployment("artifact storage unavailable".into())
    }
}

pub(super) fn publish(file: &Path, size: u64) -> Result<File> {
    let guard = artifact_lock(file)?;
    let dir = file.parent().unwrap();
    expire(dir, file, Area::Artifacts)?;
    // The completed tar is already on disk outside artifacts. Rename will
    // replace an old tar but never consume or replace an in-flight .part.
    let replaced = regular(file)?.map_or(0, |meta| meta.len());
    ensure!(
        fits(usage(dir)?, size.saturating_sub(replaced), ARTIFACTS),
        Full
    );
    space(dir, 0)?;
    Ok(guard)
}

fn admit(file: &Path, total: u64, prepare: bool, area: Area) -> Result<()> {
    let marker = area.marker();
    let limit = match area {
        Area::Incoming => INCOMING,
        Area::Artifacts | Area::Jobs => ARTIFACTS,
    };
    let dir = file.parent().unwrap();
    let part = file.with_extension("part");
    let lock = file.with_extension("lock");
    let published = regular(file)?;
    let partial = regular(&part)?;
    let fresh = regular(&lock)?.is_none()
        && partial.is_none()
        && (published.is_none() || matches!(area, Area::Artifacts));
    if matches!(area, Area::Jobs) && !fresh {
        ensure!(
            regular(&lock)?.is_some_and(|m| m.len() == JOB.len() as u64)
                && super::job_artifacts::receipt(&fs::read(&lock)?).is_some()
        );
    }
    if prepare || fresh {
        expire(dir, file, area)?;
    }
    let complete = prepare
        && published.is_some_and(|m| m.len() == total)
        && file_digest(file).ok().as_deref() == file.file_name().and_then(|s| s.to_str());
    if complete && matches!(area, Area::Artifacts) {
        return Ok(());
    }
    if !complete {
        let mut growth = total.saturating_sub(partial.map_or(0, |m| m.len()));
        if fresh {
            growth += marker.len() as u64;
        }
        ensure!(fits(usage(dir)?, growth, limit), Full);
        if cfg!(unix) {
            // Rewriting a sparse range may consume disk without changing length.
            space(dir, growth.max(total.min(4 << 20)))?;
        }
    }
    if fresh {
        File::create_new(lock)?.write_all(marker)?;
    } else if marked(&lock, marker)? {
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
    if marked(&lock, MARKER)? && regular(&file.with_extension("part"))?.is_none() {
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
    fn artifact_sweep_only_expires_marked_partials_never_published_bytes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let current = dir.join("a".repeat(64));
        let stale = dir.join("b".repeat(64));
        let foreign = dir.join("c".repeat(64));
        for file in [&current, &stale, &foreign] {
            let lock = file.with_extension("lock");
            let part = file.with_extension("part");
            fs::write(file, b"rollback")?;
            fs::write(&part, b"partial")?;
            fs::write(&lock, if file == &foreign { MARKER } else { PARTIAL })?;
            for path in [file, &part, &lock] {
                File::options()
                    .write(true)
                    .open(path)?
                    .set_modified(SystemTime::now() - EXPIRE)?;
            }
        }
        expire(dir, &current, Area::Artifacts)?;
        for file in [&current, &stale, &foreign] {
            assert_eq!(fs::read(file)?, b"rollback");
            assert_eq!(file.with_extension("part").exists(), file != &stale);
            assert_eq!(file.with_extension("lock").exists(), file != &stale);
        }
        Ok(())
    }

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
        expire(dir, &current, Area::Incoming)?;
        assert!(!stale.with_extension("part").exists());
        for file in [&live, &current, &legacy, &recent] {
            assert!(file.with_extension("part").exists());
        }
        drop(held);
        expire(dir, &current, Area::Incoming)?;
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
