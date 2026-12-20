// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit, writer-scoped push workflows. Only receive-pack receives this
//! hook; imports, internal refs and ordinary Git commands never install it.
use super::*;
use jewel_store::pushes::{self as receipts, Grant, Outcome, Pending, Phase, Reservation};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{BufRead, Read},
    sync::OnceLock,
};
use workflow_dispatch::{Target, WorkflowCandidate as PushCandidate, WorkflowStopped};

static HOOKS: OnceLock<PathBuf> = OnceLock::new();

pub(super) fn install() -> Result<tempfile::TempDir> {
    // /tmp may be noexec. The directory is private, outside every repository,
    // and the script contains no repository, user or configuration strings.
    let dir = tempfile::Builder::new()
        .prefix(".receive-")
        .tempdir_in(data_path().parent().unwrap())?;
    fs::create_dir(dir.path().join("capacity-only"))?;
    fs::create_dir(dir.path().join("agent"))?;
    for (name, phase) in [
        ("pre-receive", "capacity"),
        ("reference-transaction", "$1"),
        ("post-receive", "post"),
    ] {
        let script = dir.path().join(name);
        fs::write(
            &script,
            format!("#!/bin/sh\nexec \"$JEWEL_RECEIVER\" __jewel_receive \"{phase}\"\n"),
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        }
    }
    for name in ["pre-receive", "reference-transaction", "post-receive"] {
        fs::copy(
            dir.path().join(name),
            dir.path().join("capacity-only").join(name),
        )?;
        fs::copy(dir.path().join(name), dir.path().join("agent").join(name))?;
    }
    HOOKS
        .set(std::path::absolute(dir.path())?)
        .map_err(|_| anyhow::anyhow!("duplicate receive hook"))?;
    Ok(dir)
}

pub(super) struct Hook {
    path_pin: String,
    receipt: uuid::Uuid,
    store: Store,
    ids: Vec<String>,
    watches: Vec<String>,
    webhooks: Vec<String>,
    transport: &'static str,
}

impl Hook {
    pub(super) async fn load(
        store: &Store,
        owner: &str,
        name: &str,
        actor: &str,
        transport: &'static str,
    ) -> Result<Self> {
        let (ids, watches) = if matches!(transport, "http" | "ssh") {
            store
                .push_watches(owner, name, actor)
                .await?
                .into_iter()
                .unzip()
        } else {
            (vec![], vec![])
        };
        let webhooks = store.push_webhooks(owner, name).await?;
        Ok(Self {
            path_pin: store.receive_pin(owner, name).await?,
            receipt: uuid::Uuid::now_v7(),
            store: store.clone(),
            ids,
            watches,
            webhooks,
            transport,
        })
    }

    // A rejected receive may never invoke post-receive. Retire its reservation
    // after Git exits; the expiry sweep covers transport aborts and crashes.
    pub(super) async fn finished(grant: Option<Self>) {
        if let Some(grant) = grant.filter(|g| !g.webhooks.is_empty()) {
            if grant
                .store
                .end_webhook_receive(grant.receipt)
                .await
                .is_err()
            {
                tracing::warn!("cannot release webhook receive reservation");
            }
        }
    }

    pub(super) async fn attach(
        git: &mut TokioCommand,
        repo: &FsPath,
        grant: Option<&Self>,
    ) -> Result<()> {
        // Never silently bypass an administrator's policy by overriding the
        // repository's hooksPath. Jewel manages the receive hooks exclusively.
        let hooks = TokioCommand::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "--path-format=absolute", "--git-path", "hooks"])
            .kill_on_drop(true)
            .output()
            .await?;
        anyhow::ensure!(hooks.status.success());
        let original =
            FsPath::new(std::str::from_utf8(&hooks.stdout)?.trim_end_matches(['\r', '\n']));
        for hook in [
            "pre-receive",
            "update",
            "proc-receive",
            "reference-transaction",
            "post-receive",
            "post-update",
            "push-to-checkout",
        ] {
            anyhow::ensure!(
                !original.join(hook).try_exists()?,
                "conflicting receive hook"
            );
        }
        let mut path = HOOKS.get().context("missing receive hook")?.clone();
        let agent = grant.as_ref().is_some_and(|g| g.transport == "agent");
        if agent {
            path.push("agent");
        } else if grant.as_ref().is_none_or(|g| g.ids.is_empty()) {
            path.push("capacity-only");
        }
        // Git silently ignores a hook without execute access, including on
        // a noexec mount. Reject the push before Git accepts any objects.
        let required = if grant
            .as_ref()
            .is_none_or(|g| g.ids.is_empty() && g.webhooks.is_empty())
        {
            &["pre-receive", "reference-transaction"][..]
        } else {
            &["pre-receive", "reference-transaction", "post-receive"][..]
        };
        for name in required {
            let hook = path.join(name);
            anyhow::ensure!(
                fs::symlink_metadata(&hook)?.is_file(),
                "missing receive hook"
            );
            #[cfg(unix)]
            rustix::fs::access(&hook, rustix::fs::Access::EXEC_OK)?;
        }
        let exe = env::current_exe()?;
        #[cfg(windows)]
        let exe = exe.to_string_lossy().replace('\\', "/");
        git.arg("-c")
            .arg(format!(
                "core.hooksPath={}",
                path.to_str().context("invalid hook directory")?
            ))
            .env("JEWEL_RECEIVER", exe)
            .env("JEWEL_RECEIVE_DB", std::path::absolute(data_path())?)
            .env(
                "JEWEL_RECEIVE_RESERVE",
                (config::get().data.reserve_mib << 20).to_string(),
            )
            .env_remove("JEWEL_RECEIVE_TOKEN_PIN")
            .env_remove("JEWEL_RECEIVE_PATH_PIN")
            .env_remove("JEWEL_RECEIVE_WEBHOOKS")
            .env_remove("JEWEL_RECEIVE_WATCHES")
            .env("JEWEL_RECEIVE_TRANSPORT", "static")
            .env_remove("JEWEL_RECEIVE_GRANTS");
        if let Some(grant) = grant {
            git.env("JEWEL_RECEIVE_PATH_PIN", &grant.path_pin);
            if !grant.webhooks.is_empty() {
                git.env(
                    "JEWEL_RECEIVE_WEBHOOKS",
                    serde_json::to_string(&grant.webhooks)?,
                );
            }
            git.env("JEWEL_RECEIVE_GRANTS", grant.ids.join(","))
                .env(
                    "JEWEL_RECEIVE_WATCHES",
                    serde_json::to_string(&grant.watches)?,
                )
                .env("JEWEL_RECEIVE_TRANSPORT", grant.transport)
                .env("JEWEL_RECEIPT", grant.receipt.to_string());
        }
        Ok(())
    }
}

// A reflog entry can precede the actual ref rename. Instead pin the *file*
// Git prepared. Even another writer pushing the same OID cannot reproduce its
// identity. Keep this outside refs/ so it is never advertised by Git.
fn proof(repo: &FsPath, receipt: uuid::Uuid, branch: &str) -> PathBuf {
    repo.join("jewel-push-proofs")
        .join(format!("{receipt}-{}", hex::encode(Sha256::digest(branch))))
}

fn remove_proof(path: &FsPath) {
    for file in [path.to_owned(), path.with_extension("ok")] {
        if let Err(error) = fs::remove_file(file) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error,"cannot remove push proof");
            }
        }
    }
}

// Check the entire requested update set before quarantine is released, then
// check the actual locked refs as well. A symbolic ref may resolve elsewhere.
fn agent_refs(input: impl Read, prefix: &str, requested: bool) -> Result<String> {
    const LIMIT: u64 = 32 * 512;
    let mut bytes = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= LIMIT as usize && bytes.ends_with(b"\n"));
    let head = git_ssh::default_ref(&env::current_dir()?)?;
    let default = head
        .strip_prefix("refs/heads/")
        .context("missing default branch")?;
    let updates = String::from_utf8(bytes)?;
    for (index, line) in updates.split_terminator('\n').enumerate() {
        let mut fields = line.split(' ');
        for _ in 0..2 {
            let oid = fields.next().context("missing object")?;
            anyhow::ensure!(oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        let reference = fields.next().context("missing reference")?;
        anyhow::ensure!(index < 32 && fields.next().is_none() && reference.len() <= 255);
        jewel_git::validate_push_ref(reference, true, &["main", default])?;
        let branch = reference
            .strip_prefix("refs/heads/")
            .context("invalid branch")?;
        anyhow::ensure!(branch.starts_with(prefix) && !branch.eq_ignore_ascii_case(default));
        if requested {
            let status = std::process::Command::new("git")
                .args(["symbolic-ref", "-q", "--no-recurse", reference])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            anyhow::ensure!(status.code() == Some(1));
        }
    }
    Ok(updates)
}

async fn check_writer(db: &FsPath, transport: &str) -> Result<()> {
    if transport == "static" {
        return Ok(());
    }
    anyhow::ensure!(matches!(transport, "http" | "ssh"));
    let raw = env::var("JEWEL_RECEIVE_TOKEN_PIN")?;
    let grant: jewel_store::GitGrant = serde_json::from_str(&raw)?;
    anyhow::ensure!(
        grant.agent_prefix.is_none() && grant.check_receive(db).await?,
        "Git access revoked"
    );
    Ok(())
}

fn collect_updates(
    input: impl BufRead,
    watches: &std::collections::HashSet<String>,
    published: &mut jewel_store::webhooks::PushBatch,
    collect_hooks: bool,
) -> Result<HashMap<String, (String, String)>> {
    let mut updates = HashMap::new();
    for line in input.split(b'\n') {
        let line = line?;
        let Ok(line) = std::str::from_utf8(&line) else {
            continue;
        };
        let mut fields = line.split(' ');
        let (Some(old), Some(new), Some(reference)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if fields.next().is_some()
            || old == new
            || reference.len() > 512
            || ![old, new]
                .iter()
                .all(|oid| oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        let branch = reference.strip_prefix("refs/heads/");
        if collect_hooks && (branch.is_some() || reference.starts_with("refs/tags/")) {
            published.add(reference, old, new);
        }
        if let Some(watch) =
            branch.filter(|s| watches.contains(*s) && !new.bytes().all(|b| b == b'0'))
        {
            updates.insert(watch.to_owned(), (old.to_owned(), new.to_owned()));
        }
    }
    Ok(updates)
}

pub(super) async fn receive() -> Result<()> {
    let phase_name = env::args().nth(2).context("missing phase")?;
    // Check even static writers and unobserved refs. At prepared, the actual
    // affected refs are locked: switching to one of them can no longer race us.
    if matches!(phase_name.as_str(), "capacity" | "prepared") {
        let repo = env::current_dir()?;
        let db = PathBuf::from(env::var_os("JEWEL_RECEIVE_DB").context("missing database")?);
        let owner = repo
            .parent()
            .and_then(FsPath::file_name)
            .and_then(|s| s.to_str())
            .context("missing owner")?;
        let name = repo
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".git"))
            .context("missing name")?;
        anyhow::ensure!(
            git_ssh::default_ref(&repo)? == env::var("JEWEL_RECEIVE_HEAD")?
                && Store::check_receive_pin(&db, owner, name, &env::var("JEWEL_RECEIVE_PATH_PIN")?)
                    .await?
        );
    }
    let transport = env::var("JEWEL_RECEIVE_TRANSPORT").unwrap_or_default();
    let agent = transport == "agent";
    let workflows = env::var_os("JEWEL_RECEIVE_GRANTS").is_some_and(|v| !v.is_empty());
    let hooks = if matches!(phase_name.as_str(), "capacity" | "committed" | "post") {
        env::var("JEWEL_RECEIVE_WEBHOOKS").ok()
    } else {
        None
    };
    if !workflows
        && hooks.is_none()
        && matches!(
            phase_name.as_str(),
            "aborted" | "committed" | "preparing" | "post"
        )
    {
        std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink())?;
        return Ok(());
    }
    let phase = match phase_name.as_str() {
        // At this point Git has finished unpacking into quarantine and has
        // not published any objects or changed any refs. Let Git unwind a
        // rejection itself, including cleanup of the quarantine directory.
        "capacity" | "prepared" if !workflows || phase_name == "capacity" => {
            let db = PathBuf::from(env::var_os("JEWEL_RECEIVE_DB").context("missing database")?);
            let mut requested = jewel_store::webhooks::PushBatch::default();
            if agent {
                let grant: jewel_store::GitGrant =
                    serde_json::from_str(&env::var("JEWEL_RECEIVE_TOKEN_PIN")?)?;
                let prefix = grant.agent_prefix.as_deref().context("missing prefix")?;
                let updates =
                    agent_refs(std::io::stdin().lock(), prefix, phase_name == "capacity")?;
                if phase_name == "prepared" {
                    let receipt = uuid::Uuid::parse_str(&env::var("JEWEL_RECEIPT")?)?;
                    grant.prepare_agent_push(&db, receipt, &updates).await?;
                    return Ok(());
                }
                anyhow::ensure!(
                    grant.check_receive(&db).await?,
                    "Git token no longer authorized"
                );
                if hooks.is_some() {
                    collect_updates(
                        updates.as_bytes(),
                        &Default::default(),
                        &mut requested,
                        true,
                    )?;
                }
            } else {
                if hooks.is_some() {
                    collect_updates(
                        std::io::stdin().lock(),
                        &Default::default(),
                        &mut requested,
                        true,
                    )?;
                } else {
                    std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink())?;
                }
                check_writer(&db, &transport).await?;
                if phase_name == "prepared" {
                    return Ok(());
                }
            }
            let reserve = env::var("JEWEL_RECEIVE_RESERVE")?.parse()?;
            let root = db.parent().context("missing data root")?;
            if data_disk::push_space(root, &env::current_dir()?, reserve).is_none() {
                eprintln!("Jewel: insufficient storage for push");
                anyhow::bail!("insufficient storage");
            }
            if hooks.is_some() {
                let receipt = uuid::Uuid::parse_str(&env::var("JEWEL_RECEIPT")?)?;
                requested.reserve(&db, receipt).await?;
            }
            return Ok(());
        }
        // Git >= 2.54 also invokes us before it locks or resolves refs. Drain
        // the entire pipe, but reserve only at the subsequent locked phase.
        "preparing" => {
            std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink())?;
            return Ok(());
        }
        "prepared" => Phase::Prepared,
        "committed" | "post" => Phase::Committed,
        "aborted" => Phase::Aborted,
        _ => anyhow::bail!("unknown reference transaction phase"),
    };
    let db = PathBuf::from(env::var_os("JEWEL_RECEIVE_DB").context("missing receipt database")?);
    let ids = env::var("JEWEL_RECEIVE_GRANTS")
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let receipt = uuid::Uuid::parse_str(&env::var("JEWEL_RECEIPT")?)?;
    let repo = env::current_dir()?;
    let watches: std::collections::HashSet<String> = if workflows {
        serde_json::from_str(&env::var("JEWEL_RECEIVE_WATCHES")?)?
    } else {
        Default::default()
    };
    let mut published = jewel_store::webhooks::PushBatch::default();
    let updates = collect_updates(
        std::io::stdin().lock(),
        &watches,
        &mut published,
        hooks.is_some(),
    )?;
    if let Some(hooks) = hooks {
        if published
            .confirm(&db, &hooks, receipt, phase_name == "post")
            .await
            .is_err()
        {
            eprintln!("Jewel: Git accepted the push but could not queue webhook notifications");
        }
    }
    // Even deletions, tags and unwatched branches require a live writer.
    if phase == Phase::Prepared {
        check_writer(&db, &transport).await?;
    }
    if updates.is_empty() {
        return Ok(());
    }
    if phase == Phase::Committed {
        // Preserve Git's positive acknowledgement if SQLite is temporarily
        // unavailable and the next receive replaces the ref before recovery.
        for watch in updates.keys() {
            let path = proof(&repo, receipt, watch);
            let _ = fs::rename(&path, path.with_extension("ok"));
        }
    }
    let watches =
        receipts::record(&db, &ids, &receipt.to_string(), &transport, &updates, phase).await?;
    if phase == Phase::Prepared {
        for watch in watches {
            jewel_git::validate_branch(&watch)?;
            let lock = repo.join(format!("refs/heads/{watch}.lock"));
            let marker = proof(&repo, receipt, &watch);
            fs::create_dir_all(marker.parent().unwrap())?;
            anyhow::ensure!(fs::read(&lock)? == format!("{}\n", updates[&watch].1).as_bytes());
            fs::hard_link(lock, marker)?;
        }
    } else {
        for watch in updates.keys() {
            remove_proof(&proof(&repo, receipt, watch));
        }
    }
    Ok(())
}

fn proven(repo: &FsPath, path: &FsPath, event: &Reservation) -> bool {
    if jewel_git::validate_branch(&event.watch).is_err() {
        return false;
    }
    let expected = format!("{}\n", event.new_oid);
    let matches = |file: &FsPath| fs::read(file).is_ok_and(|bytes| bytes == expected.as_bytes());
    let head = repo.join("refs/heads").join(&event.watch);
    matches(&path.with_extension("ok"))
        || (matches(path) && same_file::is_same_file(path, head).unwrap_or(false))
}

async fn reconcile(store: &Store, event: Reservation) -> Result<()> {
    let repo = browse_repository_path(&event.owner, &event.name).ok();
    let marker = repo.as_ref().and_then(|repo| {
        Some((
            repo,
            proof(
                repo,
                uuid::Uuid::parse_str(&event.receipt).ok()?,
                &event.watch,
            ),
        ))
    });
    let success = marker
        .as_ref()
        .is_some_and(|(repo, path)| proven(repo, path, &event));
    if store.reconcile_push(&event, success).await? {
        if success {
            tracing::info!(receipt=%event.receipt,"recovered interrupted push receipt");
        } else {
            tracing::warn!(receipt=%event.receipt,"push could not be confirmed; skipped workflow");
        }
        if let Some((_, path)) = marker {
            if !store
                .push_proof_needed(&event.receipt, &event.watch)
                .await?
            {
                remove_proof(&path);
            }
        }
    }
    Ok(())
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = PushGrantRequest)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestBody {
    branch: String,
    revision: String,
    path: String,
    watch: String,
}

fn definition(
    target: &Target,
    path: &str,
) -> Result<Option<(jewel_actions::Workflow, String)>, String> {
    let (workflow, text) = target.definition(path)?;
    if !workflow
        .triggers
        .as_ref()
        .is_some_and(|t| t.contains("push"))
    {
        return Ok(None);
    }
    Ok(Some((workflow, hex::encode(Sha256::digest(text)))))
}

fn plan(
    workflow: &jewel_actions::Workflow,
    path: &str,
    branch: &str,
    oid: &str,
) -> Result<Vec<WorkflowRow>, String> {
    let batch = uuid::Uuid::now_v7().to_string();
    workflow_rows(workflow, path, &[], Some((&batch, branch, oid)))
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum PushPreview {
    Available {
        branch: String,
        revision: String,
        items: Vec<PushCandidate>,
        grants: Vec<Grant>,
    },
    Unavailable {
        unavailable: bool,
        items: Vec<PushCandidate>,
        grants: Vec<Grant>,
    },
}

/// Preview push workflows and list outstanding deliveries for this Run.
#[utoipa::path(get, path = "/api/v1/runs/{id}/pushes", operation_id = "list_push_grants", tag = "Workflows",
    responses((status = 200, body = PushPreview), (status = 404, description = "Unknown Run")))]
pub(super) async fn list(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let found = Target::discover(&store, &run, |target, path| {
        let preview = definition(target, path).and_then(|def| {
            def.map(|(w, _)| plan(&w, path, &target.branch, &target.revision))
                .transpose()
        });
        match preview {
            Ok(Some(rows)) => Some(PushCandidate::Ready {
                path: path.into(),
                jobs: rows.len(),
            }),
            Ok(None) => None,
            Err(reason) => Some(PushCandidate::Invalid {
                path: path.into(),
                reason,
            }),
        }
    })
    .await?;
    let grants = store
        .push_grants(&run, session)
        .await
        .map_err(store_error)?;
    let preview = match found {
        Some((target, items)) => PushPreview::Available {
            branch: target.branch,
            revision: target.revision,
            items,
            grants,
        },
        None => PushPreview::Unavailable {
            unavailable: true,
            items: vec![],
            grants,
        },
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(preview)))
}

/// Authorize the current administrator's pushes to one feature branch.
#[utoipa::path(post, path = "/api/v1/runs/{id}/pushes", operation_id = "enable_push_grant", tag = "Workflows",
    request_body = RequestBody, responses((status = 201, body = Grant),
        (status = 400, description = "Invalid workflow, event or watched branch"), (status = 404, description = "Run, branch or file missing"),
        (status = 409, description = "Stale revision, duplicate or grant limit"), (status = 413, description = "Request or workflow limit exceeded"),
        (status = 422, description = "Invalid fields or Git read failed")))]
pub(super) async fn start(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(body): Json<RequestBody>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let target = Target::load(&store, &run).await?;
    if target.branch != body.branch || target.revision != body.revision {
        return Err(git_edit_error(GitError::CasRejected));
    }
    if !target.files.contains(&body.path) {
        return Err(store_error(StoreError::NotFound));
    }
    let watch = &body.watch;
    if watch.len() > 255
        || watch.starts_with('-')
        || watch == "main"
        || watch == &target.branch
        || jewel_git::validate_branch(watch).is_err()
    {
        return Err(store_error(StoreError::InvalidValue(
            "invalid push branch".into(),
        )));
    }
    let (body, digest) = tokio::task::spawn_blocking(move || {
        let invalid = |e| store_error(StoreError::InvalidValue(e));
        let (workflow, digest) = definition(&target, &body.path)
            .map_err(invalid)?
            .ok_or_else(|| invalid("event_mismatch".into()))?;
        plan(&workflow, &body.path, &body.watch, &target.revision).map_err(invalid)?;
        if branch_head(&target.repo, &target.branch).map_err(git_edit_error)? != target.revision {
            return Err(git_edit_error(GitError::CasRejected));
        }
        Ok((body, digest))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())??;
    let grant = store
        .enable_push(
            &run,
            session,
            jewel_store::WorkflowPin {
                branch: &body.branch,
                revision: &body.revision,
                path: &body.path,
                digest: &digest,
            },
            &body.watch,
        )
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(grant)))
}

/// Stop one push grant by its immutable ID.
#[utoipa::path(post, path = "/api/v1/runs/{id}/pushes/{grant}/stop", operation_id = "stop_push_grant", tag = "Workflows",
    responses((status = 200, body = WorkflowStopped), (status = 404, description = "Unknown grant for this Run")))]
pub(super) async fn stop(
    State(store): State<Store>,
    Path((run, id)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Json<WorkflowStopped>, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .stop_push(&run, session, &id)
        .await
        .map_err(store_error)?;
    Ok(Json(WorkflowStopped { stopped: true }))
}

fn prepare(target: Target, event: &Pending) -> Result<Vec<WorkflowRow>, Outcome<'static>> {
    if event.branch != target.branch || !target.files.contains(&event.path) {
        return Err(Outcome::Changed);
    }
    // A failed read is not evidence of a changed definition. Only pause
    // permanently after comparing the trusted bytes or validating the plan.
    let text = read_blob(&target.repo, &target.revision, &event.path, 256 * 1024)
        .map_err(|_| Outcome::Unavailable)?;
    if hex::encode(Sha256::digest(&text)) != event.digest {
        return Err(Outcome::Changed);
    }
    let workflow = parse_workflow(&text).map_err(|_| Outcome::Changed)?;
    let triggers = workflow
        .triggers
        .as_ref()
        .filter(|t| t.contains("push"))
        .ok_or(Outcome::Changed)?;
    if !triggers.matches("push", &[]) {
        // A new branch has no before commit: compare against the empty Git tree.
        let base = if event.old_oid == "0".repeat(40) {
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        } else {
            &event.old_oid
        };
        let paths =
            jewel_git::merge_paths(&target.repo, base, &event.new_oid).map_err(|e| match e {
                GitError::ChangedPathLimit => Outcome::LimitExceeded,
                _ => Outcome::Unavailable,
            })?;
        if !triggers.matches("push", &paths) {
            return Err(Outcome::Filtered);
        }
    }
    plan(&workflow, &event.path, &event.watch, &event.new_oid).map_err(|_| Outcome::Changed)
}

async fn tick(store: &Store, event: Pending) -> Result<()> {
    let target = match Target::load(store, &event.run_id).await {
        Ok(target) => target,
        Err(response) if response.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Ok(store.finish_push(&event, Outcome::LimitExceeded).await?);
        }
        Err(_) => return Ok(store.finish_push(&event, Outcome::Unavailable).await?),
    };
    let (graph, event) =
        tokio::task::spawn_blocking(move || (prepare(target, &event), event)).await?;
    match graph {
        Ok(rows) => {
            let jobs = WorkflowBatch::inputs(&event.run_id, &event.path, &rows, "presubmit", None);
            store.finish_push(&event, Outcome::Queue(&jobs)).await?;
        }
        Err(reason) => store.finish_push(&event, reason).await?,
    }
    Ok(())
}

pub(super) async fn scheduler(store: Store) {
    let holder = uuid::Uuid::now_v7().to_string();
    let mut prune = std::time::Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if prune.elapsed() >= Duration::from_secs(60) {
            if let Err(error) = store.prune_push_receipts().await {
                tracing::warn!(%error,"cannot prune push receipts");
            }
            prune = std::time::Instant::now();
        }
        let reservations = match store.push_reservations().await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error,"cannot read push reservations");
                Vec::new()
            }
        };
        let events = match store.pending_pushes().await {
            Ok(events) if !events.is_empty() || !reservations.is_empty() => events,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(%error,"cannot read push receipts");
                continue;
            }
        };
        if !store
            .acquire_scheduler_lease("pushes", &holder, 30)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        for event in reservations {
            if let Err(error) = reconcile(&store, event).await {
                tracing::warn!(%error,"cannot reconcile push receipt");
            }
        }
        for event in events {
            if let Err(error) = tick(&store, event).await {
                tracing::warn!(%error,"cannot commit push workflow")
            }
        }
    }
}
