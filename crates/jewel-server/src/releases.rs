// SPDX-License-Identifier: GPL-3.0-or-later
//! Deliver reviewed commits to a pinned deployment target and reconcile its journal.
use super::*;
use jewel_actions::{choose_transport, TransportStrategy as Transport};
use jewel_node::{ArtifactPutChunkResponse, DeploymentJournal, RELAY_CHUNK};
use jewel_store::{DeploymentRecord, ManagedRelease, RelayUpdate, ReleaseOutcome};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
mod git_build;
mod retention;
pub(super) use retention::collect_archives;

// Auto is only a preview request. A binding always authorizes one concrete transport.
#[derive(Clone, Copy, Default, Deserialize, PartialEq, utoipa::ToSchema)]
#[schema(as = ReleasePreference)]
#[serde(rename_all = "kebab-case")]
enum Preference {
    #[default]
    Relay,
    GitBuild,
    Auto,
}

const CONFIG: &str = ".jewel/jewel.yml";
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BindRelease {
    server_id: String,
    #[serde(default)]
    require_approval: bool,
    #[serde(default, deserialize_with = "expected_pin")]
    #[schema(value_type = ReleasePin, required = false)]
    expected: Option<ReleasePin>,
}

#[derive(Deserialize, Serialize, PartialEq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct ReleasePin {
    #[serde(default, skip_serializing_if = "Transport::is_relay")]
    transport: Transport,
    server_id: String,
    branch: String,
    revision: String,
    config_digest: String,
}

// Older API clients can omit the pin. An explicit null is a broken preview.
fn expected_pin<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<ReleasePin>, D::Error> {
    ReleasePin::deserialize(d).map(Some)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ReleasePreviewRequest)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    server_id: String,
    #[serde(default)]
    transport: Preference,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Approve,
    Reject,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReleaseDecision {
    server_id: String,
    revision: String,
    decision: Decision,
    confirm: bool,
}

/// A human administrator approves or rejects one pinned deployment.
#[utoipa::path(post, path = "/api/v1/deployments/{id}/decision", tag = "Deployments", request_body = ReleaseDecision,
    responses((status = 200, body = jewel_store::DeploymentDetail), (status = 400, description = "Confirmation required"),
    (status = 409, description = "Deployment or target changed"), (status = 413, description = "Body exceeds 16 KiB")))]
pub(super) async fn decide(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(body): Json<ReleaseDecision>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    if !body.confirm {
        return Err(store_error(StoreError::InvalidValue(
            "deployment confirmation".into(),
        )));
    }
    match store
        .decide_release(
            &id,
            session,
            &body.server_id,
            &body.revision,
            matches!(body.decision, Decision::Approve),
        )
        .await
    {
        Ok(()) => {
            get_deployment(State(store), auth, headers, axum::Extension(None), Path(id)).await
        }
        Err(StoreError::Conflict) => Err(StatusCode::CONFLICT.into_response()),
        Err(e) => Err(store_error(e)),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Inspection {
    server_id: String,
    revision: String,
    /// Nonempty after trimming, up to 2000 UTF-8 bytes.
    reason: String,
    confirm: bool,
}

/// A human administrator closes an inspected, interrupted deployment as failed.
#[utoipa::path(post, path = "/api/v1/deployments/{id}/inspection", tag = "Deployments", request_body = Inspection,
    responses((status = 200, body = jewel_store::DeploymentDetail), (status = 400, description = "Invalid confirmation or reason"),
    (status = 409, description = "Deployment or target changed"), (status = 413, description = "Body exceeds 16 KiB")))]
pub(super) async fn inspect(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(body): Json<Inspection>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    if !body.confirm {
        return Err(store_error(StoreError::InvalidValue(
            "inspection confirmation".into(),
        )));
    }
    match store
        .close_interrupted_release(&id, session, &body.server_id, &body.revision, &body.reason)
        .await
    {
        Ok(()) => {
            get_deployment(State(store), auth, headers, axum::Extension(None), Path(id)).await
        }
        Err(StoreError::Conflict) => Err(StatusCode::CONFLICT.into_response()),
        Err(e) => Err(store_error(e)),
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

fn changed() -> Response {
    api_error::response(StatusCode::CONFLICT, "release_preview_changed")
}

fn release_error(error: StoreError) -> Response {
    match error {
        StoreError::InvalidTransition(ref code) if code == "release_preview_changed" => changed(),
        other => store_error(other),
    }
}

struct Source {
    repo: RepositoryPath,
    pin: ReleasePin,
    plan: jewel_actions::GeneratedDeploymentPlan,
}

impl Source {
    fn pin_images(
        &self,
        context: &mut jewel_store::ReleaseContext,
    ) -> Result<Option<jewel_store::DigestImages>, Response> {
        if self.plan.strategy != jewel_actions::DeployStrategy::ComposeDigest {
            return Ok(None);
        }
        let invalid = || store_error(StoreError::InvalidValue("deployment config".into()));
        let ([step], [rollback]) = (
            self.plan.steps.as_slice(),
            self.plan.rollback_steps.as_slice(),
        ) else {
            return Err(invalid());
        };
        let images = jewel_store::DigestImages {
            service: step.command.get(9).ok_or_else(invalid)?.clone(),
            image: step.command.get(10).ok_or_else(invalid)?.clone(),
            rollback_image: rollback.command.get(10).ok_or_else(invalid)?.clone(),
        };
        context
            .require_digest(images.clone())
            .map_err(release_error)?;
        Ok(Some(images))
    }
}

async fn source(
    context: &jewel_store::ReleaseContext,
    server_id: String,
    expected: Option<ReleasePin>,
    transport: Transport,
) -> Result<Source, Response> {
    let repository = &context.repository;
    let repo = browse_repository_path(&repository.owner, &repository.name)
        .map_err(IntoResponse::into_response)?;
    let branch = repository.default_branch.clone();
    tokio::task::spawn_blocking(move || {
        let revision = branch_head(&repo, &branch).map_err(git_edit_error)?;
        if expected.as_ref().is_some_and(|pin| {
            pin.revision != revision || pin.server_id != server_id || pin.branch != branch
        }) {
            return Err(changed());
        }
        let (config_digest, plan) = config_at(&repo, &revision)
            .map_err(|_| store_error(StoreError::InvalidValue("deployment config".into())))?;
        let pin = ReleasePin {
            transport,
            server_id,
            branch,
            revision,
            config_digest,
        };
        if expected.is_some_and(|old| old != pin) {
            return Err(changed());
        }
        Ok(Source { repo, pin, plan })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}

#[derive(Clone, Copy, Serialize, utoipa::ToSchema)]
struct WireCost {
    wire_bytes: usize,
    estimate_ms: u64,
}

#[derive(Serialize, utoipa::ToSchema)]
struct TransportComparison {
    relay: WireCost,
    #[serde(rename = "git-build")]
    git: WireCost,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ReleaseEstimate {
    link: relay::Link,
    probed_at: Option<String>,
    #[serde(flatten)]
    cost: WireCost,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison: Option<TransportComparison>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ReleasePreview {
    expected: ReleasePin,
    strategy: jewel_actions::DeployStrategy,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest_images: Option<jewel_store::DigestImages>,
    require_approval: bool,
    timeout_seconds: u64,
    steps: usize,
    rollback_steps: usize,
    transport: Transport,
    archive_bytes: usize,
    estimate: Option<ReleaseEstimate>,
}

async fn preview_costs(
    source: &Source,
    preference: Preference,
    git_capable: bool,
    retention: bool,
    link: Option<relay::Link>,
    probed_at: Option<String>,
    slot: tokio::sync::SemaphorePermit<'static>,
) -> Result<(usize, Transport, Option<ReleaseEstimate>)> {
    let revision = &source.pin.revision;
    let mut archive = archive(&source.repo, revision).await?;
    let size = archive.len();
    let forced = preference == Preference::GitBuild;
    let compare = preference == Preference::Auto && git_capable && link.is_some();
    let git = if forced || compare {
        match git_build::bundle(&source.repo, revision, None).await {
            Ok(bundle) => link.as_ref().map(|link| WireCost {
                wire_bytes: bundle.len(),
                estimate_ms: git_build::estimate_ms(link, &bundle),
            }),
            Err(err) if compare && err.is::<ArchiveTooLarge>() => None,
            Err(err) => return Err(err),
        }
    } else {
        None
    };
    let Some(link) = link else {
        return Ok((size, source.pin.transport, None));
    };
    // Retain the permit through compression even if the HTTP client disconnects.
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let (transport, cost, comparison) = if forced {
            (
                Transport::GitBuild,
                git.context("missing Git estimate")?,
                None,
            )
        } else {
            let hash = digest(&archive);
            let receipt = retention.then_some("00000000000070000000000000000000");
            let chunks = relay::prepare_chunks(&mut archive, &hash, receipt, 0, &link)?;
            let relay = WireCost {
                wire_bytes: chunks.iter().map(|chunk| chunk.wire_bytes).sum(),
                estimate_ms: chunks.iter().map(|chunk| chunk.estimate_ms).sum(),
            };
            let transport = choose_transport(relay.estimate_ms, git.map(|g| g.estimate_ms));
            let cost = match transport {
                Transport::Relay => relay,
                Transport::GitBuild => git.context("missing Git estimate")?,
            };
            (
                transport,
                cost,
                git.map(|git| TransportComparison { relay, git }),
            )
        };
        let estimate = ReleaseEstimate {
            link,
            probed_at,
            cost,
            comparison,
        };
        Ok((size, transport, Some(estimate)))
    })
    .await?
}

/// Estimate delivery for a ready target. Only human superadmins can compare or select Git builds.
#[utoipa::path(post,path="/api/v1/runs/{id}/release/preview",operation_id="preview_release",tag="Deployments",request_body=Preview,
    responses((status=200,body=ReleasePreview),(status=400,description="Invalid deployment configuration"),
    (status=404,description="Missing Run, target or branch"),(status=409,description="Target unavailable or changed"),
    (status=413,description="Request exceeds 4 KiB or snapshot exceeds 64 MiB"),(status=422,description="Invalid request"),
    (status=429,description="Preview slots busy"),(status=502,description="Snapshot unavailable"),(status=504,description="Estimation timed out")))]
pub(super) async fn preview(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<Preview>,
) -> Result<Response, Response> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let reader = ReplayReader::capture(Some(server_access::member_session(&auth, &headers)?))
        .map_err(store_error)?;
    let (mut context, target) = store
        .release_context(
            reader,
            &run,
            &request.server_id,
            request.transport != Preference::Relay,
        )
        .await
        .map_err(release_error)?;
    let git_capable = target
        .last_probe
        .as_ref()
        .is_some_and(|p| p["node"]["git_build"] == 1);
    if request.transport == Preference::GitBuild && !git_capable {
        return Err(store_error(StoreError::InvalidTransition(
            "git_build_unavailable".into(),
        )));
    }
    if target.status != "ready" || target.role != "deploy" || target.host_key_confirmed != 1 {
        return Err(store_error(StoreError::InvalidTransition(
            "release already bound or target not ready".into(),
        )));
    }
    let slot = SLOTS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS.into_response())?;
    let initial = if request.transport == Preference::GitBuild {
        Transport::GitBuild
    } else {
        Transport::Relay
    };
    let source = source(&context, request.server_id, None, initial).await?;
    let digest_images = source.pin_images(&mut context)?;
    let link = target
        .last_probe
        .as_ref()
        .and_then(|p| relay::Link::from_probe(&p["link"], config::get().relay.bytes_per_second));
    let (archive_bytes, transport, estimate) = timeout(
        Duration::from_secs(30),
        preview_costs(
            &source,
            request.transport,
            git_capable,
            target
                .last_probe
                .as_ref()
                .is_some_and(|p| p["node"]["archive_retention"] == 1),
            link,
            target.probed_at,
            slot,
        ),
    )
    .await
    .map_err(|_| StatusCode::GATEWAY_TIMEOUT.into_response())?
    .map_err(|err| {
        if err.is::<ArchiveTooLarge>() {
            StatusCode::PAYLOAD_TOO_LARGE.into_response()
        } else {
            StatusCode::BAD_GATEWAY.into_response()
        }
    })?;
    let Source { mut pin, plan, .. } = source;
    pin.transport = transport;
    store
        .verify_release_preview(&context, transport == Transport::GitBuild)
        .await
        .map_err(release_error)?;
    Ok(private_json(ReleasePreview {
        expected: pin,
        strategy: plan.strategy,
        digest_images,
        require_approval: plan.require_approval,
        timeout_seconds: plan.timeout_seconds,
        steps: plan.steps.len(),
        rollback_steps: plan.rollback_steps.len(),
        transport,
        archive_bytes,
        estimate,
    }))
}

/// Bind a reviewed configuration and target. Omit expected only for legacy relay clients.
#[utoipa::path(post,path="/api/v1/runs/{id}/release",operation_id="bind_release",tag="Deployments",request_body=BindRelease,
    responses((status=200,body=ManagedRelease),(status=400,description="Invalid deployment configuration"),
    (status=404,description="Missing Run, target or branch"),(status=409,description="Stale preview, existing binding or unavailable target"),
    (status=413,description="Body exceeds 16 KiB"),(status=422,description="Invalid request or null pin")))]
pub(super) async fn bind(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<BindRelease>,
) -> Result<Response, Response> {
    let reader = ReplayReader::capture(Some(server_access::member_session(&auth, &headers)?))
        .map_err(store_error)?;
    let transport = request
        .expected
        .as_ref()
        .map(|p| p.transport)
        .unwrap_or_default();
    let git_build = transport == Transport::GitBuild;
    let (mut context, _) = store
        .release_context(reader, &run, &request.server_id, git_build)
        .await
        .map_err(release_error)?;
    let pinned = request.expected.is_some();
    let source = source(&context, request.server_id, request.expected, transport).await?;
    if source.pin_images(&mut context)?.is_some() && !pinned {
        return Err(changed());
    }
    let Source { repo, pin, plan } = source;
    let approval = request.require_approval || plan.require_approval;
    // Lock the branch before acquiring the SQLite writer. Git only verifies;
    // after SQLite commits its receipt is authoritative even if unlocking fails.
    tokio::task::spawn_blocking(move || {
        let mut receipt = None;
        let verified =
            jewel_git::with_branch_at(&repo, &pin.branch, &pin.revision, |_| {
                receipt = Some(tokio::runtime::Handle::current().block_on(
                    store.bind_release_policy(&context, &pin.config_digest, approval, git_build),
                ));
                Ok(())
            });
        match receipt {
            Some(result) => result.map(private_json).map_err(release_error),
            None => Err(match verified {
                Err(GitError::CasRejected) => changed(),
                Err(e) => git_edit_error(e),
                Ok(()) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }),
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}

/// Read a release as an administrator, automation or the owner with a live target grant.
#[utoipa::path(get,path="/api/v1/runs/{id}/release",operation_id="get_release",tag="Deployments",
    responses((status=200,body=ManagedRelease),(status=404,description="No release binding")))]
pub(super) async fn get(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    store
        .visible_release(&reader, &run)
        .await
        .map(private_json)
        .map_err(store_error)
}

#[derive(Debug)]
struct ArchiveTooLarge;

impl std::fmt::Display for ArchiveTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("release exceeds 64 MiB")
    }
}

impl std::error::Error for ArchiveTooLarge {}

async fn archive(path: &FsPath, revision: &str) -> Result<Vec<u8>> {
    let mut child = TokioCommand::new("git")
        .args(["--no-replace-objects", "archive", "--format=tar", revision])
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
    anyhow::ensure!(data.len() as u64 <= MAX_ARCHIVE, ArchiveTooLarge);
    anyhow::ensure!(
        child.wait().await?.success() && !data.is_empty(),
        "git archive failed"
    );
    Ok(data)
}

struct ArchiveIdentity {
    digest: String,
    receipt: Option<String>,
}

async fn transfer(
    store: &Store,
    session: &mut NodeSession,
    deployment: &DeploymentRecord,
    binding: &ManagedRelease,
    rate: relay::Rate,
    control: &proxy::Control,
) -> Result<(DeployPlanRequest, Option<proxy::ReleaseCheck>)> {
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
    let verification =
        proxy::ReleaseCheck::prepare(store, control, &deployment.server_id, &config).await?;
    let mut request = DeployPlanRequest {
        deployment_id: deployment.id.clone(),
        port_policy: Some(jewel_node::PortPolicy {
            block: config::get().deploy.block_exposed_ports,
            declared: config.expose.iter().map(|entry| entry.port).collect(),
        }),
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
    let git_build = binding.transport == "git-build";
    let capabilities =
        require_deployment_capabilities(session, &request.plan, git_build, verification.is_some())
            .await?;
    let retention = capabilities["archive_retention"] == 1;
    let data = timeout(
        Duration::from_secs(30),
        archive(&repo, &deployment.revision),
    )
    .await??;
    let hash = digest(&data);
    let identity = {
        let _gate = artifact_gate(&hash).lock().await;
        let receipt = if retention {
            Some(store.begin_release_archive(&deployment.id, &hash).await?)
        } else {
            None
        };
        ArchiveIdentity {
            digest: hash.clone(),
            receipt,
        }
    };
    if git_build {
        git_build::deliver(
            store,
            session,
            deployment,
            &repo,
            &task.repository_id,
            (&data, &identity),
            rate,
        )
        .await?;
    } else {
        relay_archive(store, session, deployment, data, &identity, rate).await?;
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
    Ok((request, verification))
}

fn checked(response: jewel_node::RpcResponse, failure: &'static str) -> Result<serde_json::Value> {
    if let Some(err) = response.error {
        anyhow::ensure!(
            err.code != jewel_node::STORAGE_FULL,
            "deployment staging quota or disk reserve exceeded"
        );
        anyhow::bail!(failure);
    }
    response.result.context(failure)
}

async fn relay_archive(
    store: &Store,
    session: &mut NodeSession,
    deployment: &DeploymentRecord,
    data: Vec<u8>,
    identity: &ArchiveIdentity,
    rate: relay::Rate,
) -> Result<()> {
    let total = data.len() as u64;
    let hash = identity.digest.as_str();
    let chunks: Vec<_> = data.chunks(RELAY_CHUNK).map(digest).collect();
    let mut params = json!({"digest":hash,"total_size":total,"chunks":chunks});
    if let Some(receipt) = &identity.receipt {
        params["archive_receipt"] = json!(receipt);
    }
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "artifact.prepare".into(),
            params,
        })
        .await?;
    let prepared: ArtifactPutChunkResponse =
        serde_json::from_value(checked(response, "target rejected release manifest")?)?;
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
            hash,
            RelayUpdate::Manifest {
                total,
                received: offset,
            },
            &format!("SSH archive {hash}: verified {offset}/{total} bytes on target"),
        )
        .await?;
    if !prepared.complete {
        send_missing(store, session, &deployment.id, data, identity, offset, rate).await?;
    }
    Ok(())
}

async fn send_missing(
    store: &Store,
    session: &mut NodeSession,
    id: &str,
    mut data: Vec<u8>,
    identity: &ArchiveIdentity,
    received: u64,
    rate: relay::Rate,
) -> Result<()> {
    let total = data.len() as u64;
    let link = relay::measure(session, rate).await?;
    let hash = identity.digest.as_str();
    let digest = hash.to_owned();
    let receipt = identity.receipt.clone();
    let (data, chunks, link) = tokio::task::spawn_blocking(move || {
        let chunks =
            relay::prepare_chunks(&mut data, &digest, receipt.as_deref(), received, &link)?;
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
            serde_json::from_value(checked(response, "target rejected release chunk")?)?;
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

fn checked_journal(
    response: jewel_node::RpcResponse,
    deployment: &DeploymentRecord,
) -> Result<DeploymentJournal> {
    let journal: DeploymentJournal =
        serde_json::from_value(checked(response, "no deployment journal")?)?;
    anyhow::ensure!(
        journal.deployment_id == deployment.id
            && journal.plan_id == format!("release-{}", deployment.id)
            && journal.revision == deployment.revision,
        "deployment journal identity mismatch"
    );
    journal_progress(&journal)?;
    Ok(journal)
}

async fn process(
    store: &Store,
    binding: &ManagedRelease,
    rate: relay::Rate,
    control: &proxy::Control,
) -> Result<()> {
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
    let (deployment, _, mut session, _access) = deployment_node_session(store, id)
        .await
        .map_err(|_| anyhow::anyhow!("SSH target unavailable"))?;
    let mut verification = None;
    let mut port_block = binding.port_block;
    let mut deadline = Duration::from_secs(30);
    let request = if binding.phase == "executing" {
        // A lost response is ambiguous. Never repeat a switch or a rollback.
        RpcRequest {
            id: 1,
            method: "deploy.reconcile".into(),
            params: json!({"deployment_id":id,"plan_id":format!("release-{id}"),"revision":deployment.revision}),
        }
    } else {
        let (plan, check) =
            match transfer(store, &mut session, &deployment, binding, rate, control).await {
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
        let pins = check
            .as_ref()
            .map(proxy::ReleaseCheck::generations)
            .unwrap_or_default();
        let block = plan
            .port_policy
            .as_ref()
            .context("missing port policy")?
            .block;
        port_block = Some(block);
        if let Err(error) = store.start_release_plan(id, &pins, block).await {
            if let StoreError::InvalidTransition(reason) = error {
                store
                    .finish_release(id, ReleaseOutcome::Failed, &reason)
                    .await?;
                return Ok(());
            }
            return Err(error.into());
        }
        verification = check;
        if verification.is_some() {
            deadline = Duration::from_secs(plan.plan.timeout_seconds.unwrap_or(1800) + 30);
        }
        RpcRequest {
            id: 1000,
            method: if verification.is_some() {
                "deploy.proxy_plan"
            } else {
                "deploy.plan"
            }
            .into(),
            params: json!(plan),
        }
    };
    let proxy_required = binding.proxy_required || verification.is_some();
    // Renew independently: opening a second SSH connection must not block a
    // verdict that just arrived on the first one.
    let renew = async {
        loop {
            tokio::time::sleep(Duration::from_secs(90)).await;
            if store.release_authorized(id).await? {
                let (_, _, mut other, _other_access) = deployment_node_session(store, id)
                    .await
                    .map_err(|_| anyhow::anyhow!("SSH target unavailable"))?;
                let renewal = other
                    .request(RpcRequest {
                        id: 2,
                        method: "deploy.renew".into(),
                        params: json!({"deployment_id":id,"lease_seconds":300}),
                    })
                    .await?;
                checked_journal(renewal, &deployment)?;
                let _ = timeout(Duration::from_secs(3), other.close()).await;
            }
        }
    };
    let response = tokio::select! {
        result = session.request_paced(request, deadline, None) => result?,
        result = renew, if verification.is_some() => return result,
    };
    let mut journal = checked_journal(response, &deployment)?;
    if let Some(check) = verification {
        if journal.state == "running"
            && journal.pending_action == Some(jewel_node::PendingAction::VerifyProxy)
        {
            let passed = check.verify(id).await;
            let verdict = session.request(RpcRequest {
                id: 1001,
                method: "deploy.proxy_result".into(),
                params: json!({"deployment_id":id,"plan_id":journal.plan_id,"revision":journal.revision,"passed":passed}),
            }).await?;
            journal = checked_journal(verdict, &deployment)?;
        }
    }
    if journal.needs_inspection()
        || (journal.state == "succeeded"
            && port_block.is_some_and(|block| {
                journal
                    .port_audit
                    .as_ref()
                    .is_none_or(|audit| audit.block != block || (block && !audit.clear()))
            }))
        || (proxy_required && journal.state == "succeeded" && journal.proxy_verified != Some(true))
    {
        let _ = timeout(Duration::from_secs(3), session.close()).await;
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
    if journal.state == "running" && store.release_authorized(id).await? {
        let response = session
            .request(RpcRequest {
                id: 2,
                method: "deploy.renew".into(),
                params: json!({"deployment_id":id,"lease_seconds":300}),
            })
            .await?;
        checked_journal(response, &deployment)?;
    }
    let _ = timeout(Duration::from_secs(3), session.close()).await;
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
            journal
                .port_audit
                .as_ref()
                .map(|audit| jewel_store::PortReport {
                    block: audit.block,
                    complete: audit.complete,
                    exposed: audit.port_exposed.len() as i64,
                }),
        )
        .await?;
    if outcome == ReleaseOutcome::Healthy {
        proxy::notify_promotion(control);
    }
    Ok(())
}

pub(super) async fn scheduler(store: Store, rate: relay::Rate, control: proxy::Control) {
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
            let control = control.clone();
            active.insert(
                binding.server_id.clone(),
                tokio::spawn(async move {
                    let run = &binding.run_id;
                    if let Err(error) = process(&store, &binding, rate, &control).await {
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
