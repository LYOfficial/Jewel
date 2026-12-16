// SPDX-License-Identifier: GPL-3.0-or-later
//! Separate job uploads from relay and Git archives, even on a shared SSH
//! account. A delayed remove must never delete a later upload of the same SHA.
use super::{
    artifact_file, decode_chunk, file_digest, git_build, read_chunk, state_file_lock, storage,
    write_chunk, ArtifactGetChunkRequest, ArtifactPutChunkRequest, NodeRequestError,
};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Transfer {
    receipt: String,
    #[serde(flatten)]
    chunk: ArtifactPutChunkRequest,
}

#[derive(Deserialize)]
struct Remove {
    receipt: String,
    digest: String,
}

pub(super) fn receipt(marker: &[u8]) -> Option<&str> {
    let value = std::str::from_utf8(marker.strip_prefix(b"jewel-job-v1:")?).ok()?;
    git_build::valid(value, 32).then_some(value)
}

fn path(digest: &str) -> Result<PathBuf> {
    let path = artifact_file(digest, "job-").map_err(anyhow::Error::msg)?;
    storage::validate(&path, &["part", "lock"])?;
    Ok(path)
}

// The quota lock serializes this check with writers and collection in other
// SSH processes. Fence a new .part even if its first chunk fails verification.
// An existing published copy keeps its owner until write_chunk succeeds.
fn fence_upload(path: &Path, next: &str) -> Result<()> {
    let mut lock = state_file_lock(path).map_err(anyhow::Error::msg)?;
    let mut bytes = [0; storage::JOB.len()];
    lock.read_exact(&mut bytes)?;
    let current = receipt(&bytes).ok_or_else(|| anyhow::anyhow!("invalid receipt"))?;
    if bytes == storage::JOB {
        ensure!(!path.try_exists()?);
        lock.seek(SeekFrom::End(-32))?;
        lock.write_all(next.as_bytes())?;
        lock.sync_data()?;
    } else {
        // Controller UUIDv7 receipts are ordered, even within a millisecond.
        ensure!(current.as_bytes()[12] == b'7' && current < next);
    }
    Ok(())
}

fn run(method: &str, params: Value) -> Result<Value> {
    match method {
        "job_artifact.put_chunk" | "job_artifact.upload" => {
            let Transfer { receipt, chunk } = serde_json::from_value(params)?;
            ensure!(git_build::valid(&receipt, 32) && receipt != "0".repeat(32));
            let data = decode_chunk(&chunk).map_err(anyhow::Error::msg)?;
            let path = path(&chunk.digest)?;
            // An SSH request can outlive its caller. Check the controller's
            // UUIDv7 timestamp *under* the same lock as abandon, before even
            // creating the marker. Old controllers use put_chunk without it.
            let _quota = storage::artifact_lock(&path)?;
            if method == "job_artifact.upload" {
                ensure!(receipt.as_bytes()[12] == b'7');
                let issued = u64::from_str_radix(&receipt[..12], 16)? / 1000;
                ensure!(super::now_epoch_seconds().abs_diff(issued) <= 300);
            }
            storage::admit_job(&path, chunk.total_size)?;
            if method == "job_artifact.upload" {
                fence_upload(&path, &receipt)?;
            }
            let ack = write_chunk(
                path,
                &chunk.digest,
                chunk.offset,
                chunk.total_size,
                chunk.complete,
                &data,
                super::Publication::Job(&receipt),
            )
            .map_err(anyhow::Error::msg)?;
            Ok(json!({"receipt":receipt,"transfer":ack}))
        }
        "job_artifact.get_chunk" => {
            let req: ArtifactGetChunkRequest = serde_json::from_value(params)?;
            Ok(json!(
                read_chunk(path(&req.digest)?, req).map_err(anyhow::Error::msg)?
            ))
        }
        "job_artifact.remove" | "job_artifact.abandon" => {
            let req: Remove = serde_json::from_value(params)?;
            ensure!(git_build::valid(&req.receipt, 32) && req.receipt != "0".repeat(32));
            ensure!(git_build::valid(&req.digest, 64));
            let file = path(&req.digest)?;
            let _quota = storage::artifact_lock(&file)?;
            let part = file.with_extension("part");
            let marker = file.with_extension("lock");
            let removed = file.try_exists()? || part.try_exists()?;
            if marker.try_exists()? {
                let mut lock = state_file_lock(&file).map_err(anyhow::Error::msg)?;
                let mut bytes = Vec::new();
                (&mut lock).take(128).read_to_end(&mut bytes)?;
                let current = receipt(&bytes).ok_or_else(|| anyhow::anyhow!("invalid receipt"))?;
                if method == "job_artifact.abandon" && current != req.receipt {
                    // Only an unacknowledged intent may be retired on mismatch.
                    // The current owner and any bound download remain untouched.
                    return Ok(json!({"digest":req.digest,"receipt":req.receipt,"removed":false}));
                }
                ensure!(current == req.receipt);
                if file.try_exists()? {
                    ensure!(
                        file.metadata()?.len() <= 4 << 30
                            && file_digest(&file).ok().as_ref() == Some(&req.digest)
                    );
                    fs::remove_file(&file)?;
                }
                if part.try_exists()? {
                    fs::remove_file(part)?;
                }
                fs::remove_file(marker)?;
            } else {
                ensure!(!removed);
            }
            #[cfg(unix)]
            fs::File::open(file.parent().unwrap())?.sync_all()?;
            Ok(json!({"digest":req.digest,"receipt":req.receipt,"removed":removed}))
        }
        _ => anyhow::bail!("unknown method"),
    }
}

pub(super) fn dispatch(method: &str, params: Value) -> Result<Value, NodeRequestError> {
    run(method, params).map_err(|error| match error.downcast::<NodeRequestError>() {
        Ok(e) => e,
        Err(_) => NodeRequestError::Deployment(format!("{method} failed")),
    })
}
