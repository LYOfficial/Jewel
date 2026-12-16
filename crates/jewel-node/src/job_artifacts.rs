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
use std::{fs, io::Read, path::PathBuf};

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

fn run(method: &str, params: Value) -> Result<Value> {
    match method {
        "job_artifact.put_chunk" => {
            let Transfer { receipt, chunk } = serde_json::from_value(params)?;
            ensure!(git_build::valid(&receipt, 32) && receipt != "0".repeat(32));
            let data = decode_chunk(&chunk).map_err(anyhow::Error::msg)?;
            let path = path(&chunk.digest)?;
            let _quota = storage::artifact(&path, chunk.total_size, false)?;
            let ack = write_chunk(
                path,
                &chunk.digest,
                chunk.offset,
                chunk.total_size,
                chunk.complete,
                &data,
                Some(&receipt),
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
        "job_artifact.remove" => {
            let req: Remove = serde_json::from_value(params)?;
            ensure!(git_build::valid(&req.receipt, 32) && req.receipt != "0".repeat(32));
            let file = path(&req.digest)?;
            let _quota = storage::artifact_lock(&file)?;
            let part = file.with_extension("part");
            let marker = file.with_extension("lock");
            let removed = file.try_exists()? || part.try_exists()?;
            if marker.try_exists()? {
                let mut lock = state_file_lock(&file).map_err(anyhow::Error::msg)?;
                let mut bytes = Vec::new();
                (&mut lock).take(128).read_to_end(&mut bytes)?;
                ensure!(receipt(&bytes) == Some(req.receipt.as_str()));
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
