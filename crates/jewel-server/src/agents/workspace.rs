// SPDX-License-Identifier: GPL-3.0-or-later
//! All worker operations stay on the original task. HTTP handlers receive no
//! shell, SSH handle, absolute path or capability that survives a restart.
use super::*;
use sha2::{Digest, Sha256};
use std::sync::{Mutex, OnceLock};
use tokio::sync::oneshot;

struct Handle {
    base: String,
    attempt: String,
    tx: mpsc::Sender<Operation>,
}

fn sessions() -> &'static Mutex<HashMap<String, Handle>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Handle>>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

struct Registration(String);
impl Drop for Registration {
    fn drop(&mut self) {
        sessions().lock().unwrap().remove(&self.0);
    }
}

pub(in crate::agents) async fn hold(
    worker: &mut Worker,
    store: &Store,
    claim: &AgentClaim,
    session: &str,
    base: &str,
    secrets: &[String],
) -> Result<()> {
    let Some(lease) = store.retain_workspace(claim).await? else {
        return Ok(());
    };
    let attached: Value = worker
        .rpc(
            "workspace.attach",
            json!({"session_id":session,"takeover_id":lease}),
        )
        .await?;
    ensure!(
        attached["takeover_id"] == lease,
        "worker did not confirm handoff"
    );
    let (tx, mut rx) = mpsc::channel(4);
    let _registration = Registration(lease.clone());
    sessions().lock().unwrap().insert(
        lease.clone(),
        Handle {
            base: base.into(),
            attempt: claim.attempt.clone(),
            tx,
        },
    );
    store.workspace_event(claim,&lease,None,&json!({"kind":"workspace.ready","takeover_id":lease,"attempt":claim.attempt,"base":base})).await?;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ticks = 0;
    loop {
        tokio::select! {
            biased;
            _ = tick.tick() => {
                if store.retain_workspace(claim).await?.as_ref() != Some(&lease) { break; }
                ticks += 1;
                if ticks == 10 {
                    ticks = 0;
                    timeout(Duration::from_secs(5), worker.rpc::<Value>("node.health",json!({}))).await??;
                }
            }
            Some(op) = rx.recv() => {
                if op.reply.is_closed() { continue; }
                let active = store.workspace_attempt(&claim.run_id,&lease,&op.actor).await?;
                if active.as_ref() != Some(&claim.attempt) { break; }
                if let Input::Commit(input) = &op.input {
                    let response = jewel_store::with_request_actor(op.actor.clone(),
                        commit_and_return(worker,store,claim,&op,input,base,secrets)).await?;
                    let returned=response.status().is_success();
                    let _=op.reply.send(response);
                    if returned {break;}
                    continue;
                }
                let response = timeout(Duration::from_secs(8), async {
                    match &op.input {
                        Input::File(input)=>access(worker,store,claim,&op.actor,input,base,secrets).await,
                        Input::List(input) if attached["list"]==true=>listing(worker,input,secrets).await,
                        _=>Ok(invalid()),
                    }
                }).await??;
                if store.workspace_attempt(&claim.run_id,&lease,&op.actor).await?.as_ref() != Some(&claim.attempt) { break; }
                let _ = op.reply.send(response);
            }
        }
    }
    Ok(())
}

pub(crate) async fn info(store: &Store, run: &str, lease: &str, actor: &str) -> Option<Value> {
    let attempt = store.workspace_attempt(run, lease, actor).await.ok()??;
    let sessions = sessions().lock().unwrap();
    let handle = sessions.get(lease).filter(|h| h.attempt == attempt)?;
    Some(json!({"attempt":attempt,"takeover_id":lease,"base":handle.base}))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRequest {
    takeover_id: String,
    attempt: String,
    path: String,
    #[serde(default, skip_serializing)]
    compare: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_sha256: Option<String>,
}

struct Operation {
    actor: String,
    holder: String,
    input: Input,
    reply: oneshot::Sender<Response>,
}

enum Input {
    File(FileRequest),
    List(ListRequest),
    Commit(CommitRequest),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListRequest {
    takeover_id: String,
    attempt: String,
    path: String,
}

#[derive(Deserialize)]
struct Directory {
    path: String,
    items: Vec<Entry>,
    truncated: bool,
}

#[derive(Deserialize, Serialize)]
struct Entry {
    name: String,
    directory: bool,
}

async fn listing(worker: &mut Worker, input: &ListRequest, secrets: &[String]) -> Result<Response> {
    if !safe(&input.path, secrets) {
        return Ok(invalid());
    }
    let value: Value = worker.rpc("workspace.list", json!(input)).await?;
    let Ok(mut page) = serde_json::from_value::<Directory>(value) else {
        return Ok(invalid());
    };
    if page.path != input.path || page.items.len() > 2048 {
        return Ok(invalid());
    }
    page.items.retain(|item| {
        let name = &item.name;
        let path = if page.path.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", page.path)
        };
        !name.contains('/')
            && !name.chars().any(char::is_control)
            && allowed_path(&path)
            && safe(&path, secrets)
    });
    page.items.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(json!({"path":page.path,"items":page.items,"truncated":page.truncated})),
    )
        .into_response())
}

pub(crate) async fn list(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(input): Json<ListRequest>,
) -> Response {
    if !input.path.is_empty()
        && (!allowed_path(&input.path) || input.path.chars().any(char::is_control))
    {
        return invalid();
    }
    submit(store, run, auth, Input::List(input)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitRequest {
    takeover_id: String,
    attempt: String,
    base: String,
    files: BTreeMap<String, String>,
    message: String,
    #[serde(default)]
    note: String,
}

fn valid_file(path: &str, sha: &str) -> bool {
    allowed_path(path)
        && !path.chars().any(char::is_control)
        && sha.len() == 64
        && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn commit_and_return(
    worker: &mut Worker,
    store: &Store,
    claim: &AgentClaim,
    op: &Operation,
    input: &CommitRequest,
    base: &str,
    secrets: &[String],
) -> Result<Response> {
    if input.base != base {
        return Ok(changed());
    }
    if !safe(&input.message, secrets) || !safe(&input.note, secrets) {
        return Ok(invalid());
    }
    let mut changes = Vec::new();
    let lease = &input.takeover_id;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    for (path, sha) in &input.files {
        if !safe(path, secrets) {
            return Ok(invalid());
        }
        let read: Value = tokio::time::timeout_at(
            deadline,
            worker.rpc("workspace.file", json!({"takeover_id":lease,"path":path})),
        )
        .await??;
        let Some(text) = read["content"].as_str().filter(|v| safe(v, secrets)) else {
            return Ok(invalid());
        };
        if read["path"] != *path || read["sha256"] != *sha || digest(text) != *sha {
            return Ok(changed());
        }
        changes.push(FileChange {
            path: path.clone(),
            content: Some(text.into()),
            previous_path: None,
        });
    }
    let task = store.task_for_run(&claim.run_id).await?;
    let repo = browse_repository_path(&task.repository_owner, &task.repository_name)
        .map_err(|_| StoreError::NotFound)?;
    if let Err(error) = data_disk::changes(&repo, &changes) {
        return Ok(git_edit_error(error));
    }
    let destination = repo.clone();
    let (parent, holder, message) = (
        base.to_owned(),
        op.holder.clone(),
        input.message.trim().to_owned(),
    );
    let Ok(commit) = tokio::task::spawn_blocking(move || {
        jewel_git::prepare_handoff(&repo, &parent, &holder, &message, &changes)
    })
    .await?
    else {
        return Ok(invalid());
    };
    let summary = commit
        .files
        .iter()
        .map(|f| format!("{} +{} -{}", f.path, f.additions, f.deletions))
        .collect::<Vec<_>>()
        .join("\n");
    if op.reply.is_closed() {
        return Ok(changed());
    }
    let handoff = jewel_store::WorkspaceReturn {
        lease,
        holder: &op.holder,
        note: &input.note,
        base,
        revision: &commit.revision,
        summary: &summary,
    };
    let result = store
        .return_workspace(claim, handoff, |branch, original| {
            data_disk::journal(&destination)?;
            commit
                .pin_checked(lease, branch, original, data_disk::publish)
                .map_err(|error| match error {
                    GitError::StorageFull => StoreError::GitStorageFull,
                    _ => StoreError::Conflict,
                })
        })
        .await;
    Ok(match result {
        Ok(takeover) => (
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(json!({"takeover":takeover,"files":commit.files})),
        )
            .into_response(),
        Err(StoreError::Conflict) => changed(),
        Err(e) => store_error(e),
    })
}

fn invalid() -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error":"workspace_file_unavailable"})),
    )
        .into_response()
}

fn changed() -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"error":"workspace_changed"})),
    )
        .into_response()
}

fn digest(content: &str) -> String {
    hex::encode(Sha256::digest(content.as_bytes()))
}

fn safe(content: &str, secrets: &[String]) -> bool {
    content.len() <= 128 * 1024
        && !content.contains('\0')
        && !jewel_agent_bridge::sensitive(content, secrets)
}

async fn access(
    worker: &mut Worker,
    store: &Store,
    claim: &AgentClaim,
    actor: &str,
    input: &FileRequest,
    base: &str,
    secrets: &[String],
) -> Result<Response> {
    if !safe(&input.path, secrets) || input.content.as_ref().is_some_and(|v| !safe(v, secrets)) {
        return Ok(invalid());
    }
    let value: Value = worker.rpc("workspace.file", json!(input)).await?;
    if value["error"] == "changed" {
        return Ok(changed());
    }
    let Some(content) = value["content"].as_str() else {
        return Ok(invalid());
    };
    let sha = digest(content);
    ensure!(
        value["path"] == input.path
            && value["sha256"] == sha
            && input.content.as_deref().is_none_or(|v| v == content),
        "workspace readback mismatch"
    );
    if !safe(content, secrets) {
        return Ok(invalid());
    }
    if input.content.is_some() {
        let event = json!({"kind":"workspace.saved","takeover_id":input.takeover_id,"attempt":claim.attempt,
            "actor":actor,"path":input.path,"previous":input.expected_sha256,"sha256":sha});
        store
            .workspace_event(claim, &input.takeover_id, Some(actor), &event)
            .await?;
    }
    let mut response = json!({"path":input.path,"content":content,"sha256":sha});
    if input.compare {
        let task = store.task_for_run(&claim.run_id).await?;
        let repo = browse_repository_path(&task.repository_owner, &task.repository_name)
            .map_err(|_| StoreError::NotFound)?;
        let (oid, path) = (base.to_owned(), input.path.clone());
        let Ok(original) =
            tokio::task::spawn_blocking(move || jewel_git::handoff_base(&repo, &oid, &path))
                .await?
        else {
            return Ok(invalid());
        };
        if original.as_ref().is_some_and(|text| !safe(text, secrets)) {
            return Ok(invalid());
        }
        response["original"] = json!(original);
        response["base"] = json!(base);
    }
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(response),
    )
        .into_response())
}

pub(crate) async fn file(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(input): Json<FileRequest>,
) -> Response {
    if input.content.is_some() != input.expected_sha256.is_some()
        || (input.compare && input.content.is_some())
        || !allowed_path(&input.path)
        || input.path.chars().any(char::is_control)
        || input
            .expected_sha256
            .as_ref()
            .is_some_and(|s| !valid_file(&input.path, s))
        || input.content.as_ref().is_some_and(|s| s.len() > 128 * 1024)
    {
        return invalid();
    }
    submit(store, run, auth, Input::File(input)).await
}

pub(crate) async fn commit(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(input): Json<CommitRequest>,
) -> Response {
    if !(1..=16).contains(&input.files.len())
        || input.files.iter().any(|(p, s)| !valid_file(p, s))
        || input.message.trim().is_empty()
        || input.message.len() > 500
        || input.message.chars().any(char::is_control)
        || input.note.len() > 20_000
    {
        return invalid();
    }
    submit(store, run, auth, Input::Commit(input)).await
}

async fn submit(store: Store, run: String, auth: server_access::Session, input: Input) -> Response {
    let Some(user) = auth else {
        return store_error(StoreError::Forbidden);
    };
    let actor = user.user.id.clone();
    let (lease, expected) = match &input {
        Input::List(l) => (&l.takeover_id, &l.attempt),
        Input::File(f) => (&f.takeover_id, &f.attempt),
        Input::Commit(c) => (&c.takeover_id, &c.attempt),
    };
    match store.workspace_attempt(&run, lease, &actor).await {
        Ok(Some(attempt)) if attempt == *expected => (),
        Err(e) => return store_error(e),
        _ => return changed(),
    }
    let tx = sessions()
        .lock()
        .unwrap()
        .get(lease)
        .filter(|h| h.attempt == *expected)
        .map(|h| h.tx.clone());
    let Some(tx) = tx else { return changed() };
    let (reply, rx) = oneshot::channel();
    match tx.try_send(Operation {
        actor,
        holder: user.user.username.clone(),
        input,
        reply,
    }) {
        Ok(()) => (),
        Err(mpsc::error::TrySendError::Closed(_)) => return changed(),
        Err(_) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
    }
    match timeout(Duration::from_secs(12), rx).await {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => changed(),
        Err(_) => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}
