// SPDX-License-Identifier: GPL-3.0-or-later
//! One shallow commit, no upload-pack access to the repository. A previous
//! confirmed snapshot can supply identical objects, never additional history.
use super::*;
use anyhow::ensure;
use std::collections::BTreeSet;

const OBJECTS: u64 = 32_768;
const MAX_SOURCE: u64 = 10 << 20;

fn oid(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

async fn git(repo: &FsPath, args: &[&str], input: Vec<u8>, max: u64) -> Result<Vec<u8>> {
    let mut child = TokioCommand::new("git")
        .arg("--no-replace-objects")
        .args(args)
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().context("Git input")?;
    let mut stdout = child.stdout.take().context("Git output")?.take(max + 1);
    let mut output = Vec::new();
    tokio::try_join!(
        async move { stdin.write_all(&input).await },
        stdout.read_to_end(&mut output)
    )?;
    ensure!(output.len() as u64 <= max, ArchiveTooLarge);
    ensure!(child.wait().await?.success(), "Git snapshot failed");
    Ok(output)
}

async fn objects(repo: &FsPath, revision: &str) -> Result<BTreeSet<String>> {
    ensure!(oid(revision));
    let ids = git(
        repo,
        &[
            "rev-list",
            "--objects",
            "--no-object-names",
            "--no-walk",
            revision,
        ],
        vec![],
        OBJECTS * 41,
    )
    .await?;
    let ids: BTreeSet<_> = std::str::from_utf8(&ids)?
        .lines()
        .map(str::to_owned)
        .collect();
    ensure!(ids.contains(revision) && ids.iter().all(|id| oid(id)));
    Ok(ids)
}

async fn build(repo: &FsPath, revision: &str, base: Option<&str>) -> Result<Vec<u8>> {
    let mut ids = objects(repo, revision).await?;
    let lines = |ids: &BTreeSet<String>| {
        ids.iter()
            .flat_map(|id| id.bytes().chain(std::iter::once(b'\n')))
            .collect::<Vec<_>>()
    };
    // Include export-ignored objects in the bound. A tiny tar alone is not
    // evidence of a small Git tree.
    let sizes = git(
        repo,
        &["cat-file", "--batch-check=%(objectsize)"],
        lines(&ids),
        OBJECTS * 24,
    )
    .await?;
    let mut total = 0u64;
    for size in std::str::from_utf8(&sizes)?.lines() {
        total = total.saturating_add(size.parse::<u64>()?);
        ensure!(total <= MAX_SOURCE, ArchiveTooLarge);
    }
    if let Some(previous) = base {
        let old = objects(repo, previous).await?;
        ids.retain(|id| !old.contains(id));
    }
    let mut bundle = format!("# v2 git bundle\n{revision} refs/heads/release\n\n").into_bytes();
    // Do not depend on existing pack order, deltas or the controller's CPU
    // count: a transfer reconstructed after a restart uses the same offsets.
    bundle.extend(
        git(
            repo,
            &[
                "pack-objects",
                "--stdout",
                "--threads=1",
                "--window=0",
                "--no-reuse-object",
                "--compression=6",
            ],
            lines(&ids),
            MAX_SOURCE + 1024 * 1024,
        )
        .await?,
    );
    Ok(bundle)
}

pub(super) async fn bundle(repo: &FsPath, revision: &str, base: Option<&str>) -> Result<Vec<u8>> {
    timeout(Duration::from_secs(30), build(repo, revision, base)).await?
}

fn estimate(link: &relay::Link, bytes: usize) -> u64 {
    // Control request, reverse channel open, key exchange and receipt.
    (link.estimate(bytes).as_micros() + 3 * u128::from(link.rtt_us)).div_ceil(1000) as u64
}

pub(super) fn estimate_ms(link: &relay::Link, data: &[u8]) -> u64 {
    data.chunks(RELAY_CHUNK)
        .map(|c| estimate(link, c.len()))
        .sum()
}

// A fresh, unguessable key authorizes exactly one chunk on one connection.
// No listener task survives cancellation or a failed control exchange.
async fn serve(listener: &TokioListener, key: &str, data: &[u8], rate: relay::Rate) -> Result<()> {
    loop {
        let (mut conn, _) = listener.accept().await?;
        let mut proof = [0u8; 64];
        if !matches!(
            timeout(Duration::from_secs(6), conn.read_exact(&mut proof)).await,
            Ok(Ok(_))
        ) || proof != key.as_bytes()
        {
            continue;
        }
        if let Some(rate) = rate {
            let start = tokio::time::Instant::now();
            let step = (rate.get() as usize / 20).clamp(1, 32768);
            let mut sent = 0;
            for part in data.chunks(step) {
                sent += part.len();
                tokio::time::sleep_until(
                    start + Duration::from_secs_f64(sent as f64 / f64::from(rate.get())),
                )
                .await;
                conn.write_all(part).await?;
            }
        } else {
            conn.write_all(data).await?;
        }
        conn.shutdown().await?;
        return Ok(());
    }
}

async fn send(
    store: &Store,
    session: &mut NodeSession,
    id: &str,
    data: &[u8],
    hash: &str,
    mut offset: u64,
    rate: relay::Rate,
) -> Result<()> {
    let link = relay::measure(session, rate).await?;
    let listener = TokioListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let port = session
        .forward_git_chunks(listener.local_addr()?.port())
        .await?;
    let missing = &data[offset as usize..];
    let mut remaining_ms = estimate_ms(&link, missing);
    for chunk in missing.chunks(RELAY_CHUNK) {
        let end = offset + chunk.len() as u64;
        let estimate_ms = estimate(&link, chunk.len());
        let deadline = Duration::from_millis((estimate_ms * 4 + 5000).clamp(30000, 900000));
        let event = json!({"event":"git-build.sending","offset":offset,"link":link,"wire_bytes":chunk.len(),"estimate_ms":estimate_ms,"remaining_ms":remaining_ms,"deadline_ms":deadline.as_millis()});
        store
            .record_transfer(
                id,
                hash,
                RelayUpdate::Sending {
                    offset,
                    rtt_us: link.rtt_us,
                    bytes_per_second: link.bytes_per_second,
                    estimate_ms,
                    remaining_ms,
                },
                &event.to_string(),
            )
            .await?;
        let key = hex::encode(rand::random::<[u8; 32]>());
        let request = RpcRequest {
            id: 10 + offset,
            method: "git.pull".into(),
            params: json!({"digest":hash,"total_size":data.len(),"offset":offset,"chunk":digest(chunk),"port":port,"key":key,"timeout_ms":deadline.as_millis()}),
        };
        let started = std::time::Instant::now();
        let supply = serve(&listener, &key, chunk, rate);
        tokio::pin!(supply);
        let reply = session.request_paced(request, deadline, None);
        tokio::pin!(reply);
        let response = tokio::select! {
            result=&mut reply=>result?,
            sent=&mut supply=>{ sent.map_err(|_|jewel_ssh::SshClientError::ChannelClosed)?;reply.await? },
        };
        let result = checked(response, "target rejected Git chunk")?;
        if result["retry"] == true {
            return Err(jewel_ssh::SshClientError::ChannelClosed.into());
        }
        let ack: ArtifactPutChunkResponse = serde_json::from_value(result)?;
        ensure!(
            ack.digest == hash && ack.received == end && ack.complete == (end == data.len() as u64),
            "invalid Git acknowledgement"
        );
        let elapsed_ms = started.elapsed().as_millis() as u64;
        store
            .record_transfer(
                id,
                hash,
                RelayUpdate::Confirmed {
                    offset,
                    end,
                    elapsed_ms,
                },
                &json!({"event":"git-build.confirmed","end":end,"elapsed_ms":elapsed_ms})
                    .to_string(),
            )
            .await?;
        remaining_ms -= estimate_ms;
        offset = end;
    }
    Ok(())
}

pub(super) async fn deliver(
    store: &Store,
    session: &mut NodeSession,
    deployment: &DeploymentRecord,
    repo: &FsPath,
    repository: &str,
    (archive, identity): (&[u8], &ArchiveIdentity),
    rate: relay::Rate,
) -> Result<()> {
    let id = &deployment.id;
    let revision = &deployment.revision;
    let repository = digest(repository.as_bytes());
    let node = session
        .request(RpcRequest {
            id: 2,
            method: "git.base".into(),
            params: json!({"repository":repository}),
        })
        .await?
        .result
        .context("Git deployment node unavailable")?;
    let candidate = node["base"].as_str().filter(|s| oid(s) && s != revision);
    let base = store.pin_git_base(id, candidate).await?;
    let data = bundle(repo, revision, base.as_deref())
        .await
        .map_err(|error| {
            if error.is::<ArchiveTooLarge>() {
                anyhow::anyhow!("Git snapshot exceeds 10 MiB or 32768 objects")
            } else {
                error
            }
        })?;
    let hash = digest(&data);
    let expected = identity.digest.as_str();
    let total = data.len() as u64;
    let chunks: Vec<_> = data.chunks(RELAY_CHUNK).map(digest).collect();
    let response = session
        .request(RpcRequest {
            id: 3,
            method: "git.prepare".into(),
            params: json!({"digest":hash,"total_size":total,"chunks":chunks,"archive":expected,"archive_size":archive.len()}),
        })
        .await?;
    let ack: ArtifactPutChunkResponse =
        serde_json::from_value(checked(response, "target rejected Git manifest")?)?;
    let received = ack.received;
    ensure!(
        ack.digest == hash
            && received <= total
            && ack.complete == (received == total)
            && (ack.complete || received.is_multiple_of(RELAY_CHUNK as u64)),
        "invalid Git resume offset"
    );
    let manifest = json!({"event":"git-build.manifest","base":base,"revision":revision,"received":received,"total":total,"archive_bytes":archive.len()});
    store
        .record_transfer(
            id,
            &hash,
            RelayUpdate::Manifest { total, received },
            &manifest.to_string(),
        )
        .await?;
    if !ack.complete {
        let result = send(store, session, id, &data, &hash, received, rate).await;
        session.stop_forwarding().await;
        result?;
    }
    let mut request = RpcRequest {
        id: 4,
        method: "git.archive".into(),
        params: json!({"repository":repository,"bundle":hash,"revision":revision,"base":base,"size":archive.len(),"digest":expected}),
    };
    if let Some(receipt) = &identity.receipt {
        request.params["archive_receipt"] = json!(receipt);
    }
    let response = session
        .request_paced(request, Duration::from_secs(75), None)
        .await?;
    let result = checked(response, "target rejected Git snapshot or archive digest")?;
    if result["retry"] == true {
        return Err(jewel_ssh::SshClientError::ChannelClosed.into());
    }
    ensure!(result == expected, "target Git archive mismatch");
    store.confirm_git_archive(id, &hash, expected).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn git_snapshot_excludes_history_and_bounds_export_ignored_objects() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path();
        let local = |args: &[&str]| -> Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(repo)
                .args([
                    "-c",
                    "user.name=Demo",
                    "-c",
                    "user.email=test@example.org",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()?;
            ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(String::from_utf8(out.stdout)?.trim().to_owned())
        };
        local(&["init", "-q", "--template="])?;
        let commit = || -> Result<String> {
            local(&["add", "."])?;
            local(&["commit", "-qm", "snapshot"])?;
            local(&["rev-parse", "HEAD"])
        };
        std::fs::write(repo.join("private"), "old only")?;
        let parent = commit()?;
        let private = local(&["rev-parse", "HEAD:private"])?;
        std::fs::remove_file(repo.join("private"))?;
        std::fs::write(repo.join("stable"), rand::random::<[u8; 8192]>())?;
        let base = commit()?;
        std::fs::write(repo.join("changed"), "new")?;
        let revision = commit()?;
        let ids = objects(repo, &revision).await?;
        assert!(!ids.contains(&parent) && !ids.contains(&private) && !ids.contains(&base));
        let full = bundle(repo, &revision, None).await?;
        let delta = bundle(repo, &revision, Some(&base)).await?;
        let expected = archive(repo.to_owned(), &revision).await?;
        local(&["replace", &revision, &parent])?;
        assert_eq!(archive(repo.to_owned(), &revision).await?, expected);
        assert_eq!(bundle(repo, &revision, None).await?, full);
        local(&["replace", "-d", &revision])?;
        assert!(delta.len() < 1024 && full.len() > 8192);
        local(&["repack", "-ad"])?;
        assert_eq!(bundle(repo, &revision, Some(&base)).await?, delta);
        std::fs::write(repo.join(".gitattributes"), "large export-ignore\n")?;
        std::fs::File::create(repo.join("large"))?.set_len(MAX_SOURCE)?;
        let large = commit()?;
        assert!(archive(repo.to_owned(), &large).await?.len() < 65536);
        assert!(bundle(repo, &large, Some(&revision))
            .await
            .unwrap_err()
            .is::<ArchiveTooLarge>());
        Ok(())
    }

    #[tokio::test]
    async fn only_the_current_chunk_key_receives_data() -> Result<()> {
        let listener = TokioListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let key = "a".repeat(64);
        let client = async {
            for proof in ["b".repeat(64), key.clone()] {
                let mut stream = tokio::net::TcpStream::connect(addr).await?;
                stream.write_all(proof.as_bytes()).await?;
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).await?;
                if proof == key {
                    assert_eq!(bytes, b"snapshot");
                } else {
                    assert!(bytes.is_empty());
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(5), async {
            tokio::try_join!(serve(&listener, &key, b"snapshot", None), client)
        })
        .await??;
        Ok(())
    }
}
