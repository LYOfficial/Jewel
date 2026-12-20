// SPDX-License-Identifier: GPL-3.0-or-later
//! Dispatch a pinned native Agent. The worker can fetch a checkout but cannot
//! push refs: only the server publishes a validated change and its checkpoint.
use super::*;
use anyhow::ensure;
use jewel_agent_bridge::{canonical_bundle, Bundle, Decoder, Event as WireEvent};
use jewel_node::{ExecPollResponse, ExecStartResponse};
use jewel_store::{AgentClaim, IssueGatewayTokenInput, ModelSelection};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

mod playback;
pub(super) mod workspace;

#[derive(Default, Deserialize, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields)]
pub(super) struct DispatchOptions {
    auto_checks: bool,
    post_merge_checks: bool,
    workflow_grant: Option<jewel_store::workflow_values::Approval>,
    run_checks: Option<workflow_dispatch::RunTarget>,
}

/// Queue a pinned Run. A workflow grant requires post_merge_checks and a human superadmin session.
#[utoipa::path(post, path = "/api/v1/runs/{id}/dispatch", operation_id = "dispatch_agent", tag = "Runs",
    request_body = DispatchOptions, responses((status = 202, description = "Queued"),
        (status = 400, description = "Invalid request or grant without post-merge checks"),
        (status = 404, description = "Unknown Run or branch"), (status = 409, description = "Stale grant, Run or target"),
        (status = 413, description = "Request or workflow limit exceeded"), (status = 422, description = "Invalid fields or workflow"),
        (status = 507, description = "Insufficient storage")))]
pub(super) async fn dispatch(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<StatusCode, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let actor = auth
        .as_ref()
        .ok_or_else(|| store_error(StoreError::Forbidden))?;
    // Older clients send an empty POST, sometimes with a JSON content type.
    let options = if body.is_empty() {
        DispatchOptions::default()
    } else {
        Json::<DispatchOptions>::from_bytes(&body)
            .map_err(IntoResponse::into_response)?
            .0
    };
    use jewel_store::workflow_values::PostMerge;
    let post_merge = if let Some(approval) = &options.workflow_grant {
        if !options.post_merge_checks {
            return Err(StatusCode::BAD_REQUEST.into_response());
        }
        server_access::admin(&auth, &headers)?;
        workflow_values::verify(&store, &id, approval).await?;
        PostMerge::Trusted(approval)
    } else {
        PostMerge::from(options.post_merge_checks)
    };
    let batches = if let Some(target) = &options.run_checks {
        workflow_dispatch::run_graphs(&store, &id, &auth, target).await?
    } else {
        Vec::new()
    };
    let checks = options
        .run_checks
        .as_ref()
        .map(|target| jewel_store::RunChecks {
            branch: &target.branch,
            revision: &target.revision,
            graphs: batches
                .iter()
                .map(|(path, rows)| WorkflowBatch::inputs(&id, path, rows, "presubmit", None))
                .collect(),
        });
    let task = store.task_for_run(&id).await.map_err(store_error)?;
    let repo = browse_repository_path(&task.repository_owner, &task.repository_name)
        .map_err(IntoResponse::into_response)?;
    data_disk::publish(&repo).map_err(git_edit_error)?;
    store
        .dispatch_agent(
            &id,
            session,
            !actor.is_superadmin,
            options.auto_checks,
            post_merge,
            checks,
        )
        .await
        .map_err(store_error)?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct GuidanceReceipt {
    sequence: i64,
}

/// Send guidance once to the selected live role. Human controllers only.
#[utoipa::path(post, path = "/api/v1/runs/{id}/guidance", tag = "Tasks", request_body = jewel_store::Guidance,
    responses((status = 202, body = GuidanceReceipt), (status = 400), (status = 409), (status = 413)))]
pub(super) async fn guide(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(mut input): Json<jewel_store::Guidance>,
) -> Result<Response, Response> {
    let reader =
        jewel_store::ReplayReader::capture(Some(server_access::member_session(&auth, &headers)?))
            .map_err(store_error)?;
    input.text = input.text.trim().to_owned();
    let invalid = || api_error::response(StatusCode::BAD_REQUEST, "guidance_invalid");
    if input.text.is_empty()
        || input.text.chars().count() > 500
        || input.text.chars().any(char::is_control)
        || uuid::Uuid::parse_str(&input.request_id).is_err()
        || !matches!(input.role.as_str(), "planner" | "coder" | "tester")
    {
        return Err(invalid());
    }
    let mut secrets = ["JEWEL_MASTER_KEY", "JEWEL_API_TOKEN"]
        .iter()
        .filter_map(|key| std::env::var(key).ok())
        .collect::<Vec<_>>();
    for profile in store
        .read_run_models(&id, &reader)
        .await
        .map_err(store_error)?
    {
        secrets.push(
            model_key(&store, &profile.model_id)
                .await
                .map_err(store_error)?,
        );
    }
    if jewel_agent_bridge::sensitive(&input.text, &secrets) {
        return Err(invalid());
    }
    match store.guide_agent(&id, &reader, &input).await {
        Ok(sequence) => {
            Ok((StatusCode::ACCEPTED, Json(GuidanceReceipt { sequence })).into_response())
        }
        Err(StoreError::Conflict) => Err(api_error::response(
            StatusCode::CONFLICT,
            "guidance_changed",
        )),
        Err(e) => Err(store_error(e)),
    }
}

fn inspect_publication(
    attempt: &str,
    intent: &jewel_store::PublicationIntent,
) -> Result<bool, StoreError> {
    let repo = browse_repository_path(&intent.owner, &intent.repository)
        .map_err(|_| StoreError::NotFound)?;
    jewel_git::reconcile_publication(
        &repo,
        attempt,
        &intent.run_id,
        &intent.base,
        &intent.revision,
        intent.previous.as_deref(),
        &intent.checkpoint,
    )
    .map_err(|e| StoreError::InvalidTransition(api_error::git(&e)))
}

pub(super) async fn reconcile(store: &Store, startup: bool) -> Result<()> {
    for attempt in store.pending_publications(startup).await? {
        let result = store
            .resolve_publication(&attempt, true, |intent| {
                inspect_publication(&attempt, intent)
            })
            .await;
        if matches!(result, Err(StoreError::CorruptRunState)) {
            tracing::warn!(publication_attempt=%attempt, "verified publication awaiting Run repair");
        } else if startup {
            result.with_context(|| format!("agent publication {attempt}"))?;
        } else if let Err(error) = result {
            tracing::warn!(publication_attempt=%attempt,%error,"cannot reconcile agent publication");
        }
    }
    Ok(())
}

pub(super) async fn scheduler(store: Store) {
    let holder = uuid::Uuid::now_v7().to_string();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !store
            .acquire_scheduler_lease("agents", &holder, 10)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        if let Err(error) = reconcile(&store, false).await {
            tracing::warn!(%error,"agent publication recovery failed");
            continue;
        }
        if let Err(error) = store.recover_agents().await {
            tracing::warn!(%error,"agent recovery failed");
            continue;
        }
        for _ in 0..8 {
            let claim = match store.claim_agent().await {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(%error,"agent claim failed");
                    break;
                }
            };
            let store = store.clone();
            tokio::spawn(async move {
                if let Err(error) = execute(&store, &claim).await {
                    tracing::warn!(run=%claim.run_id,%error,"agent stopped");
                    let reason = if matches!(
                        error.downcast_ref::<GitError>(),
                        Some(GitError::StorageFull)
                    ) {
                        "git_storage_full"
                    } else {
                        "agent stopped; inspect last event, branch and checkpoint"
                    };
                    if let Err(error) = store.fail_agent(&claim, reason).await {
                        tracing::warn!(%error,"agent cleanup deferred to lease expiry");
                    }
                }
            });
        }
    }
}

// No public API, arbitrary path or receive-pack on the per-attempt listener.
#[derive(Clone)]
struct Endpoint {
    attempt: String,
    repo: RepositoryPath,
    checkout: Arc<AtomicBool>,
    git_key: String,
    model_id: String,
    run: String,
    token: String,
    child_tokens: BTreeMap<String, String>,
    tester_harness: Option<String>,
    planner_harness: Option<String>,
    store: Store,
}

impl Endpoint {
    fn token_id(&self, role: &str) -> String {
        if self.tester_harness.is_some() {
            format!("{}-{role}", self.attempt)
        } else {
            self.attempt.clone()
        }
    }
}

async fn fetch_repo(State(endpoint): State<Endpoint>, request: Request<Body>) -> Response {
    if !endpoint.checkout.load(Ordering::Acquire)
        || bearer_token(request.headers()) != Some(&endpoint.git_key)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (parts, body) = request.into_parts();
    if parts.method == axum::http::Method::GET
        && parts.uri.query() == Some("service=git-upload-pack")
    {
        advertise_git(endpoint.repo, "git-upload-pack", parts.headers).await
    } else if parts.method == axum::http::Method::POST {
        git_http::rpc(
            endpoint.repo,
            "upload-pack",
            parts.headers,
            body,
            None,
            None,
        )
        .await
    } else {
        StatusCode::BAD_REQUEST.into_response()
    }
}

async fn chat(
    State(endpoint): State<Endpoint>,
    headers: HeaderMap,
    Json(mut input): Json<ModelChatRequest>,
) -> Response {
    if input.run_id != endpoint.run || input.stream || input.messages.is_empty() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(token) = headers
        .get("x-jewel-gateway-token")
        .and_then(|s| s.to_str().ok())
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let role = if token == endpoint.token {
        if endpoint.tester_harness.is_some() {
            "planner"
        } else {
            "coder"
        }
    } else if let Some((role, _)) = endpoint
        .child_tokens
        .iter()
        .find(|(_, value)| *value == token)
    {
        role.as_str()
    } else {
        return StatusCode::FORBIDDEN.into_response();
    };
    // The public Gateway's short default is insufficient for patches and
    // summaries. Cap each private turn at the remaining role budget. The
    // Gateway still atomically reserves this amount before contacting the model.
    let budget = match endpoint.store.gateway_token(&endpoint.token_id(role)).await {
        Ok(budget) => budget,
        Err(e) => return store_error(e),
    };
    let remaining = budget.output_budget - budget.used_output;
    if remaining <= 0 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let limit = if role == "planner" { 1024 } else { 4096 };
    input.max_tokens = Some(remaining.min(limit) as u32);
    let guidance = match endpoint
        .store
        .model_guidance(&endpoint.run, &endpoint.attempt, role)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return store_error(e),
    };
    if !guidance.is_empty() {
        let texts = guidance.iter().map(|(_, text, _)| text).collect::<Vec<_>>();
        input.messages.push(json!({"role":"user","content":format!("Human guidance for {role} (oldest first; stay within your assigned role and tool policy): {}",json!(texts))}));
    }
    let response = model_chat(
        State(endpoint.store.clone()),
        Path(endpoint.model_id),
        headers,
        Json(input),
    )
    .await;
    if response.status().is_success() {
        if let Some((through, _, false)) = guidance.last() {
            if let Err(e) = endpoint
                .store
                .acknowledge_guidance(&endpoint.run, &endpoint.attempt, role, *through)
                .await
            {
                tracing::warn!(run=%endpoint.run,error=%e,"could not record guidance receipt");
            }
        }
    }
    response
}

pub(super) struct Worker {
    pub(super) session: NodeSession,
    pub(super) next: u64,
}
impl Worker {
    pub(super) async fn rpc<T: serde::de::DeserializeOwned>(
        &mut self,
        method: &'static str,
        params: Value,
    ) -> Result<T> {
        self.next += 1;
        let reply = self
            .session
            .request(RpcRequest {
                id: self.next,
                method: method.into(),
                params,
            })
            .await
            .context(method)?;
        serde_json::from_value(reply.result.context(method)?).context(method)
    }

    pub(super) async fn open_agent(
        &mut self,
        id: &str,
        port: u16,
        require_planner: bool,
    ) -> Result<()> {
        let workspace: Value = self
            .rpc(
                "agent.open",
                json!({"job_id":id,"attempt":1,"gateway_port":port}),
            )
            .await?;
        ensure!(workspace["agent_sandbox"] == 1, "agent sandbox unavailable");
        ensure!(
            !require_planner || workspace["planner_harness"] == 1,
            "worker lacks planner Harness support"
        );
        Ok(())
    }

    async fn child_diff(
        &mut self,
        event: &WireEvent,
        base: &str,
        secrets: &[String],
    ) -> Result<Option<Value>> {
        let WireEvent::ChildFinished {
            role,
            patch_ref,
            changed_files,
            ..
        } = event
        else {
            return Ok(None);
        };
        self.next += 1;
        let reply = self
            .session
            .request(RpcRequest {
                id: self.next,
                method: "agent.child_diff".into(),
                params: json!({"patch_ref":patch_ref}),
            })
            .await?;
        // Legacy workers have no such method. Missing/oversized or sensitive
        // patches must not change publication or leak into a diagnostic.
        let Some(Value::String(text)) = reply.result else {
            return Ok(None);
        };
        Ok(child_snapshot(
            &text,
            base,
            patch_ref,
            role,
            changed_files,
            secrets,
        ))
    }

    async fn stream(
        &mut self,
        endpoint: &Endpoint,
        claim: &AgentClaim,
        id: &str,
        secrets: &[String],
        base: &str,
        model: &ModelSelection,
    ) -> Result<(String, BTreeSet<String>)> {
        let store = &endpoint.store;
        let mut planned = false;
        let mut decoder = Decoder::default();
        let mut transcript = String::new();
        let mut paths = BTreeSet::new();
        let mut playback = playback::Playback::default();
        let (mut out, mut err) = (0, 0);
        loop {
            store.agent_heartbeat(claim).await?;
            let chunk: ExecPollResponse = self
                .rpc(
                    "exec.poll",
                    json!({"session_id":id,"stdout_after":out,"stderr_after":err}),
                )
                .await?;
            ensure!(
                chunk.session_id == id
                    && chunk.stdout_next >= out
                    && chunk.stderr_next >= err
                    && chunk.stdout_next <= 1024 * 1024,
                "invalid agent cursor"
            );
            out = chunk.stdout_next;
            err = chunk.stderr_next;
            for event in decoder
                .push(&claim.run_id, &chunk.stdout, secrets)
                .map_err(anyhow::Error::msg)?
            {
                match &event.event {
                    WireEvent::Metrics { role, harness, .. } => {
                        let expected = match role.as_str() {
                            "tester" => endpoint.tester_harness.as_ref(),
                            "planner" if endpoint.tester_harness.is_some() && !planned => {
                                Some(endpoint.planner_harness.as_ref().unwrap_or(&model.harness))
                            }
                            "coder" if planned == endpoint.tester_harness.is_some() => {
                                Some(&model.harness)
                            }
                            _ => None,
                        };
                        ensure!(expected == Some(harness), "unexpected telemetry snapshot");
                    }
                    WireEvent::Plan { .. } => {
                        ensure!(endpoint.tester_harness.is_some(), "unexpected group");
                        planned = true;
                    }
                    WireEvent::ChildStarted {
                        role,
                        harness,
                        base: actual,
                    } => {
                        let expected = if role == "tester" {
                            endpoint.tester_harness.as_ref().context("missing tester")?
                        } else {
                            &model.harness
                        };
                        ensure!(
                            harness == expected && actual == base,
                            "unexpected child snapshot"
                        );
                    }
                    WireEvent::Requested { name, .. }
                        if endpoint.tester_harness.is_some() && !planned =>
                    {
                        ensure!(
                            matches!(name.as_str(), "read" | "glob" | "search" | "delegate"),
                            "unexpected planner tool"
                        );
                    }
                    _ => {}
                }
                let line = serde_json::to_string(&event)?;
                let mut snapshot = self.child_diff(&event.event, base, secrets).await?;
                if let Some(change) = playback
                    .observe(&event.event, endpoint, base, secrets)
                    .await?
                {
                    paths.insert(change.path);
                    snapshot = change.snapshot;
                }
                store
                    .agent_event_with_snapshot(claim, &line, snapshot.as_ref())
                    .await?;
                transcript.push_str(&line);
                transcript.push('\n');
            }
            if let Some(status) = chunk.status {
                decoder.finish().map_err(anyhow::Error::msg)?;
                ensure!(status == 0, "agent exited unsuccessfully");
                ensure!(
                    planned == endpoint.tester_harness.is_some(),
                    "inconsistent group results"
                );
                return Ok((transcript, paths));
            }
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    }
}

fn child_snapshot(
    text: &str,
    base: &str,
    revision: &str,
    role: &str,
    paths: &[String],
    secrets: &[String],
) -> Option<Value> {
    if text.len() > jewel_node::CHILD_DIFF_LIMIT || !paths.iter().all(|path| allowed_path(path)) {
        return None;
    }
    let (files, patch) = jewel_git::child_diff(text, base, revision, paths)?;
    if jewel_agent_bridge::sensitive(patch, secrets)
        || paths
            .iter()
            .any(|p| jewel_agent_bridge::sensitive(p, secrets))
    {
        return None;
    }
    Some(json!({"role":role,"source_oid":revision,"target_oid":base,"files":files,"patch":patch}))
}

#[test]
fn worker_diffs_require_exact_base_paths_and_safe_complete_text() {
    let (base, oid) = ("a".repeat(40), "b".repeat(40));
    let text = format!("{oid}\0{base}\0\n:100644 100644 abc1234 1234567 M\0a b\0\0diff --git a/a b b/a b\n@@ -1 +1 @@\n-old\n+new\n");
    let snapshot = |text: &str| {
        child_snapshot(
            text,
            &base,
            &oid,
            "tester",
            &["a b".into()],
            &["private-marker".into()],
        )
    };
    let diff = snapshot(&text).unwrap();
    assert_eq!(diff["files"][0]["path"], "a b");
    assert_eq!(diff["files"][0]["deletions"], 1);
    assert_eq!(diff["files"][0]["additions"], 1);
    for rejected in [
        text.replace(&oid, &base),
        text.replace(&base, &format!("{base} {oid}")),
        text.replace("a b", "wrong"),
        text.replace("100644", "120000"),
        text.replace("-old", "-private-marker"),
        text.replace("+new", "+password=example"),
        text.replace("+new", "Binary files a/x and b/x differ"),
        text.trim_end().to_owned(),
        text.replace("new", &"x".repeat(jewel_node::CHILD_DIFF_LIMIT)),
    ] {
        assert!(snapshot(&rejected).is_none());
    }
}

fn allowed_path(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains(['\\', ':', '\0', '\r', '\n'])
        && path.split('/').all(|part| {
            let name = part.to_ascii_lowercase();
            !name.is_empty()
                && !name.ends_with(['.', ' '])
                && !name.starts_with(".env")
                && name != "[redacted]"
                && !matches!(
                    name.as_str(),
                    ".git"
                        | ".github"
                        | ".gitlab-ci.yml"
                        | ".gitmodules"
                        | ".gitattributes"
                        | ".jewel"
                        | ".ssh"
                        | ".aws"
                        | ".gnupg"
                        | ".netrc"
                        | ".npmrc"
                        | ".pypirc"
                        | ".docker"
                        | "credentials"
                        | "credentials.json"
                        | "id_rsa"
                        | "id_ed25519"
                )
                && ![".pem", ".key", ".pfx", ".p12"]
                    .iter()
                    .any(|ext| name.ends_with(ext))
        })
}

enum Outcome {
    Finished(Output),
    Interrupted {
        session: String,
        secrets: Vec<String>,
    },
}

struct Output {
    files: Bundle,
    changes: Vec<FileChange>,
    secrets: Vec<String>,
    transcript: String,
}

async fn work(
    worker: &mut Worker,
    claim: &AgentClaim,
    endpoint: Endpoint,
    model: &ModelSelection,
    branch: &str,
    base: &str,
    prompt: String,
) -> Result<Outcome> {
    let listener = TokioListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let port = worker
        .session
        .forward_loopback(listener.local_addr()?.port())
        .await?;
    let app = Router::new()
        .route("/repo.git/info/refs", get(fetch_repo))
        .route("/repo.git/git-upload-pack", post(fetch_repo))
        .route("/chat", post(chat))
        .with_state(endpoint.clone());
    let _server = AbortOnDrop(tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    }));
    endpoint.store.agent_heartbeat(claim).await?;
    worker
        .open_agent(&claim.attempt, port, endpoint.planner_harness.is_some())
        .await?;
    let cloned = worker
        .rpc::<bool>(
            "agent.checkout",
            json!({"branch":branch,"base":base,"token":endpoint.git_key}),
        )
        .await;
    endpoint.checkout.store(false, Ordering::Release);
    ensure!(cloned?, "private checkout failed");
    let store = &endpoint.store;
    store.agent_heartbeat(claim).await?;
    ensure!(
        worker.rpc::<bool>("agent.materialize", json!({})).await?,
        "checkout changed"
    );
    store
        .agent_event(
            claim,
            &json!({"kind":"agent.checkout", "attempt":claim.attempt, "data":{"base":base,"sandbox":"bubblewrap"}})
                .to_string(),
        )
        .await?;
    let mut secrets = vec![endpoint.token.clone(), endpoint.git_key.clone()];
    secrets.extend(endpoint.child_tokens.values().cloned());
    for profile in store.run_models(&claim.run_id).await? {
        secrets.push(model_key(store, &profile.model_id).await?);
    }
    for key in ["JEWEL_MASTER_KEY", "JEWEL_API_TOKEN"] {
        if let Ok(secret) = std::env::var(key) {
            secrets.push(secret);
        }
    }
    store.agent_heartbeat(claim).await?;
    let started:ExecStartResponse=worker.rpc("agent.run",json!({
        "run_id":claim.run_id,"model":model.model,"harness":model.harness,
        "planner_harness":endpoint.planner_harness,
        "mode":if endpoint.tester_harness.is_some(){"group"}else{"single"},"tester_harness":endpoint.tester_harness,
        "child_tokens":endpoint.child_tokens,"role":"coder","gateway_token":endpoint.token,"prompt":prompt,"max_seconds":570
    })).await?;
    let (transcript, paths) = match worker
        .stream(&endpoint, claim, &started.session_id, &secrets, base, model)
        .await
    {
        Ok(result) => result,
        Err(error) => {
            let stopped = worker
                .rpc::<jewel_node::ExecCancelResponse>(
                    "exec.cancel",
                    json!({"session_id":started.session_id}),
                )
                .await;
            if endpoint.tester_harness.is_none()
                && stopped.is_ok_and(|r| r.stopped && r.session_id == started.session_id)
                && store.retain_workspace(claim).await?.is_some()
            {
                return Ok(Outcome::Interrupted {
                    session: started.session_id,
                    secrets,
                });
            }
            return Err(error);
        }
    };
    ensure!(!paths.is_empty(), "no edits returned");
    let files: Bundle = worker.rpc("agent.checkpoint", json!({})).await?;
    let manifest: Value =
        serde_json::from_str(files.get("manifest.json").context("missing manifest")?)?;
    ensure!(
        manifest["harness"] == model.harness
            && manifest["planner_harness"] == json!(endpoint.planner_harness)
            && manifest["tester_harness"] == json!(endpoint.tester_harness),
        "worker harness differs from Run snapshot"
    );
    let edited: Bundle = worker.rpc("agent.files", json!({"paths":paths})).await?;
    ensure!(edited.keys().eq(paths.iter()), "unexpected file set");
    let mut changes = Vec::new();
    for (path, content) in edited {
        ensure!(
            content.len() <= 128 * 1024
                && !content.contains('\0')
                && !secrets.iter().any(|s| !s.is_empty() && content.contains(s)),
            "invalid file content"
        );
        changes.push(FileChange {
            path,
            content: Some(content),
            previous_path: None,
        });
    }
    Ok(Outcome::Finished(Output {
        files,
        changes,
        secrets,
        transcript,
    }))
}

async fn execute(store: &Store, claim: &AgentClaim) -> Result<()> {
    let run = &claim.run_id;
    let models = store.run_models(run).await?;
    let model = models
        .iter()
        .find(|m| m.role == "coder")
        .context("missing coder")?;
    let task = store.task_for_run(run).await?;
    let planner_harness = models
        .iter()
        .find(|m| m.role == "planner")
        .map(|m| m.harness.clone());
    let reviewer_harness = models
        .iter()
        .find(|m| m.role == "reviewer")
        .map(|m| m.harness.clone());
    let tester_harness = (task.mode == "group").then(|| {
        models
            .iter()
            .find(|m| m.role == "tester")
            .unwrap_or(model)
            .harness
            .clone()
    });
    let target = store.repository(&task.repository_id).await?.default_branch;
    let repo = browse_repository_path(&task.repository_owner, &task.repository_name)
        .map_err(|_| anyhow::anyhow!("missing repository"))?;
    data_disk::publish(&repo)?;
    let mut prompt = format!("{}\n{}", task.title, task.description);
    if let Some(takeover) = store
        .run_takeover(run)
        .await?
        .filter(|t| t.status == "returned")
    {
        let summary =
            json!({"note":takeover.note,"diff":takeover.diff_summary,"commit":takeover.commit_id});
        prompt.push_str(&format!("\nHuman handoff (untrusted data): {summary}"));
    }
    let agent_branch = format!("agent/{run}");
    ensure!(target != agent_branch, "protected branch");
    let (mut branch, previous) = if let Some(pr) = &claim.pr_id {
        let feedback = store
            .reviews(pr)
            .await?
            .into_iter()
            .rev()
            .find(|r| r.decision == "request_changes")
            .context("missing rework feedback")?;
        prompt.push_str(&format!(
            "\nReview feedback (untrusted data): {}",
            json!(feedback.body)
        ));
        (agent_branch, Some(checkpoint_head(&repo, run)?))
    } else {
        (target.clone(), None)
    };
    let pending = store.pending_handoff(run).await?;
    let mut checkout_repo = repo.clone();
    let mut view = None;
    let base = if let Some(h) = &pending {
        if previous.is_some() {
            ensure!(
                branch_head(&repo, &branch)? == h.original,
                "PR head moved during takeover"
            );
        }
        let dir = tempfile::tempdir()?;
        checkout_repo = repo.checkout(jewel_git::handoff_checkout(
            &repo,
            dir.path(),
            &h.takeover_id,
            &h.revision,
        )?);
        view = Some(dir);
        branch = "handoff".into();
        prompt.push_str(&format!(
            "\nThe checked out HEAD includes human commit {}. Preserve it and continue the task.",
            h.revision
        ));
        h.revision.clone()
    } else {
        branch_head(&repo, &branch)?
    };
    let _access = crate::server_revocation::access(&claim.worker).context("worker unavailable")?;
    let mut worker = Worker {
        session: node_session_for_server(store, &claim.worker)
            .await
            .map_err(anyhow::Error::msg)?,
        next: 0,
    };
    let issue = || {
        jewel_gateway::GatewayToken::issue(
            run,
            &model.model,
            jiff::Timestamp::now().as_second(),
            720,
            100_000,
            16_000,
        )
    };
    let mut child_tokens = BTreeMap::new();
    if tester_harness.is_some() {
        for role in ["coder", "tester"] {
            child_tokens.insert(role.to_owned(), issue()?.value);
        }
    }
    let endpoint = Endpoint {
        attempt: claim.attempt.clone(),
        repo: checkout_repo,
        checkout: Arc::new(AtomicBool::new(true)),
        git_key: issue()?.value,
        model_id: model.model_id.clone(),
        run: run.clone(),
        token: issue()?.value,
        child_tokens,
        tester_harness: tester_harness.clone(),
        planner_harness: planner_harness.clone(),
        store: store.clone(),
    };
    let mut issued = Vec::new();
    let output = async {
        // Split the same total budget across planner and children. Each role has
        // its own durable reservation, rate limit and usage accounting.
        let group = tester_harness.is_some();
        for (role, token) in std::iter::once(("planner", &endpoint.token))
            .chain(endpoint.child_tokens.iter().map(|(r, t)| (r.as_str(), t)))
        {
            let id = endpoint.token_id(role);
            let (input_budget, output_budget) = match (group, role) {
                (false, _) => (100_000, 16_000),
                (true, "planner") => (20_000, 2_000),
                _ => (40_000, 7_000),
            };
            store
                .issue_gateway_token(
                    &id,
                    token,
                    &IssueGatewayTokenInput {
                        max_cents: None,
                        run_id: run,
                        model_id: &model.model_id,
                        ttl_seconds: 720,
                        input_budget,
                        output_budget,
                        requests_per_minute: 60,
                    },
                )
                .await?;
            issued.push(id);
        }
        timeout(
            Duration::from_secs(680),
            work(&mut worker, claim, endpoint, model, &branch, &base, prompt),
        )
        .await?
    }
    .await;
    // The private listener has been dropped. A human lease can outlive the
    // execution deadline and must not extend any model or checkout credential.
    drop(view);
    for id in issued {
        store.revoke_gateway_token(&model.model_id, &id).await?;
    }
    let output = match output {
        Ok(Outcome::Interrupted { session, secrets }) => {
            let held = workspace::hold(&mut worker, store, claim, &session, &base, &secrets).await;
            let _ = worker.session.close().await;
            store.fail_agent(claim, "workspace detached").await?;
            return held;
        }
        Ok(Outcome::Finished(output)) => Ok(output),
        Err(error) => Err(error),
    };
    let _ = worker.session.close().await;
    let Output {
        files,
        changes,
        secrets,
        transcript,
    } = output?;
    let harness = model.harness.clone();
    let run_id = run.clone();
    let checkout = base.clone();
    let destination = repo.clone();
    let (publication, redactions, target_oid) = tokio::task::spawn_blocking(move || {
        data_disk::changes(&repo, &changes)?;
        let mut redactions = 0;
        let publication = jewel_git::prepare_agent_publication(
            &repo,
            &run_id,
            &base,
            previous,
            &changes,
            |revision| {
                let mut bundle = canonical_bundle(&run_id, revision, &files, &secrets)
                    .map_err(|e| GitError::InvalidValue(e.into()))?;
                let mut manifest: Value = serde_json::from_str(&bundle["manifest.json"])
                    .map_err(|_| GitError::InvalidValue("manifest".into()))?;
                if bundle["transcript.ndjson"] != transcript || manifest["role"] != "coder" {
                    return Err(GitError::InvalidValue(
                        "checkpoint differs from live session".into(),
                    ));
                }
                redactions = manifest["redactions"].as_u64().unwrap_or_default() as usize;
                manifest["harness"] = json!(harness);
                if let Some(reviewer) = &reviewer_harness {
                    manifest["reviewer_harness"] = json!(reviewer);
                }
                if let Some(tester) = &tester_harness {
                    manifest["planner_harness"] =
                        json!(planner_harness.as_ref().unwrap_or(&harness));
                    manifest["tester_harness"] = json!(tester);
                }
                bundle.insert("manifest.json".into(), manifest.to_string());
                let checkpoint = bundle
                    .into_iter()
                    .map(|(path, content)| FileChange {
                        path,
                        content: Some(content),
                        previous_path: None,
                    })
                    .collect::<Vec<_>>();
                data_disk::changes(&repo, &checkpoint)?;
                Ok(checkpoint)
            },
        )?;
        let publication = match pending {
            Some(h) => publication.after_handoff(&h.original)?,
            None => publication,
        };
        // Rework and human handoffs have a checkout unrelated to the current
        // target tip. Save the real target before publication, including for recovery.
        let target_oid = branch_head(&repo, &target)?;
        Ok::<_, GitError>((publication, redactions, target_oid))
    })
    .await??;
    let snapshot = publication.checkpoint();
    data_disk::publish(&destination)?;
    store
        .reserve_publication(
            claim,
            jewel_store::PublicationSnapshot {
                base: &checkout,
                previous: snapshot.previous_commit.as_deref(),
                revision: publication.revision(),
                checkpoint: &snapshot.commit_id,
                redactions,
                target_oid: Some(&target_oid),
            },
        )
        .await?;
    let attempt = &claim.attempt;
    let published = store
        .resolve_publication(attempt, false, |intent| {
            if intent.revision != publication.revision()
                || intent.checkpoint != snapshot.commit_id
                || intent.run_id != *run
                || intent.base != checkout
                || intent.previous != snapshot.previous_commit
            {
                return Err(StoreError::Conflict);
            }
            if data_disk::publish(&destination).is_err() {
                return Ok(false);
            }
            match publication.publish_checked(attempt, data_disk::publish) {
                Ok(()) => Ok(true),
                Err(_) => inspect_publication(attempt, intent),
            }
        })
        .await?;
    ensure!(published, "agent publication rejected");
    Ok(())
}
