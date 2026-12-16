// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep ownership on the verified tar inode, never on a reusable pathname.
//! Called under the artifact quota lock and then the per-digest lock.
use super::{artifact_path, git_build, state_file_lock, storage, NodeRequestError};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
use std::fs;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    digest: String,
    receipt: String,
}

fn valid(receipt: &str) -> bool {
    git_build::valid(receipt, 32)
        && receipt.as_bytes()[12] == b'7'
        && matches!(receipt.as_bytes()[16], b'8' | b'9' | b'a' | b'b')
}

pub(super) fn transfer_receipt(params: &Value) -> Result<Option<String>, String> {
    match params.get("archive_receipt") {
        None => Ok(None),
        Some(Value::String(s))
            if valid(s) && cfg!(all(target_os = "linux", target_pointer_width = "64")) =>
        {
            Ok(Some(s.clone()))
        }
        _ => Err("invalid archive receipt".into()),
    }
}

// The older digest-only RPC must not bypass receipt matching on a managed file.
pub(super) fn allow_legacy_remove(path: &Path) -> Result<()> {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    if path.try_exists()? {
        ensure!(marker::read(&fs::File::open(path)?)?.is_none());
    }
    #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
    let _ = path;
    Ok(())
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod marker {
    use super::*;
    use rustix::fs::{fgetxattr, fremovexattr, fsetxattr, XattrFlags};
    use rustix::io::Errno;
    use std::os::unix::fs::MetadataExt;

    const OWNER: &str = "user.jewel.archive_v1";

    pub(super) fn read(file: &fs::File) -> Result<Option<String>> {
        let mut bytes = [0; 48];
        match fgetxattr(file, OWNER, &mut bytes) {
            Ok(48) => {
                let meta = file.metadata()?;
                ensure!(
                    bytes[32..40] == meta.dev().to_le_bytes()
                        && bytes[40..] == meta.ino().to_le_bytes(),
                    "archive inode changed"
                );
                let receipt = String::from_utf8(bytes[..32].to_vec())?;
                ensure!(valid(&receipt));
                Ok(Some(receipt))
            }
            Err(Errno::NODATA | Errno::NOTSUP) => Ok(None),
            _ => anyhow::bail!("unreadable archive receipt"),
        }
    }

    pub(super) fn stamp(path: &Path, next: Option<&str>, fresh: bool) -> Result<()> {
        let file = fs::File::open(path)?;
        if let Some(current) = read(&file)? {
            if let Some(next) = next {
                ensure!(current.as_str() <= next, "superseded archive transfer");
            } else {
                // A controller without retention support reused the archive.
                fremovexattr(&file, OWNER)?;
            }
        } else if !fresh || next.is_none() {
            // Never adopt legacy files, even on a full content match.
            return Ok(());
        }
        if let Some(next) = next {
            ensure!(valid(next));
            let meta = file.metadata()?;
            let mut bytes = next.as_bytes().to_vec();
            bytes.extend(meta.dev().to_le_bytes());
            bytes.extend(meta.ino().to_le_bytes());
            match fsetxattr(&file, OWNER, &bytes, XattrFlags::empty()) {
                Ok(()) => (),
                Err(Errno::NOTSUP) if fresh => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
        file.sync_all()?;
        fs::File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
    }
}

pub(super) fn stamp(path: &Path, next: Option<&str>, fresh: bool) -> Result<()> {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    return marker::stamp(path, next, fresh);
    #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
    {
        let _ = (path, fresh);
        ensure!(next.is_none());
        Ok(())
    }
}

fn remove(req: Removal) -> Result<Value> {
    ensure!(valid(&req.receipt) && git_build::valid(&req.digest, 64));
    let path = artifact_path(&req.digest).map_err(anyhow::Error::msg)?;
    let _quota = storage::artifact_lock(&path)?;
    let outcome = if !path.try_exists()? {
        "absent"
    } else {
        let _digest = state_file_lock(&path).map_err(anyhow::Error::msg)?;
        remove_owned(&path, &req)?
    };
    Ok(json!({"digest":req.digest,"receipt":req.receipt,"outcome":outcome}))
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn remove_owned(path: &Path, req: &Removal) -> Result<&'static str> {
    use std::os::unix::fs::MetadataExt;
    let file = fs::File::open(path)?;
    let Some(current) = marker::read(&file)? else {
        return Ok("unowned");
    };
    if current != req.receipt {
        return Ok("superseded");
    }
    let meta = file.metadata()?;
    ensure!((1..=git_build::MAX).contains(&meta.len()));
    ensure!(super::reader_digest(&file).ok().as_ref() == Some(&req.digest));
    let named = path.symlink_metadata()?;
    ensure!(
        named.is_file()
            && named.nlink() == 1
            && named.dev() == meta.dev()
            && named.ino() == meta.ino()
    );
    fs::remove_file(path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok("removed")
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn remove_owned(_: &Path, _: &Removal) -> Result<&'static str> {
    anyhow::bail!("unsupported node")
}

pub(super) fn dispatch(params: Value) -> Result<Value, NodeRequestError> {
    let req = serde_json::from_value(params)
        .map_err(|_| NodeRequestError::InvalidParams("invalid archive receipt".into()))?;
    remove(req).map_err(|_| NodeRequestError::Deployment("archive cleanup refused".into()))
}
