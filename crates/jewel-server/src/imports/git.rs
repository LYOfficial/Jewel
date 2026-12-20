// SPDX-License-Identifier: GPL-3.0-or-later
//! Bare fetch with explicit refspecs. No remote/config credential, checkout,
//! submodule, provider hook or internal ref is installed in a live repository.
use super::*;
use jewel_store::imports::Discussion;
use std::collections::BTreeMap;
use tokio::io::AsyncReadExt;

pub(crate) fn askpass(value: String) -> Result<()> {
    let prompt = std::env::args().nth(1).context("prompt")?;
    if prompt.starts_with("Username") {
        println!("oauth2")
    } else if prompt.starts_with("Password") {
        println!("{value}")
    } else {
        bail!("unexpected Git prompt")
    }
    Ok(())
}

fn size(path: &FsPath, live: bool) -> Result<u64> {
    let mut bytes = 0u64;
    let mut pending = vec![path.to_owned()];
    while let Some(dir) = pending.pop() {
        // Git renames loose objects, packs and lockfiles while fetching. Only
        // tolerate disappearing entries during sampling, never at completion.
        let entries = match fs::read_dir(dir) {
            Err(e) if live && e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for entry in entries {
            let entry = entry?;
            let meta = match entry.metadata() {
                Err(e) if live && e.kind() == std::io::ErrorKind::NotFound => continue,
                result => result?,
            };
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                ensure!(meta.is_file());
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    Ok(bytes)
}
async fn git(
    path: &FsPath,
    access: Option<(&Forge, &mut budget::Charge<'_>)>,
    args: &[&str],
) -> Result<String> {
    let mut cmd = TokioCommand::new("git");
    cmd.current_dir(path).env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "COMSPEC",
        "PATHEXT",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd.env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "-c",
            "protocol.file.allow=never",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "transfer.fsckObjects=true",
            "-c",
            "http.followRedirects=false",
            "-c",
            "credential.helper=",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "http.userAgent=Jewel/0.1",
            "-c",
            "gc.auto=0",
        ]);
    if let Some((forge, _)) = &access {
        let exe = std::env::current_exe()?
            .to_string_lossy()
            .replace('\\', "/");
        cmd.env("GIT_ASKPASS", exe)
            .env("JEWEL_IMPORT_ASKPASS", forge.credential(false).await?);
        if let Some((proxy, ca)) = oauth::transport()? {
            cmd.arg("-c")
                .arg(format!("http.proxy={proxy}"))
                .env("GIT_SSL_CAINFO", ca);
            #[cfg(windows)]
            cmd.args(["-c", "http.sslBackend=openssl"]);
        }
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if access.is_some() {
        require_space(0)?;
    }
    let (mut child, _group) = jewel_node::CommandGroup::spawn(&mut cmd)?;
    let mut out = child
        .stdout
        .take()
        .context("stdout")?
        .take(32 * 1024 * 1024);
    let read = async {
        let mut bytes = vec![];
        let n = out.read_to_end(&mut bytes).await?;
        ensure!(n < 32 * 1024 * 1024);
        ensure!(child.wait().await?.success());
        Ok::<String, anyhow::Error>(String::from_utf8(bytes)?)
    };
    let Some((_, charge)) = access else {
        return read.await;
    };
    let mut read = std::pin::pin!(read);
    loop {
        tokio::select! {
            done = &mut read => {
                check_size(path, charge, false).await?;
                return done;
            }
            _ = sleep(Duration::from_millis(250)) => { check_size(path, charge, true).await?; }
        }
    }
}
async fn check_size(path: &FsPath, charge: &mut budget::Charge<'_>, live: bool) -> Result<u64> {
    require_space(0)?;
    let path = path.to_owned();
    let bytes = tokio::task::spawn_blocking(move || size(&path, live)).await??;
    charge.sample(bytes)?;
    Ok(bytes)
}
fn refs(lines: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for line in lines.lines() {
        let (oid, name) = line.split_once('\t').context("ref")?;
        ensure!(name.starts_with("refs/heads/") || name.starts_with("refs/tags/"));
        ensure!(oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()));
        ensure!(map.insert(name.to_owned(), oid.to_owned()).is_none());
    }
    Ok(map)
}

pub(super) async fn transfer(
    forge: &Forge,
    plan: &Plan,
    history: &[Discussion],
    repo: &FsPath,
    charge: &mut budget::Charge<'_>,
) -> Result<(Value, BTreeMap<String, u64>)> {
    validate_import_source(forge.provider, &plan.source)?;
    let url = format!("{}.git", plan.source);
    fs::create_dir_all(repo)?;
    git(repo, None, &["init", "--bare", "--template="]).await?;
    let remote = refs(
        &git(
            repo,
            Some((forge, charge)),
            &["ls-remote", "--refs", &url, "refs/heads/*", "refs/tags/*"],
        )
        .await?,
    )?;
    let branch = format!("refs/heads/{}", plan.branch);
    ensure!(remote.contains_key(&branch));
    git(
        repo,
        Some((forge, charge)),
        &[
            "fetch",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--no-tags",
            &url,
            "+refs/heads/*:refs/heads/*",
            "+refs/tags/*:refs/tags/*",
        ],
    )
    .await?;
    let local = refs(
        &git(
            repo,
            None,
            &[
                "for-each-ref",
                "--format=%(objectname)%09%(refname)",
                "refs/heads",
                "refs/tags",
            ],
        )
        .await?,
    )?;
    ensure!(local == remote);
    git(repo, None, &["symbolic-ref", "HEAD", &branch]).await?;
    let count = git(repo, None, &["rev-list", "--count", "--branches", "--tags"])
        .await?
        .trim()
        .parse::<u64>()?;
    let mut authors = BTreeMap::new();
    for email in git(repo, None, &["log", "--format=%ae", "HEAD"])
        .await?
        .lines()
    {
        *authors.entry(email.to_ascii_lowercase()).or_default() += 1u64;
    }
    let mut pulls = 0;
    let mut comments = 0;
    for d in history {
        comments += d.notes.len();
        let Some((head, _)) = &d.branches else {
            continue;
        };
        pulls += 1;
        if let Some(sha) = d.record.detail["sha"].as_str() {
            ensure!(sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()));
            if local.get(&format!("refs/heads/{head}")).map(String::as_str) == Some(sha) {
                continue;
            }
            let reference = format!("refs/jewel/import/pr/{}/head", d.record.number);
            if git(
                repo,
                None,
                &["cat-file", "-e", &format!("{sha}^{{commit}}")],
            )
            .await
            .is_err()
            {
                git(
                    repo,
                    Some((forge, charge)),
                    &[
                        "fetch",
                        "--no-write-fetch-head",
                        "--no-recurse-submodules",
                        "--no-tags",
                        &url,
                        sha,
                    ],
                )
                .await?;
            }
            git(repo, None, &["update-ref", &reference, sha]).await?;
        }
    }
    git(repo, None, &["fsck", "--connectivity-only"]).await?;
    let bytes = check_size(repo, charge, false).await?;
    let lfs = git(repo, None, &["ls-tree", "-r", "--name-only", "HEAD"])
        .await?
        .lines()
        .any(|name| name == ".gitattributes" || name.ends_with("/.gitattributes"));
    let lfs = lfs
        && !git(
            repo,
            None,
            &[
                "grep",
                "-l",
                "-F",
                "filter=lfs",
                "HEAD",
                "--",
                ".gitattributes",
                "*/.gitattributes",
            ],
        )
        .await
        .unwrap_or_default()
        .is_empty();
    Ok((
        json!({"refs":local.len(),"commits":count,"bytes":bytes,"lfs":lfs,"branch":plan.branch,"history":plan.history,"pulls":pulls,"issues":history.len()-pulls,"comments":comments,"missing":if forge.provider==ExternalProvider::Gitee {vec!["Gitee 独立审阅状态"]}else{vec![]}}),
        authors,
    ))
}
