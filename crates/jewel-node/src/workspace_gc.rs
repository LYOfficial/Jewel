// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep the ownership record outside the sandbox's writable bind mount.
//! An old timestamp alone never authorizes deletion: require an unlocked
//! record for that exact attempt and the original directory identity.
use super::{disk_available, validate_session_id};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const PRESSURE: u64 = 2 << 30;
pub(super) const RESERVE: u64 = 1 << 30;
pub(super) const DISK_ERROR: &str = "insufficient or unknown worker disk space";
const BATCH: usize = 16;
const SCAN: usize = 256;

pub(super) struct Lease {
    path: PathBuf,
    identity: String,
    lock: File,
    #[cfg(target_os = "linux")]
    _directory: File,
}

// A replacement name is not covered by a lock on the original inode.
fn same_record(file: &File, path: &Path) -> io::Result<bool> {
    let named = path.symlink_metadata()?;
    let locked = file.metadata()?;
    if !named.is_file() || !locked.is_file() || path.parent().is_some_and(Path::is_symlink) {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(locked.nlink() == 1 && named.dev() == locked.dev() && named.ino() == locked.ino())
    }
    #[cfg(not(unix))]
    Ok(named.created()? == locked.created()?)
}

fn identity(path: &Path) -> io::Result<String> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // On filesystems supporting birth time, also detect inode reuse.
        let born = meta
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_nanos());
        Ok(format!("v1:{}:{}:{born}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    Ok(format!("v1:{:?}", meta.created()?))
}

impl Lease {
    pub(super) fn claim(root: &Path, workspace: &Path) -> io::Result<Option<Self>> {
        Self::claim_in(&root.join("job-leases"), workspace)
    }

    pub(super) fn claim_in(dir: &Path, workspace: &Path) -> io::Result<Option<Self>> {
        if !cfg!(any(target_os = "linux", test)) {
            return Ok(None);
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(dir)?;
        if dir.is_symlink() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let path = dir.join(workspace.file_name().unwrap());
        #[cfg(target_os = "linux")]
        let directory = {
            let handle = File::open(workspace)?;
            handle.try_lock().map_err(io::Error::from)?;
            handle
        };
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .read(true)
            .open(&path)?;
        file.try_lock().map_err(io::Error::from)?;
        let identity = identity(workspace)?;
        if let Err(e) = file.write_all(identity.as_bytes()) {
            if same_record(&file, &path).unwrap_or(false) {
                let _ = fs::remove_file(path);
            }
            return Err(e);
        }
        Ok(Some(Self {
            path,
            identity,
            lock: file,
            #[cfg(target_os = "linux")]
            _directory: directory,
        }))
    }

    pub(super) fn owns(&self, workspace: &Path) -> bool {
        identity(workspace).is_ok_and(|id| id == self.identity)
    }

    // Simulate a dead owner without removing its record. A concurrent fork in
    // the test runner can keep both open file descriptions alive until exec.
    #[cfg(test)]
    pub(super) fn abandon_for_test(self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        self._directory.unlock()?;
        self.lock.unlock()
    }

    pub(super) fn release(self) {
        if same_record(&self.lock, &self.path).unwrap_or(false) {
            let _ = fs::remove_file(self.path);
        }
    }
}

fn attempt(name: &str) -> bool {
    let mut parts = name.rsplitn(3, '-');
    let stamp = parts.next().unwrap_or_default();
    let number = parts.next().unwrap_or_default();
    stamp.len() == 19
        && stamp.bytes().all(|b| b.is_ascii_digit())
        && matches!(number.parse::<u8>(), Ok(1..=10))
        && validate_session_id(parts.next().unwrap_or_default()).is_ok()
}

fn reclaim(record: &Path, workspace: &Path, age: Duration) -> io::Result<bool> {
    let meta = record.symlink_metadata()?;
    if !meta.is_file() || meta.len() > 128 || meta.modified()?.elapsed().unwrap_or_default() < age {
        return Ok(false);
    }
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if meta.nlink() != 1 {
            return Ok(false);
        }
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = options.read(true).write(true).open(record)?;
    match file.try_lock() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => return Ok(false),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    if !same_record(&file, record)?
        || file.metadata()?.modified()?.elapsed().unwrap_or_default() < age
    {
        return Ok(false);
    }
    let mut expected = String::new();
    (&file).take(129).read_to_string(&mut expected)?;
    match identity(workspace) {
        Ok(actual) if actual == expected => {
            #[cfg(target_os = "linux")]
            let _directory = {
                use std::os::unix::fs::OpenOptionsExt;
                let dir = File::options()
                    .read(true)
                    .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
                    .open(workspace)?;
                match dir.try_lock() {
                    Ok(()) => dir,
                    Err(TryLockError::WouldBlock) => return Ok(false),
                    Err(TryLockError::Error(e)) => return Err(e),
                }
            };
            if !same_record(&file, record)?
                || workspace.parent().is_some_and(Path::is_symlink)
                || identity(workspace)? != expected
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            fs::remove_dir_all(workspace)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::remove_file(record)?;
            return Ok(false);
        }
        _ => return Err(io::ErrorKind::InvalidData.into()),
    }
    fs::remove_file(record)?;
    Ok(true)
}

fn sweep(root: &Path, pressure: bool) -> io::Result<(usize, usize)> {
    sweep_in(&root.join("jobs"), &root.join("job-leases"), pressure)
}

pub(super) fn sweep_in(jobs: &Path, dir: &Path, pressure: bool) -> io::Result<(usize, usize)> {
    if dir.is_symlink() || jobs.is_symlink() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let age = Duration::from_secs(if pressure { 60 } else { 3600 });
    let (mut removed, mut errors) = (0, 0);
    let result = visit(dir, |name| {
        if !attempt(name) {
            return true;
        }
        match reclaim(&dir.join(name), &jobs.join(name), age) {
            Ok(true) => removed += 1,
            Ok(false) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => errors += 1,
        }
        removed < BATCH
    });
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        result => result?,
    }
    Ok((removed, errors))
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn visit(dir: &Path, mut inspect: impl FnMut(&str) -> bool) -> io::Result<()> {
    for entry in fs::read_dir(dir)?.take(SCAN) {
        if let Some(name) = entry?.file_name().to_str() {
            if !inspect(name) {
                break;
            }
        }
    }
    Ok(())
}

// The directory cookie is only a scheduling hint, never evidence of ownership.
// Keep it on the lease directory itself, so replacement resets the position.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn visit(dir: &Path, inspect: impl FnMut(&str) -> bool) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let guard = File::options()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(dir)?;
    visit_file(guard, inspect)
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn visit_file(guard: File, inspect: impl FnMut(&str) -> bool) -> io::Result<()> {
    match guard.try_lock() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    // A concurrent fork can retain this open file description until exec.
    // Unlock explicitly on every return, including early page stops and errors.
    let result = visit_locked(&guard, inspect);
    guard.unlock()?;
    result
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn visit_locked(guard: &File, inspect: impl FnMut(&str) -> bool) -> io::Result<()> {
    use rustix::fs::{fgetxattr, fremovexattr, fsetxattr, XattrFlags};
    use rustix::io::Errno;
    const CURSOR: &str = "user.jewel.lease_scan_v1";
    let mut buf = [0u8; 8];
    let cursor = match fgetxattr(guard, CURSOR, &mut buf) {
        Ok(8) => Some(i64::from_le_bytes(buf)),
        Ok(_) | Err(Errno::RANGE) => Some(0),
        // Some filesystems report NODATA on read but NOTSUP on write.
        Err(Errno::NODATA) => {
            if rustix::fs::statat(guard, HINT, rustix::fs::AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                return visit_without_xattrs(guard, inspect);
            }
            None
        }
        Err(Errno::NOTSUP) => return visit_without_xattrs(guard, inspect),
        Err(e) => return Err(e.into()),
    };
    match page(guard, cursor, inspect)? {
        Some(next) => match fsetxattr(guard, CURSOR, &next.to_le_bytes(), XattrFlags::empty()) {
            Err(Errno::NOTSUP) if cursor.is_none() => create_hint(guard, next)?,
            result => result?,
        },
        None if cursor.is_some() => fremovexattr(guard, CURSOR)?,
        None => (),
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
const HINT: &str = ".jewel-lease-scan-v1";

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn create_hint(guard: &File, next: i64) -> io::Result<()> {
    use rustix::fs::{openat, Mode, OFlags};
    use std::os::unix::fs::{FileExt, MetadataExt};
    let mut record = [0u8; 24];
    record[..8].copy_from_slice(b"jewel-v1");
    record[8..16].copy_from_slice(&guard.metadata()?.ino().to_le_bytes());
    record[16..].copy_from_slice(&next.to_le_bytes());
    let file = File::from(openat(
        guard,
        HINT,
        OFlags::WRONLY | OFlags::CLOEXEC | OFlags::CREATE | OFlags::EXCL,
        Mode::RUSR | Mode::WUSR,
    )?);
    file.write_all_at(&record, 0)
}

// On filesystems without user xattrs keep a single fixed-size hint in the
// locked directory. Never truncate, replace or unlink an unfamiliar entry.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn visit_without_xattrs(guard: &File, inspect: impl FnMut(&str) -> bool) -> io::Result<()> {
    use rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags};
    use rustix::io::Errno;
    use std::os::unix::fs::{FileExt, MetadataExt};
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let parent = guard.metadata()?;
    let hint = match statat(guard, HINT, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => None,
        Err(e) => return Err(e.into()),
        Ok(st) => {
            if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let file = File::from(openat(guard, HINT, flags, Mode::empty())?);
            let meta = file.metadata()?;
            if meta.nlink() != 1
                || meta.uid() != parent.uid()
                || meta.mode() & 0o7777 != 0o600
                || meta.len() != 24
                || meta.ino() != st.st_ino
                || meta.dev() != parent.dev()
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut saved = [0; 24];
            file.read_exact_at(&mut saved, 0)?;
            if &saved[..8] != b"jewel-v1" || saved[8..16] != parent.ino().to_le_bytes() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Some((file, i64::from_le_bytes(saved[16..].try_into().unwrap())))
        }
    };
    let cursor = hint.as_ref().map(|(_, offset)| *offset);
    let next = page(guard, cursor, inspect)?.unwrap_or(0);
    if let Some((file, previous)) = hint {
        if previous != next {
            let meta = file.metadata()?;
            let named = statat(guard, HINT, AtFlags::SYMLINK_NOFOLLOW)?;
            if meta.nlink() != 1 || meta.ino() != named.st_ino || meta.dev() != named.st_dev {
                return Err(io::ErrorKind::InvalidData.into());
            }
            file.write_all_at(&next.to_le_bytes(), 16)?;
        }
    } else if next != 0 {
        create_hint(guard, next)?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn page(
    guard: &File,
    cursor: Option<i64>,
    mut inspect: impl FnMut(&str) -> bool,
) -> io::Result<Option<i64>> {
    use rustix::fs::Dir;
    let mut entries = Dir::read_from(guard)?;
    // A stale cookie can fail on seek, fail on the first read, or land at
    // EOF. Restart once, before charging any entries to this pass.
    let real_entry = |entry: &rustix::io::Result<rustix::fs::DirEntry>| match entry {
        Ok(e) => {
            let name = e.file_name().to_bytes();
            !matches!(name, b"." | b"..") && name != HINT.as_bytes()
        }
        Err(_) => true,
    };
    let mut first = None;
    if let Some(offset) = cursor.filter(|&offset| offset > 0 && offset < i64::MAX) {
        if entries.seek(offset).is_ok() {
            first = entries.find(real_entry).and_then(Result::ok);
        }
        if first.is_none() {
            // Some indexed directories still return EOF on the first read
            // after rewind. Open a fresh stream on the locked inode instead.
            entries = Dir::read_from(guard)?;
        }
    }
    let mut entries = first.into_iter().map(Ok).chain(entries.filter(real_entry));
    let mut scanned = 0;
    while let Some(entry) = entries.next().transpose()? {
        let name = entry.file_name().to_bytes();
        scanned += 1;
        let more = std::str::from_utf8(name).map_or(true, &mut inspect);
        if scanned == SCAN || !more {
            // Look ahead without inspecting another lease. An exact last page
            // needs neither an xattr nor an empty sweep on the next probe.
            if entries.next().transpose()?.is_none() {
                break;
            }
            // Advance even after an early stop: a stream of new expired leases
            // at the front must not starve older entries at the back.
            return Ok(Some(entry.offset()));
        }
    }
    Ok(None)
}

pub(super) fn collect(root: &Path) -> io::Result<Value> {
    let jobs = root.join("jobs");
    let pressure = disk_available(&jobs).is_some_and(|n| n < PRESSURE);
    let (removed, errors) = sweep(root, pressure)?;
    Ok(json!({"removed":removed, "errors":errors, "pressure":pressure}))
}

pub(super) fn admit(root: &Path, jobs: &Path) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    admit_with(root, || disk_available(jobs))
}

fn admit_with(root: &Path, available: impl Fn() -> Option<u64>) -> Result<(), String> {
    if available().ok_or(DISK_ERROR)? < PRESSURE {
        sweep(root, true).map_err(|e| e.to_string())?;
        if available().is_none_or(|n| n < RESERVE) {
            return Err(DISK_ERROR.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeConnection;
    use std::time::SystemTime;

    fn age(root: &Path, workspace: &Path, seconds: u64) {
        let path = root.join("job-leases").join(workspace.file_name().unwrap());
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    }

    fn abandon(mut node: NodeConnection) {
        node.workspace.take();
        let lease = node.workspace_lease.take().unwrap();
        lease.abandon_for_test().unwrap();
    }

    #[test]
    fn pressure_reclaims_only_abandoned_attempts_and_rechecks_free_space() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let mut live = NodeConnection::default();
        let current = live.open_workspace(root, "task", 1).unwrap();
        age(root, &current, 4000);
        let mut lost = NodeConnection::default();
        let abandoned = lost.open_workspace(root, "task", 2).unwrap();
        abandon(lost);
        age(root, &abandoned, 120);
        let legacy = root.join("jobs/task-1-1234567890123456789");
        fs::create_dir(&legacy).unwrap();
        assert_eq!(sweep(root, false).unwrap(), (0, 0));
        admit_with(root, || Some(if abandoned.exists() { 0 } else { RESERVE })).unwrap();
        assert!(admit_with(root, || Some(RESERVE - 1)).is_err());
        assert!(admit_with(root, || None).is_err());
        assert!(current.is_dir() && legacy.is_dir() && !abandoned.exists());
        drop(live);
        assert_eq!(fs::read_dir(root.join("job-leases")).unwrap().count(), 0);
    }

    #[test]
    fn sweeps_are_bounded_and_skip_corrupt_or_recent_records() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for i in 0..BATCH + 1 {
            let mut node = NodeConnection::default();
            let path = node.open_workspace(root, &format!("old-{i}"), 1).unwrap();
            abandon(node);
            age(root, &path, 4000);
        }
        let mut recent = NodeConnection::default();
        let path = recent.open_workspace(root, "recent", 1).unwrap();
        abandon(recent);
        assert_eq!(sweep(root, false).unwrap(), (BATCH, 0));
        assert_eq!(sweep(root, false).unwrap(), (1, 0));
        assert_eq!(sweep(root, true).unwrap(), (0, 0));
        fs::write(
            root.join("job-leases").join(path.file_name().unwrap()),
            "torn",
        )
        .unwrap();
        age(root, &path, 4000);
        assert_eq!(sweep(root, false).unwrap(), (0, 1));
        assert!(path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn abandoned_fixture_unlocks_both_inherited_descriptors() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let path = root.join("jobs/task-1-1234567890123456789");
        fs::create_dir_all(&path)?;
        let lease = Lease::claim(root, &path)?.unwrap();
        let record = lease.lock.try_clone()?;
        let directory = lease._directory.try_clone()?;
        age(root, &path, 4000);
        assert_eq!(sweep(root, false)?, (0, 0));
        lease.abandon_for_test()?;
        assert_eq!(sweep(root, false)?, (1, 0));
        drop((record, directory));
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn fallback_cursor_survives_reopen_and_refuses_replaced_hints() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let hint = dir.join(HINT);
        let scan = |seen: &mut Vec<String>| {
            let guard = File::open(dir)?;
            guard.lock()?;
            visit_without_xattrs(&guard, |name| {
                seen.push(name.to_owned());
                true
            })
        };
        let mut seen = Vec::new();
        for i in 0..SCAN {
            File::create_new(dir.join(i.to_string()))?;
        }
        scan(&mut seen)?;
        assert_eq!(seen.len(), SCAN);
        assert!(!hint.exists());
        seen.clear();
        for i in SCAN..2 * SCAN + 7 {
            File::create_new(dir.join(i.to_string()))?;
        }
        for size in [SCAN, SCAN, 7] {
            let before = seen.len();
            scan(&mut seen)?;
            assert_eq!(seen.len() - before, size);
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 2 * SCAN + 7);
        let original = std::fs::read(&hint)?;
        assert_eq!(&original[16..], &[0; 8]);
        let other = dir.join("keep");
        std::fs::hard_link(&hint, &other)?;
        assert!(scan(&mut seen).is_err());
        std::fs::remove_file(&hint)?;
        std::os::unix::fs::symlink(&other, &hint)?;
        assert!(scan(&mut seen).is_err());
        assert_eq!(std::fs::read(&other)?, original);
        std::fs::remove_file(&hint)?;
        std::fs::write(&hint, b"unrelated")?;
        assert!(scan(&mut seen).is_err());
        assert_eq!(std::fs::read(&hint)?, b"unrelated");
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn inherited_descriptor_does_not_skip_the_next_sweep() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        File::create_new(dir.join("one"))?;
        File::create_new(dir.join("two"))?;
        let guard = File::open(dir)?;
        // dup has the same flock lifetime as a descriptor inherited by fork.
        let inherited = guard.try_clone()?;
        let mut seen = Vec::new();
        visit_file(guard, |name| {
            seen.push(name.to_owned());
            false
        })?;
        visit(dir, |name| {
            seen.push(name.to_owned());
            true
        })?;
        drop(inherited);
        seen.sort();
        assert_eq!(seen, ["one", "two"]);
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn paged_scan_resumes_across_processes_and_wraps_after_the_last_entry() -> io::Result<()> {
        use std::collections::HashSet;
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        for i in 0..2 * SCAN + 7 {
            File::create_new(dir.join(i.to_string()))?;
        }
        let guard = File::open(dir)?;
        guard.lock()?;
        visit(dir, |_| panic!("overlapping sweep"))?;
        guard.unlock()?;
        drop(guard);
        let mut seen = HashSet::new();
        for size in [SCAN, SCAN, 7] {
            let before = seen.len();
            visit(dir, |name| {
                assert!(seen.insert(name.to_owned()));
                true
            })?;
            assert_eq!(seen.len() - before, size);
        }
        let mut wrapped = 0;
        visit(dir, |name| {
            assert!(seen.contains(name));
            wrapped += 1;
            true
        })?;
        assert_eq!(wrapped, SCAN);
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn exact_page_and_stale_cookies_do_not_waste_a_sweep() -> io::Result<()> {
        use rustix::fs::{fsetxattr, XattrFlags};
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let guard = File::open(dir)?;
        for i in 0..SCAN {
            File::create_new(dir.join(i.to_string()))?;
        }
        let key = "user.jewel.lease_scan_v1";
        for damaged in [
            &b"torn"[..],
            &[0; 32],
            &i64::MAX.to_le_bytes(),
            &(i64::MAX - 1).to_le_bytes(),
            &(-1i64).to_le_bytes(),
        ] {
            fsetxattr(&guard, key, damaged, XattrFlags::empty())?;
            for _ in 0..2 {
                let mut count = 0;
                visit(dir, |_| {
                    count += 1;
                    true
                })?;
                assert_eq!(count, SCAN, "cookie {damaged:?}");
                assert_eq!(
                    rustix::fs::fgetxattr(&guard, key, &mut [0; 8]),
                    Err(rustix::io::Errno::NODATA)
                );
            }
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn early_batches_advance_even_without_deleting_the_first_page() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        for i in 0..BATCH * 3 {
            File::create_new(tmp.path().join(i.to_string()))?;
        }
        let mut seen = std::collections::HashSet::new();
        for _ in 0..3 {
            let before = seen.len();
            visit(tmp.path(), |name| {
                assert!(seen.insert(name.to_owned()));
                seen.len() - before < BATCH
            })?;
        }
        assert_eq!(seen.len(), BATCH * 3);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn replacing_a_live_record_does_not_transfer_ownership() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut node = NodeConnection::default();
        let path = node.open_workspace(root, "live", 1).unwrap();
        let record = root.join("job-leases").join(path.file_name().unwrap());
        fs::rename(&record, root.join("original")).unwrap();
        fs::copy(root.join("original"), &record).unwrap();
        age(root, &path, 4000);
        assert_eq!(sweep(root, true).unwrap(), (0, 0));
        assert!(path.is_dir());
        drop(node);
        assert!(record.is_file());
        assert!(!path.exists());
    }

    #[test]
    fn stale_record_cannot_delete_replacement_or_unrelated_directory() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let mut owner = NodeConnection::default();
        let path = owner.open_workspace(root, "my-job", 10).unwrap();
        age(root, &path, 4000);
        fs::rename(&path, root.join("original")).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), "unrelated").unwrap();
        drop(owner);
        assert_eq!(sweep(root, true).unwrap(), (0, 1));
        assert_eq!(fs::read_to_string(path.join("keep")).unwrap(), "unrelated");
        assert!(root.join("original").is_dir());
    }
}
