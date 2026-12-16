// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit, writer-scoped push workflows. Only receive-pack receives this
//! hook; imports, internal refs and ordinary Git commands never install it.
use super::*;
use jewel_store::pushes::{self as receipts, Outcome, Pending};
use sha2::{Digest, Sha256};
use std::{env, io::BufRead, sync::OnceLock};
use workflow_dispatch::Target;

static HOOKS: OnceLock<PathBuf> = OnceLock::new();

pub(super) fn install() -> Result<tempfile::TempDir> {
    // /tmp may be noexec. The directory is private, outside every repository,
    // and the script contains no repository, user or configuration strings.
    let dir = tempfile::Builder::new()
        .prefix(".receive-")
        .tempdir_in(data_path().parent().unwrap())?;
    let script = dir.path().join("post-receive");
    std::fs::write(
        &script,
        b"#!/bin/sh\nexec \"$JEWEL_RECEIVER\" __jewel_post_receive\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;
    }
    HOOKS
        .set(std::path::absolute(dir.path())?)
        .map_err(|_| anyhow::anyhow!("duplicate receive hook"))?;
    Ok(dir)
}

pub(super) struct Hook {
    ids: Vec<String>,
    transport: &'static str,
}

impl Hook {
    pub(super) async fn load(
        store: &Store,
        owner: &str,
        name: &str,
        actor: &str,
        transport: &'static str,
    ) -> Result<Option<Self>> {
        let ids = store.push_ids(owner, name, actor).await?;
        Ok((!ids.is_empty()).then_some(Self { ids, transport }))
    }

    pub(super) fn attach(self, git: &mut TokioCommand) -> Result<()> {
        let path = HOOKS.get().context("missing receive hook")?;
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
            .env("JEWEL_RECEIVE_GRANTS", self.ids.join(","))
            .env("JEWEL_RECEIVE_TRANSPORT", self.transport)
            .env("JEWEL_RECEIPT", uuid::Uuid::now_v7().to_string());
        Ok(())
    }
}

pub(super) async fn post_receive() -> Result<()> {
    let db = PathBuf::from(env::var_os("JEWEL_RECEIVE_DB").context("missing receipt database")?);
    let ids = env::var("JEWEL_RECEIVE_GRANTS")?
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let transport = env::var("JEWEL_RECEIVE_TRANSPORT")?;
    let receipt = env::var("JEWEL_RECEIPT")?;
    let mut updates = HashMap::new();
    // Read only the server's successful ref updates, not client proposals.
    for line in std::io::stdin().lock().split(b'\n') {
        let line = line?;
        let Ok(line) = std::str::from_utf8(&line) else {
            continue;
        };
        let mut fields = line.split(' ');
        let (Some(old), Some(new), Some(branch)) = (
            fields.next(),
            fields.next(),
            fields.next().and_then(|r| r.strip_prefix("refs/heads/")),
        ) else {
            continue;
        };
        if fields.next().is_some()
            || old == new
            || new == "0".repeat(40)
            || branch.len() > 255
            || ![old, new]
                .iter()
                .all(|oid| oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        updates.insert(branch.to_owned(), (old.to_owned(), new.to_owned()));
    }
    if !updates.is_empty() {
        receipts::record(&db, &ids, &receipt, &transport, &updates).await?;
    }
    Ok(())
}

#[derive(Deserialize)]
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

pub(super) async fn list(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
) -> Result<Json<serde_json::Value>, Response> {
    if !schedules::authorized(&auth) {
        return Err(store_error(StoreError::Forbidden));
    }
    store.run(&run).await.map_err(store_error)?;
    let grants = store.push_grants(&run).await.map_err(store_error)?;
    let Ok(target) = Target::load(&store, &run).await else {
        return Ok(Json(json!({"items":[],"grants":grants,"unavailable":true})));
    };
    tokio::task::spawn_blocking(move || {
        let mut items = Vec::new();
        for path in &target.files {
            let preview = definition(&target, path).and_then(|def| {
                def.map(|(w, _)| plan(&w, path, &target.branch, &target.revision)).transpose()
            });
            match preview {
                Ok(Some(rows)) => items.push(json!({"path":path,"jobs":rows.len()})),
                Ok(None) => (),
                Err(reason) => items.push(json!({"path":path,"reason":reason})),
            }
        }
        Json(json!({"branch":target.branch,"revision":target.revision,"items":items,"grants":grants}))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(super) async fn start(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(body): Json<RequestBody>,
) -> Result<impl IntoResponse, Response> {
    if !schedules::authorized(&auth) {
        return Err(store_error(StoreError::Forbidden));
    }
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
            &body.branch,
            &body.revision,
            &body.path,
            &digest,
            &body.watch,
        )
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(grant)))
}

pub(super) async fn stop(
    State(store): State<Store>,
    Path((run, id)): Path<(String, String)>,
    auth: server_access::Session,
) -> Result<Json<serde_json::Value>, Response> {
    if !schedules::authorized(&auth) {
        return Err(store_error(StoreError::Forbidden));
    }
    store.stop_push(&run, &id).await.map_err(store_error)?;
    Ok(Json(json!({"stopped":true})))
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
        let paths = jewel_git::merge_paths(&target.repo, base, &event.new_oid)
            .map_err(|_| Outcome::Unavailable)?;
        if !triggers.matches("push", &paths) {
            return Err(Outcome::Filtered);
        }
    }
    plan(&workflow, &event.path, &event.watch, &event.new_oid).map_err(|_| Outcome::Changed)
}

async fn tick(store: &Store, event: Pending) -> Result<()> {
    let Ok(target) = Target::load(store, &event.run_id).await else {
        return Ok(store.finish_push(&event, Outcome::Unavailable).await?);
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
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let events = match store.pending_pushes().await {
            Ok(events) if !events.is_empty() => events,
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
        for event in events {
            if let Err(error) = tick(&store, event).await {
                tracing::warn!(%error,"cannot commit push workflow")
            }
        }
    }
}
