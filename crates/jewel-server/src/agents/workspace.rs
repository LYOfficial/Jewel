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
                let response = timeout(Duration::from_secs(8), access(worker,store,claim,&op,secrets)).await??;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_sha256: Option<String>,
}

struct Operation {
    actor: String,
    input: FileRequest,
    reply: oneshot::Sender<Response>,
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
    op: &Operation,
    secrets: &[String],
) -> Result<Response> {
    let input = &op.input;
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
            "actor":op.actor,"path":input.path,"previous":input.expected_sha256,"sha256":sha});
        store
            .workspace_event(claim, &input.takeover_id, Some(&op.actor), &event)
            .await?;
    }
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(json!({"path":input.path,"content":content,"sha256":sha})),
    )
        .into_response())
}

pub(crate) async fn file(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(input): Json<FileRequest>,
) -> Response {
    let Some(user) = auth else {
        return store_error(StoreError::Forbidden);
    };
    let actor = user.user.id.clone();
    match store
        .workspace_attempt(&run, &input.takeover_id, &actor)
        .await
    {
        Ok(Some(attempt)) if attempt == input.attempt => (),
        Err(e) => return store_error(e),
        _ => return changed(),
    }
    if !allowed_path(&input.path)
        || input.path.chars().any(char::is_control)
        || input.content.is_some() != input.expected_sha256.is_some()
        || input
            .expected_sha256
            .as_ref()
            .is_some_and(|v| v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()))
        || input.content.as_ref().is_some_and(|s| s.len() > 128 * 1024)
    {
        return invalid();
    }
    let tx = sessions()
        .lock()
        .unwrap()
        .get(&input.takeover_id)
        .filter(|h| h.attempt == input.attempt)
        .map(|h| h.tx.clone());
    let Some(tx) = tx else { return changed() };
    let (reply, rx) = oneshot::channel();
    match tx.try_send(Operation {
        actor,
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
