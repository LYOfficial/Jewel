// SPDX-License-Identifier: GPL-3.0-or-later
//! Fetch a bounded, shallow release snapshot. Only bundle bytes survive a
//! session; never trust a previous checkout, repository config or hook.
use super::*;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{fs, process::Stdio};

pub(super) const MAX: u64 = 64 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pull {
    digest: String,
    total_size: u64,
    offset: u64,
    chunk: String,
    port: u16,
    key: String,
    timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    archive_receipt: Option<String>,
    repository: String,
    revision: String,
    base: Option<String>,
    bundle: String,
    digest: String,
    size: u64,
}

pub(super) fn valid(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn path(root: &Path, kind: &str, key: &str) -> Result<PathBuf> {
    ensure!(valid(key, 64));
    Ok(root.join("git-build").join(kind).join(key))
}

fn cached(file: &Path) -> Option<String> {
    use std::io::Read;
    let mut header = [0u8; 77];
    let mut f = fs::File::open(file).ok()?;
    f.read_exact(&mut header).ok()?;
    let revision = std::str::from_utf8(&header)
        .ok()?
        .strip_prefix("# v2 git bundle\n")?
        .strip_suffix(" refs/heads/release\n\n")?;
    valid(revision, 40).then(|| revision.to_owned())
}

// Only offer a complete, intact cache as a delta base. On a torn rename or
// damaged pack, a new deployment will request a fresh standalone snapshot.
fn verified_base(file: &Path) -> Option<String> {
    let revision = cached(file)?;
    let checksum = file.with_extension("sha256");
    if file.metadata().ok()?.len() > MAX || checksum.metadata().ok()?.len() != 64 {
        return None;
    }
    (file_digest(file).ok()? == fs::read_to_string(checksum).ok()?).then_some(revision)
}

fn archive_present(root: &Path, digest: &str, size: u64) -> bool {
    if !valid(digest, 64) || !(1..=MAX).contains(&size) {
        return false;
    }
    let output = root.join("artifacts").join(digest);
    storage::validate(&output, &[""]).is_ok()
        && output.is_file()
        && output.metadata().is_ok_and(|m| m.len() == size)
        && file_digest(&output).as_deref() == Ok(digest)
}

async fn pull(root: &Path, p: Pull) -> Result<Value> {
    let target = path(root, "incoming", &p.digest)?;
    ensure!(p.port != 0 && valid(&p.key, 64) && valid(&p.chunk, 64));
    ensure!(
        (1..=MAX).contains(&p.total_size)
            && p.offset < p.total_size
            && p.offset.is_multiple_of(RELAY_CHUNK as u64)
    );
    ensure!((1..=900_000).contains(&p.timeout_ms));
    let size = (p.total_size - p.offset).min(RELAY_CHUNK as u64);
    let mut data = vec![0u8; size as usize];
    let read = async {
        let mut stream =
            tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, p.port)).await?;
        stream.write_all(p.key.as_bytes()).await?;
        stream.read_exact(&mut data).await
    };
    if !matches!(
        tokio::time::timeout(Duration::from_millis(p.timeout_ms), read).await,
        Ok(Ok(_))
    ) {
        return Ok(json!({"retry":true}));
    }
    ensure!(hex::encode(Sha256::digest(&data)) == p.chunk);
    // Never hold the cross-process accounting lock during a network read.
    let _quota = storage::lock(root)?;
    storage::incoming(&target, p.total_size, false)?;
    let ack = write_chunk(
        target,
        &p.digest,
        p.offset,
        p.total_size,
        p.offset + size == p.total_size,
        &data,
        Publication::Bundle,
    )
    .map_err(anyhow::Error::msg)?;
    Ok(json!(ack))
}

async fn git(dir: &Path, args: &[&str], file: Option<&Path>, limit: u64) -> Result<Vec<u8>> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "gc.auto=0",
        ])
        .args(args);
    if let Some(file) = file {
        cmd.arg(file).arg("+refs/heads/release:refs/heads/release");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let (mut child, _group) = CommandGroup::spawn(&mut cmd)?;
    let mut data = Vec::new();
    child
        .stdout
        .take()
        .context("git stdout")?
        .take(limit + 1)
        .read_to_end(&mut data)
        .await?;
    ensure!(data.len() as u64 <= limit && child.wait().await?.success());
    Ok(data)
}

async fn fetch(dir: &Path, bundle: &Path, revision: &str) -> Result<()> {
    ensure!(cached(bundle).as_deref() == Some(revision) && bundle.metadata()?.len() <= MAX);
    git(
        dir,
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--",
        ],
        Some(bundle),
        128,
    )
    .await?;
    ensure!(
        git(dir, &["rev-parse", "refs/heads/release^{commit}"], None, 41).await?
            == format!("{revision}\n").as_bytes()
    );
    Ok(())
}

async fn archive(root: &Path, a: Archive) -> Result<Value> {
    ensure!(valid(&a.revision, 40) && valid(&a.digest, 64) && (1..=MAX).contains(&a.size));
    let cache = path(root, "cache", &a.repository)?;
    let bundle = path(root, "incoming", &a.bundle)?;
    let _quota = storage::lock(root)?;
    storage::validate(&cache, &["", "sha256", "owner"])?;
    storage::validate(&bundle, &["", "part", "lock"])?;
    let Some(_lock) = execution_lock(&cache).map_err(anyhow::Error::msg)? else {
        return Ok(json!({"retry":true}));
    };
    let output = root.join("artifacts").join(&a.digest);
    {
        let _budget = storage::artifact_lock(&output)?;
        if archive_present(root, &a.digest, a.size) {
            let _artifact = state_file_lock(&output).map_err(anyhow::Error::msg)?;
            release_archives::stamp(&output, a.archive_receipt.as_deref(), false)?;
            storage::finish(&bundle)?;
            return Ok(json!(a.digest));
        }
    }
    ensure!(
        bundle.metadata()?.len() <= MAX && file_digest(&bundle).ok().as_ref() == Some(&a.bundle)
    );
    let temp = storage::scratch(root, a.size)?;
    let dir = &temp.path;
    git(
        dir,
        &[
            "init",
            "--quiet",
            "--bare",
            "--template=",
            "--initial-branch=main",
        ],
        None,
        0,
    )
    .await?;
    let shallow = dir.join("shallow");
    if let Some(base) = a.base.as_deref() {
        ensure!(valid(base, 40) && verified_base(&cache).as_deref() == Some(base));
        fs::write(&shallow, format!("{base}\n"))?;
        fetch(dir, &cache, base).await?;
        fs::write(&shallow, format!("{base}\n{}\n", a.revision))?;
    } else {
        fs::write(&shallow, format!("{}\n", a.revision))?;
    }
    fetch(dir, &bundle, &a.revision).await?;
    fs::write(&shallow, format!("{}\n", a.revision))?;
    let data = git(dir, &["archive", "--format=tar", &a.revision], None, a.size).await?;
    ensure!(data.len() as u64 == a.size && hex::encode(Sha256::digest(&data)) == a.digest);
    let next = dir.join("snapshot.bundle");
    git(
        dir,
        &[
            "bundle",
            "create",
            "--version=2",
            "snapshot.bundle",
            "refs/heads/release",
        ],
        None,
        0,
    )
    .await?;
    ensure!(cached(&next).as_ref() == Some(&a.revision) && next.metadata()?.len() <= MAX);
    let checksum = dir.join("snapshot.sha256");
    fs::write(&checksum, file_digest(&next).map_err(anyhow::Error::msg)?)?;
    let mut out = tempfile::NamedTempFile::new_in(dir)?;
    out.write_all(&data)?;
    out.as_file().sync_all()?;
    let _budget = storage::publish(&output, a.size)?;
    let _artifact = state_file_lock(&output).map_err(anyhow::Error::msg)?;
    let keep = storage::cache_fits(&cache, next.metadata()?.len())?;
    if archive_present(root, &a.digest, a.size) {
        release_archives::stamp(&output, a.archive_receipt.as_deref(), false)?;
    } else {
        release_archives::stamp(out.path(), a.archive_receipt.as_deref(), true)?;
        out.persist(&output)?;
        fs::File::open(output.parent().unwrap())?.sync_all()?;
    }
    if keep {
        fs::rename(next, &cache)?;
        fs::rename(checksum, cache.with_extension("sha256"))?;
    }
    storage::finish(&bundle)?;
    Ok(json!(a.digest))
}

async fn run(method: &str, params: Value) -> Result<Value> {
    ensure!(cfg!(target_os = "linux"));
    let root = node_state_root();
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.recursive(true).create(root.join("git-build"))?;
    let root = root.canonicalize()?;
    ensure!(!root.join("git-build").is_symlink() && !root.join("artifacts").is_symlink());
    match method {
        "git.base" => {
            let cache = path(
                &root,
                "cache",
                params["repository"].as_str().context("repository")?,
            )?;
            let _quota = storage::lock(&root)?;
            storage::validate(&cache, &["", "sha256"])?;
            Ok(json!({"base":verified_base(&cache)}))
        }
        "git.prepare" => {
            // A previous archive reply may have been lost after the incoming
            // bundle was removed. Recheck the final artifact before pulling.
            let ready = archive_present(
                &root,
                params["archive"].as_str().unwrap_or_default(),
                params["archive_size"].as_u64().unwrap_or_default(),
            );
            let p: ArtifactPrepareRequest = serde_json::from_value(params)?;
            p.validate().map_err(anyhow::Error::msg)?;
            let file = path(&root, "incoming", &p.digest)?;
            if ready && (1..=MAX).contains(&p.total_size) {
                return Ok(json!(ArtifactPutChunkResponse {
                    digest: p.digest,
                    received: p.total_size,
                    complete: true
                }));
            }
            let _quota = storage::lock(&root)?;
            storage::sweep_scratch(&root)?;
            storage::incoming(&file, p.total_size, true)?;
            Ok(json!(
                prepare_at(file, p, Publication::Bundle).map_err(anyhow::Error::msg)?
            ))
        }
        "git.pull" => pull(&root, serde_json::from_value(params)?).await,
        "git.archive" => {
            release_archives::transfer_receipt(&params).map_err(anyhow::Error::msg)?;
            tokio::time::timeout(
                Duration::from_secs(60),
                archive(&root, serde_json::from_value(params)?),
            )
            .await?
        }
        _ => anyhow::bail!("unknown method"),
    }
}

pub(super) async fn dispatch(method: &str, params: Value) -> Result<Value, NodeRequestError> {
    run(method, params).await.map_err(|e| {
        if e.is::<storage::Full>() {
            NodeRequestError::StorageFull
        } else {
            NodeRequestError::Deployment(format!("{method} failed"))
        }
    })
}
