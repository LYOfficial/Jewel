// SPDX-License-Identifier: GPL-3.0-or-later
//! Deliver reviewed commits to a pinned deployment target and reconcile its journal.
use super::*;
use jewel_node::{ArtifactPutChunkResponse, DeploymentJournal, RELAY_CHUNK};
use jewel_store::{DeploymentRecord, ManagedRelease, RelayUpdate, ReleaseOutcome};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

const CONFIG: &str = ".jewel/jewel.yml";
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BindRelease {
    server_id: String,
    #[serde(default)]
    require_approval: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Approve,
    Reject,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReleaseDecision {
    server_id: String,
    revision: String,
    decision: Decision,
    confirm: bool,
}

pub(super) async fn decide(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    Json(body): Json<ReleaseDecision>,
) -> Response {
    let Some(actor) = auth.filter(|a| a.is_superadmin) else {
        return store_error(StoreError::Forbidden);
    };
    if !body.confirm {
        return store_error(StoreError::InvalidValue("deployment confirmation".into()));
    }
    match store
        .decide_release(
            &id,
            &actor.user.id,
            &body.server_id,
            &body.revision,
            matches!(body.decision, Decision::Approve),
        )
        .await
    {
        Ok(()) => get_deployment(State(store), Some(actor), Path(id)).await,
        Err(StoreError::Conflict) => StatusCode::CONFLICT.into_response(),
        Err(e) => store_error(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inspection {
    server_id: String,
    revision: String,
    reason: String,
    confirm: bool,
}

pub(super) async fn inspect(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    Json(body): Json<Inspection>,
) -> Response {
    let Some(actor) = auth.filter(|a| a.is_superadmin) else {
        return store_error(StoreError::Forbidden);
    };
    if !body.confirm {
        return store_error(StoreError::InvalidValue("inspection confirmation".into()));
    }
    match store
        .close_interrupted_release(
            &id,
            &actor.user.id,
            &body.server_id,
            &body.revision,
            &body.reason,
        )
        .await
    {
        Ok(()) => get_deployment(State(store), Some(actor), Path(id)).await,
        Err(StoreError::Conflict) => StatusCode::CONFLICT.into_response(),
        Err(e) => store_error(e),
    }
}

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub(super) fn config_at(
    repo: &FsPath,
    revision: &str,
) -> Result<(String, jewel_actions::GeneratedDeploymentPlan)> {
    let config = read_blob(repo, revision, CONFIG, 256 * 1024)?;
    let plan = parse_deployment_config(&config)?;
    anyhow::ensure!(
        plan.health.is_some() && !plan.rollback_steps.is_empty() && plan.rollback_health.is_some(),
        "release requires health, rollback commands and rollback health"
    );
    Ok((digest(config.as_bytes()), plan))
}

pub(super) async fn bind(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(request): Json<BindRelease>,
) -> Response {
    let Some(ref actor) = auth else {
        return store_error(StoreError::Forbidden);
    };
    if !actor.is_superadmin {
        if let Err(e) = store
            .check_run_server(&run, &actor.user.id, Some(&request.server_id), true)
            .await
        {
            return store_error(e);
        }
    }
    let task = match store.task_for_run(&run).await {
        Ok(task) => task,
        Err(error) => return store_error(error),
    };
    let repository = match store.repository(&task.repository_id).await {
        Ok(repo) => repo,
        Err(error) => return store_error(error),
    };
    let path = match browse_repository_path(&repository.owner, &repository.name) {
        Ok(path) => path,
        Err(status) => return status.into_response(),
    };
    let head = match branch_head(&path, &repository.default_branch) {
        Ok(head) => head,
        Err(error) => return git_edit_error(error),
    };
    let (hash, plan) = match config_at(&path, &head) {
        Ok(config) => config,
        Err(error) => return store_error(StoreError::InvalidValue(error.to_string())),
    };
    if let Err(error) = store
        .bind_release_for(
            &run,
            &request.server_id,
            &hash,
            &actor.user.id,
            !actor.is_superadmin,
            request.require_approval || plan.require_approval,
        )
        .await
    {
        return store_error(error);
    }
    get(State(store), Path(run), auth).await
}

pub(super) async fn get(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
) -> Response {
    match store.release(&run).await {
        Ok(binding) => {
            if let Some(user) = auth.filter(|u| !u.is_superadmin) {
                if let Err(e) = store
                    .check_run_server(&run, &user.user.id, Some(&binding.server_id), true)
                    .await
                {
                    return store_error(e);
                }
            }
            Json(binding).into_response()
        }
        Err(error) => store_error(error),
    }
}

async fn archive(path: PathBuf, revision: &str) -> Result<Vec<u8>> {
    let mut child = TokioCommand::new("git")
        .args(["archive", "--format=tar", revision])
        .current_dir(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut data = Vec::new();
    child
        .stdout
        .take()
        .context("archive stdout")?
        .take(MAX_ARCHIVE + 1)
        .read_to_end(&mut data)
        .await?;
    anyhow::ensure!(data.len() as u64 <= MAX_ARCHIVE, "release exceeds 64 MiB");
    anyhow::ensure!(
        child.wait().await?.success() && !data.is_empty(),
        "git archive failed"
    );
    Ok(data)
}

async fn transfer(
    store: &Store,
    session: &mut NodeSession,
    deployment: &DeploymentRecord,
    binding: &ManagedRelease,
    rate: relay::Rate,
) -> Result<DeployPlanRequest> {
    let task = store.task_for_run(&binding.run_id).await?;
    let repo = browse_repository_path(&task.repository_owner, &task.repository_name)
        .map_err(|_| anyhow::anyhow!("repository unavailable"))?;
    let (config_digest, config) = config_at(&repo, &deployment.revision)?;
    anyhow::ensure!(
        config_digest == binding.config_digest,
        "deployment config changed since administrator binding"
    );
    // A binding created by a previous release could have ignored this field.
    anyhow::ensure!(
        !config.require_approval || binding.require_approval,
        "repository requires approval; bind a new run"
    );
    let mut request = DeployPlanRequest {
        deployment_id: deployment.id.clone(),
        plan: DeploymentPlan {
            plan_id: format!("release-{}", deployment.id),
            revision: deployment.revision.clone(),
            steps: config.steps.into_iter().map(deployment_step).collect(),
            rollback_steps: config
                .rollback_steps
                .into_iter()
                .map(deployment_step)
                .collect(),
            timeout_seconds: Some(config.timeout_seconds),
            health_check: config.health,
            rollback_health_check: config.rollback_health,
        },
        lease_seconds: default_deployment_lease(),
    };
    jewel_node::validate_deployment_plan(&request).map_err(anyhow::Error::msg)?;
    require_deployment_capabilities(session, &request.plan).await?;
    let data = timeout(Duration::from_secs(30), archive(repo, &deployment.revision)).await??;
    let hash = digest(&data);
    let total = data.len() as u64;
    let chunks: Vec<_> = data.chunks(RELAY_CHUNK).map(digest).collect();
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "artifact.prepare".into(),
            params: json!({"digest":hash,"total_size":total,"chunks":chunks}),
        })
        .await?;
    let prepared: ArtifactPutChunkResponse = serde_json::from_value(
        response
            .result
            .context("target rejected release manifest")?,
    )?;
    let offset = prepared.received;
    anyhow::ensure!(
        prepared.digest == hash
            && offset <= total
            && prepared.complete == (offset == total)
            && (prepared.complete || offset.is_multiple_of(RELAY_CHUNK as u64)),
        "invalid release resume offset"
    );
    store
        .record_transfer(
            &deployment.id,
            &hash,
            RelayUpdate::Manifest {
                total,
                received: offset,
            },
            &format!("SSH archive {hash}: verified {offset}/{total} bytes on target"),
        )
        .await?;
    if !prepared.complete {
        send_missing(store, session, &deployment.id, data, &hash, offset, rate).await?;
    }
    for step in request
        .plan
        .steps
        .iter_mut()
        .chain(&mut request.plan.rollback_steps)
    {
        step.environment
            .insert("JEWEL_ARCHIVE_SHA256".into(), hash.clone());
        step.environment
            .insert("JEWEL_REVISION".into(), deployment.revision.clone());
        step.environment.insert(
            "JEWEL_ROLLBACK_REVISION".into(),
            deployment.rollback_revision.clone().unwrap_or_default(),
        );
    }
    Ok(request)
}

async fn send_missing(
    store: &Store,
    session: &mut NodeSession,
    id: &str,
    mut data: Vec<u8>,
    hash: &str,
    received: u64,
    rate: relay::Rate,
) -> Result<()> {
    let total = data.len() as u64;
    let link = relay::measure(session, rate).await?;
    let digest = hash.to_owned();
    let (data, chunks, link) = tokio::task::spawn_blocking(move || {
        let chunks = relay::prepare_chunks(&mut data, &digest, received, &link)?;
        Ok::<_, anyhow::Error>((data, chunks, link))
    })
    .await??;
    let mut remaining_ms: u64 = chunks.iter().map(|chunk| chunk.estimate_ms).sum();
    for chunk in chunks {
        let (offset, end, estimate_ms) = (chunk.offset, chunk.end, chunk.estimate_ms);
        let deadline = link.deadline(chunk.wire_bytes);
        let request = chunk.request(&data);
        let event = json!({"event":"relay.sending","offset":offset,"link":link,"wire_bytes":chunk.wire_bytes,
            "estimate_ms":estimate_ms,"remaining_ms":remaining_ms,"deadline_ms":deadline.as_millis()});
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
        let started = std::time::Instant::now();
        let response = session.request_paced(request, deadline, rate).await?;
        let actual = started.elapsed().as_millis();
        let ack: ArtifactPutChunkResponse =
            serde_json::from_value(response.result.context("target rejected release chunk")?)?;
        anyhow::ensure!(
            ack.digest == hash && ack.received == end && ack.complete == (end == total),
            "invalid transfer acknowledgement"
        );
        store
            .record_transfer(
                id,
                hash,
                RelayUpdate::Confirmed { offset, end, elapsed_ms: actual as u64 },
                &format!("SSH archive {hash}: {end}/{total} bytes ({}, {} transmitted before base64, {actual} ms)", chunk.encoding,chunk.payload_bytes),
            )
            .await?;
        remaining_ms -= estimate_ms;
    }
    Ok(())
}

async fn process(store: &Store, binding: &ManagedRelease, rate: relay::Rate) -> Result<()> {
    let id = binding
        .deployment_id
        .as_deref()
        .context("missing release id")?;
    if binding.phase == "queued" {
        match store.claim_deployment(id).await {
            Ok(_) => (),
            Err(StoreError::Conflict) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    if binding.phase != "executing" && !store.release_authorized(id).await? {
        store
            .finish_release(id, ReleaseOutcome::Failed, "server_access_denied")
            .await?;
        return Ok(());
    }
    let (deployment, _, mut session) = deployment_node_session(store, id)
        .await
        .map_err(|_| anyhow::anyhow!("SSH target unavailable"))?;
    let request = if binding.phase == "executing" {
        // A lost response is ambiguous. Never repeat a switch or a rollback.
        RpcRequest {
            id: 1,
            method: "deploy.reconcile".into(),
            params: json!({"deployment_id":id,"plan_id":format!("release-{id}"),"revision":deployment.revision}),
        }
    } else {
        let plan = match transfer(store, &mut session, &deployment, binding, rate).await {
            Ok(plan) => plan,
            Err(error) => {
                if error.is::<jewel_ssh::SshClientError>() {
                    return Err(error);
                }
                store
                    .finish_release(id, ReleaseOutcome::Failed, &error.to_string())
                    .await?;
                return Ok(());
            }
        };
        if let Err(error) = store.start_release_plan(id).await {
            if let StoreError::InvalidTransition(reason) = error {
                store
                    .finish_release(id, ReleaseOutcome::Failed, &reason)
                    .await?;
                return Ok(());
            }
            return Err(error.into());
        }
        RpcRequest {
            id: 1000,
            method: "deploy.plan".into(),
            params: json!(plan),
        }
    };
    let response = session.request(request).await?;
    let journal: DeploymentJournal =
        serde_json::from_value(response.result.context("no deployment journal")?)?;
    anyhow::ensure!(
        journal.deployment_id == id
            && journal.plan_id == format!("release-{id}")
            && journal.revision == deployment.revision,
        "deployment journal identity mismatch"
    );
    if journal.needs_inspection() {
        let _ = session.close().await;
        store
            .hold_interrupted_release(
                id,
                journal.completed_steps.len(),
                journal.completed_rollback_steps.len(),
            )
            .await?;
        return Ok(());
    }
    // Reconnects use a new channel. Only renew a matching, still running plan;
    // an expired lease cannot be revived by a late response.
    if journal.state == "running" {
        let response = session
            .request(RpcRequest {
                id: 2,
                method: "deploy.renew".into(),
                params: json!({"deployment_id":id,"lease_seconds":300}),
            })
            .await?;
        anyhow::ensure!(response.error.is_none(), "deployment renewal rejected");
    }
    let _ = session.close().await;
    let outcome = match journal.state.as_str() {
        "succeeded" => ReleaseOutcome::Healthy,
        "rolled_back" => ReleaseOutcome::RolledBack,
        "rollback_failed" => ReleaseOutcome::RollbackFailed,
        "running" | "verify_failed" | "rolling_back" | "cancelling" => {
            store.release_responded(id).await?;
            return Ok(());
        }
        "failed" | "lease_expired" | "cancelled" => ReleaseOutcome::Failed,
        _ => anyhow::bail!("unexpected deployment state"),
    };
    let reason = match outcome {
        ReleaseOutcome::Failed => format!(
            "node {} at step {}: {}",
            journal.state,
            journal.next_step,
            jewel_core::redact(
                journal
                    .last_error
                    .as_deref()
                    .unwrap_or("verify target manually")
            )
        ),
        _ => jewel_core::redact(journal.last_error.as_deref().unwrap_or(&journal.state)),
    };
    store
        .reconcile_release(
            id,
            outcome,
            &reason.chars().take(2048).collect::<String>(),
            journal.failure_phase.as_deref() == Some("deploy"),
        )
        .await?;
    Ok(())
}

pub(super) async fn scheduler(store: Store, rate: relay::Rate) {
    let holder = uuid::Uuid::now_v7().to_string();
    let mut active = HashMap::<String, tokio::task::JoinHandle<()>>::new();
    let mut interval = tokio::time::interval(Duration::from_secs(2));
    loop {
        interval.tick().await;
        active.retain(|_, task| !task.is_finished());
        if !store
            .acquire_scheduler_lease("releases", &holder, 15)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        let Ok(pending) = store.pending_releases().await else {
            continue;
        };
        for binding in pending {
            if active.contains_key(&binding.server_id) {
                continue;
            }
            let store = store.clone();
            active.insert(
                binding.server_id.clone(),
                tokio::spawn(async move {
                    let run = &binding.run_id;
                    if let Err(error) = process(&store, &binding, rate).await {
                        tracing::warn!(%run,%error,"release pending reconciliation");
                        if let Some(id) = &binding.deployment_id {
                            if let Err(error) = store.defer_release(id).await {
                                tracing::error!(%run,%error,"cannot persist release retry");
                            }
                        }
                    }
                }),
            );
        }
    }
}
