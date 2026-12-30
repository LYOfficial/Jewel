// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_ssh::{Enrollment, LoopbackSession, NodeArch, NodeInstaller, SshClientError};
use russh::keys::{self, ssh_key::LineEnding, Algorithm, PrivateKey};
use sha2::{Digest, Sha256};
use std::{future::Future, sync::Arc};

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = EnrollmentLogin)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Login {
    Password {
        #[schema(write_only)]
        password: String,
    },
    PrivateKey {
        #[schema(write_only)]
        private_key: String,
        #[schema(write_only)]
        passphrase: Option<String>,
    },
    SavedKey {
        key_id: String,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
struct KeyVault {
    items: Vec<jewel_store::PersonalKey>,
    enabled: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
struct KeyRemoval {
    removed: bool,
}

/// List public metadata for the current human's SSH bootstrap keys.
#[utoipa::path(get, path = "/api/v1/ssh-keys", tag = "SSH vault",
    responses((status = 200, body = KeyVault)))]
pub(super) async fn list_keys(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Response {
    let Ok(session) = server_access::member_session(&auth, &headers) else {
        return error(StatusCode::FORBIDDEN, "ssh_key_session");
    };
    match store.personal_keys(session).await {
        Ok(items) => (
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(KeyVault {
                items,
                enabled: configured_master_key().is_ok(),
            }),
        )
            .into_response(),
        Err(e) => store_error(e),
    }
}

/// Remove a bootstrap key without affecting independently enrolled hosts.
#[utoipa::path(post, path = "/api/v1/ssh-keys/{id}/remove", tag = "SSH vault",
    responses((status = 200, body = KeyRemoval), (status = 404, description = "No such key in this vault")))]
pub(super) async fn remove_key(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Ok(session) = server_access::member_session(&auth, &headers) else {
        return error(StatusCode::FORBIDDEN, "ssh_key_session");
    };
    match store.remove_personal_key(session, &id).await {
        Ok(()) => Json(KeyRemoval { removed: true }).into_response(),
        Err(StoreError::NotFound) => error(StatusCode::NOT_FOUND, "ssh_key_missing"),
        Err(e) => store_error(e),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum KeyInput {
    Generate {
        title: String,
    },
    Import {
        title: String,
        /// Up to 65536 bytes. Never returned.
        #[schema(write_only)]
        private_key: String,
        /// Up to 4096 bytes. Used only to unlock the imported key.
        #[schema(write_only)]
        passphrase: Option<String>,
    },
}

async fn parse_key(text: String, phrase: Option<String>) -> Result<PrivateKey, Response> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let invalid = || {
        error(
            StatusCode::BAD_REQUEST,
            "无法读取私钥，请检查密钥格式和口令。",
        )
    };
    if text.len() > 65536 || phrase.as_ref().is_some_and(|s| s.len() > 4096) {
        return Err(invalid());
    }
    let slot = SLOTS
        .try_acquire()
        .map_err(|_| error(StatusCode::TOO_MANY_REQUESTS, "ssh_key_busy"))?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        keys::decode_secret_key(&text, phrase.as_deref().filter(|p| !p.is_empty()))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(invalid)
}

/// Generate an Ed25519 key or import a private key into the caller's encrypted vault.
#[utoipa::path(post, path = "/api/v1/ssh-keys", tag = "SSH vault", request_body = KeyInput,
    responses((status = 201, body = jewel_store::PersonalKey), (status = 400, description = "Invalid title or key"),
        (status = 409, description = "Duplicate title, fingerprint or 32-key limit"),
        (status = 413, description = "Body exceeds 128 KiB"), (status = 422, description = "Invalid request fields"),
        (status = 429, description = "Key parser busy"), (status = 503, description = "Master key unavailable")))]
pub(super) async fn save_key(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<KeyInput>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(session) = server_access::member_session(&auth, &headers) else {
        return error(StatusCode::FORBIDDEN, "ssh_key_session");
    };
    let Json(input) = match body {
        Ok(input) => input,
        Err(e) => return invalid_body(e),
    };
    let Ok(master) = configured_master_key() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "ssh_key_master");
    };
    let (title, key) = match input {
        KeyInput::Generate { title } => (
            title,
            PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
                .map_err(|_| store_error(StoreError::Encryption)),
        ),
        KeyInput::Import {
            title,
            private_key,
            passphrase,
        } => (title, parse_key(private_key, passphrase).await),
    };
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
        return error(StatusCode::BAD_REQUEST, "ssh_key_title");
    }
    let mut key = match key {
        Ok(key) => key,
        Err(e) => return e,
    };
    key.set_comment("");
    let (Ok(public), Ok(secret)) = (
        key.public_key().to_openssh(),
        key.to_openssh(LineEnding::LF),
    ) else {
        return store_error(StoreError::Encryption);
    };
    let fp = key
        .public_key()
        .fingerprint(keys::HashAlg::Sha256)
        .to_string();
    match store
        .save_personal_key(session, title, &fp, &public, secret.as_bytes(), &master)
        .await
    {
        Ok(row) => (
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(row),
        )
            .into_response(),
        Err(StoreError::Conflict) => error(StatusCode::CONFLICT, "ssh_key_conflict"),
        Err(e) => store_error(e),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ServerIdentityRequest)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    host: String,
    #[schema(minimum = 1, maximum = 65535)]
    port: u16,
    /// Also check name availability. Does not reserve the name.
    name: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ServerIdentity {
    fingerprint: String,
}

fn error(status: StatusCode, text: &str) -> Response {
    api_error::response(status, text)
}

// Serde diagnostics can quote a supplied secret, including an invalid enum
// tag or a misplaced field name. Retain the extractor status only.
pub(super) fn invalid_body(rejection: axum::extract::rejection::JsonRejection) -> Response {
    error(rejection.status(), "invalid_ssh_request")
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallNode {
    confirm: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields, tag = "action", rename_all = "snake_case")]
pub(super) enum UpdateNode {
    Check {},
    Apply {
        confirm: bool,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        installed_sha256: String,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        bundled_sha256: String,
    },
    /// Human superadmin only. Drain one pinned worker for a rolling update.
    Rollout {
        confirm: bool,
        name: String,
        host_key_fingerprint: String,
        #[schema(pattern = "^(x86_64|aarch64)$")]
        arch: String,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        installed_sha256: String,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        bundled_sha256: String,
    },
    /// Human superadmin only. Use the worker's private, prepositioned copy.
    Offline {
        confirm: bool,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        installed_sha256: String,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        bundled_sha256: String,
    },
}

// Only fixed filenames beside the trusted server executable can be selected.
async fn bundled_node(directory: &FsPath, arch: NodeArch) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    const MAX: u64 = 64 * 1024 * 1024;
    let (name, machine) = match arch {
        NodeArch::X86_64 => ("jewel-node-x86_64", 62u16),
        NodeArch::Aarch64 => ("jewel-node-aarch64", 183u16),
    };
    let mut path = directory.join(name);
    if arch.name() == std::env::consts::ARCH
        && matches!(tokio::fs::symlink_metadata(&path).await, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        path = directory.join("jewel-node");
    }
    let metadata = tokio::fs::symlink_metadata(&path).await?;
    anyhow::ensure!(metadata.is_file() && metadata.len() <= MAX);
    let mut data = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(MAX + 1)
        .read_to_end(&mut data)
        .await?;
    anyhow::ensure!(
        data.len() <= MAX as usize
            && data.len() >= 64
            && data.starts_with(b"\x7fELF\x02\x01\x01")
            && data[18..20] == machine.to_le_bytes()
    );
    Ok(data)
}

fn install_error(error: SshClientError) -> (StatusCode, &'static str) {
    match error {
        SshClientError::FingerprintMismatch { .. } => (
            StatusCode::CONFLICT,
            "服务器身份已变化，已中止登录，请重新核对。",
        ),
        SshClientError::RemoteExit(73) => (StatusCode::CONFLICT, "node_already_exists"),
        SshClientError::RemoteExit(74) => (StatusCode::UNPROCESSABLE_ENTITY, "node_incompatible"),
        SshClientError::RemoteExit(75) => (StatusCode::CONFLICT, "node_update_changed"),
        SshClientError::RemoteExit(76) => (StatusCode::INSUFFICIENT_STORAGE, "node_storage_full"),
        SshClientError::RemoteExit(77) => (StatusCode::BAD_GATEWAY, "node_update_rolled_back"),
        SshClientError::RemoteExit(78) => (StatusCode::CONFLICT, "node_update_inspection"),
        SshClientError::RemoteExit(127) => (StatusCode::CONFLICT, "node_not_installed"),
        SshClientError::RemoteExit(80) => (StatusCode::BAD_GATEWAY, "node_upload_incomplete"),
        SshClientError::Timeout | SshClientError::ChannelClosed | SshClientError::Ssh(_) => {
            (StatusCode::BAD_GATEWAY, "node_transfer_interrupted")
        }
        SshClientError::Authentication
        | SshClientError::PublicKeyRejected
        | SshClientError::Decryption
        | SshClientError::Key(_) => (StatusCode::BAD_GATEWAY, "probe_credentials"),
        _ => (StatusCode::BAD_GATEWAY, "node_install_failed"),
    }
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct NodeResume {
    /// Complete matching blocks at check time. Apply negotiates again under lock.
    #[schema(minimum = 262144, maximum = 66846720, multiple_of = 262144)]
    verified_bytes: usize,
    /// Size of the bundled executable, strictly larger than verified_bytes.
    #[schema(minimum = 262145, maximum = 67108864)]
    total_bytes: usize,
}

#[derive(Serialize, utoipa::ToSchema)]
struct NodeComparison {
    #[schema(pattern = "^(x86_64|aarch64)$")]
    arch: &'static str,
    #[schema(pattern = "^[0-9a-f]{64}$")]
    installed_sha256: String,
    #[schema(pattern = "^[0-9a-f]{64}$")]
    bundled_sha256: String,
    /// Omitted for equal digests or when no matching prefix could be verified.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    resume: Option<NodeResume>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum NodeUpdateResult {
    Checked(NodeComparison),
    Updated(Box<probes::ProbeReceipt>),
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum NodeReceipt {
    Success {
        #[schema(minimum = 200, maximum = 200)]
        status: u16,
        body: Box<probes::ProbeReceipt>,
    },
    Failure {
        #[schema(minimum = 400, maximum = 599)]
        status: u16,
        body: NodeFailure,
    },
}

#[derive(Deserialize, Serialize, utoipa::ToSchema)]
struct NodeFailure {
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

/// Install on a pinned server as a manager. HTTP 202 means admitted, not installed.
#[utoipa::path(post, path = "/api/v1/servers/{id}/install-node", tag = "Servers", request_body = InstallNode,
    params(("X-Jewel-Node-Receipt" = Option<String>, Header, description = "Set to 1 to receive a streamed JSON receipt after admission")),
    responses((status = 200, body = probes::ProbeReceipt),
        (status = 202, body = NodeReceipt, description = "Leading whitespace then one final JSON object; check its status"),
        (status = 400, description = "Confirmation or host pin required"), (status = 404, description = "Unknown server"),
        (status = 409, description = "Existing file, host changed or inspection required"), (status = 413, description = "Body exceeds 4096 bytes"),
        (status = 422, description = "Invalid request or incompatible node"), (status = 429, description = "Host or installer busy"),
        (status = 502, description = "Connection, upload or probe failed"), (status = 503, description = "No matching binary"),
        (status = 507, description = "Insufficient storage")))]
pub(super) async fn install_node(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<InstallNode>,
) -> Response {
    publish_node(store, id, request.confirm, None, headers).await
}

/// Managers can check or apply. Only human superadmins can confirm an offline
/// replacement or a rolling update on an idle, managed worker.
#[utoipa::path(post, path = "/api/v1/servers/{id}/node-update", tag = "Servers", request_body = UpdateNode,
    params(("X-Jewel-Node-Receipt" = Option<String>, Header, description = "Set to 1 for streamed apply, rollout or offline receipts. Check always returns directly.")),
    responses((status = 200, body = NodeUpdateResult),
        (status = 202, body = NodeReceipt, description = "Replacement admitted. Read the final JSON status after any leading whitespace"),
        (status = 400, description = "Confirmation or host pin required"), (status = 404, description = "Unknown server"),
        (status = 409, description = "Missing node, stale hashes, changed host, inspection required, node_offline_unavailable or node_offline_source"), (status = 413, description = "Body exceeds 4096 bytes"),
        (status = 422, description = "Invalid request or incompatible node"), (status = 429, description = "Host or installer busy"),
        (status = 502, description = "Connection, upload or probe failed, or update rolled back"), (status = 503, description = "No matching binary"),
        (status = 507, description = "Insufficient storage")))]
pub(super) async fn update_node(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<UpdateNode>,
) -> Response {
    let confirmed = match request {
        UpdateNode::Check {} => true,
        UpdateNode::Apply { confirm, .. } => confirm,
        UpdateNode::Offline { confirm, .. } | UpdateNode::Rollout { confirm, .. } => {
            if let Err(response) = server_access::admin(&auth, &headers) {
                return response;
            }
            confirm
        }
    };
    publish_node(store, id, confirmed, Some(request), headers).await
}

fn preparation_error(err: SshClientError) -> (StatusCode, &'static str) {
    use SshClientError::RemoteExit;
    match err {
        RemoteExit(81) => (StatusCode::CONFLICT, "worker_prepare_root"),
        RemoteExit(82) => (StatusCode::UNPROCESSABLE_ENTITY, "worker_prepare_os"),
        RemoteExit(83) => (StatusCode::BAD_GATEWAY, "worker_prepare_packages"),
        RemoteExit(84) => (StatusCode::CONFLICT, "worker_prepare_account"),
        RemoteExit(85) => (StatusCode::TOO_MANY_REQUESTS, "worker_prepare_busy"),
        _ => (StatusCode::BAD_GATEWAY, "worker_prepare_failed"),
    }
}

fn admission_error(err: StoreError) -> Response {
    match err {
        StoreError::Conflict => error(StatusCode::CONFLICT, "worker_prepare_unavailable"),
        other => store_error(other),
    }
}

/// Human superadmin only. Prepare a pinned, managed, idle worker and remeasure
/// its actual capabilities. A completed installation can still fail isolation.
#[utoipa::path(post, path = "/api/v1/servers/{id}/prepare-worker", tag = "Servers", request_body = InstallNode,
    params(("X-Jewel-Node-Receipt" = Option<String>, Header, description = "Set to 1 to stream the final receipt")),
    responses((status = 200, body = probes::ProbeReceipt),
        (status = 202, body = NodeReceipt, description = "Admitted; read final status, then check job capabilities"),
        (status = 400, description = "Confirmation required"), (status = 404, description = "Unknown server"),
        (status = 409, description = "Ineligible worker, changed identity, stale node or account conflict"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid request or unsupported OS"),
        (status = 429, description = "Host or installer busy"), (status = 502, description = "Connection, installation or probe failed"),
        (status = 503, description = "Missing bundled executable")))]
pub(super) async fn prepare_worker(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<InstallNode>,
) -> Result<Response, Response> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let token = server_access::admin(&auth, &headers)?.to_owned();
    if !request.confirm {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "node_install_confirmation_required",
        ));
    }
    let actor = store
        .check_server_access(&token, &id, ServerAccess::Manage)
        .await
        .map_err(store_error)?;
    let busy = || login::limited(Duration::from_secs(10), "worker_prepare_busy");
    let slot = SLOTS.try_acquire().map_err(|_| busy())?;
    let guard = probes::Guard::acquire(&id).ok_or_else(busy)?;
    let row = store.server(&id).await.map_err(store_error)?;
    if row.status != "ready"
        || row.host_key_confirmed != 1
        || !matches!(row.role.as_str(), "worker" | "trusted")
    {
        return Err(error(StatusCode::CONFLICT, "worker_prepare_unavailable"));
    }
    let operator = actor.clone();
    let audit = move |outcome: &str| {
        json!({"event":"server.prepare_worker", "server_id":id, "actor":actor, "outcome":outcome})
            .to_string()
    };
    store
        .admit_worker_preparation(&token, &row, &audit("checking_platform"))
        .await
        .map_err(admission_error)?;
    let task = jewel_store::with_request_actor(operator.clone(), async move {
        let _slot = slot;
        let check = async {
            let options = managed_options(&store, &row)
                .await
                .map_err(admission_error)?;
            let installer = NodeInstaller::connect(options).await.map_err(|e| {
                let (status, code) = install_error(e);
                error(status, code)
            })?;
            let bundled = async {
                let exe = std::env::current_exe()?;
                bundled_node(
                    exe.parent().context("missing executable directory")?,
                    installer.arch(),
                )
                .await
            }
            .await
            .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "node_binary_unavailable"))?;
            let digest = hex::encode(Sha256::digest(bundled));
            let installed = installer.installed_digest().await.map_err(|e| {
                let (status, code) = install_error(e);
                error(status, code)
            })?;
            if installed != digest {
                return Err(error(StatusCode::CONFLICT, "worker_prepare_update"));
            }
            store
                .admit_worker_preparation(&token, &row, &audit("started"))
                .await
                .map_err(admission_error)?;
            Ok(installer)
        }
        .await;
        let installer = match check {
            Ok(installer) => installer,
            Err(response) => {
                store
                    .append_audit(&audit("check_failed"))
                    .await
                    .map_err(store_error)?;
                return Err(response);
            }
        };
        let installed = installer.prepare_worker().await.map_err(preparation_error);
        // Even a failed or interrupted package transaction can change the host.
        // Never infer a successful sandbox from a successful package manager.
        let measured = probes::run(&store, guard, Some(&operator)).await;
        let outcome = match (&installed, &measured) {
            (Err((_, code)), _) => *code,
            (_, Err(_)) => "probe_failed",
            (_, Ok(receipt)) if !receipt.job_capable() => "sandbox_unavailable",
            _ => "prepared",
        };
        store
            .append_audit(&audit(outcome))
            .await
            .map_err(store_error)?;
        store
            .check_admin_session(&token)
            .await
            .map_err(store_error)?;
        installed.map_err(|(status, code)| match status {
            StatusCode::TOO_MANY_REQUESTS => busy(),
            _ => error(status, code),
        })?;
        measured
    });
    Ok(node_receipt(headers, task).await)
}

// Once admitted, finish the bounded SSH operation and its audit even if a
// proxy drops the request. The task owns both the host guard and upload slot.
async fn node_receipt(
    headers: HeaderMap,
    operation: impl Future<Output = Result<probes::ProbeReceipt, Response>> + Send + 'static,
) -> Response {
    let task = tokio::spawn(operation);
    let result = async move {
        task.await
            .unwrap_or_else(|_| Err(error(StatusCode::BAD_GATEWAY, "node_transfer_interrupted")))
    };
    if headers.get("x-jewel-node-receipt").is_none_or(|v| v != "1") {
        return match result.await {
            Ok(body) => Json(NodeUpdateResult::Updated(Box::new(body))).into_response(),
            Err(response) => response,
        };
    }
    // Leading JSON whitespace keeps the upstream read timeout alive. The
    // original status travels inside the receipt since headers are sent early.
    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::convert::Infallible>>(2);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        tokio::pin!(result);
        let response = loop {
            tokio::select! {
                response = &mut result => break response,
                _ = tx.closed() => return,
                _ = tick.tick() => { let _ = tx.try_send(Ok("\n".into())); }
            }
        };
        let receipt = match response {
            Ok(body) => NodeReceipt::Success {
                status: 200,
                body: Box::new(body),
            },
            Err(response) => {
                let status = response.status().as_u16();
                let Ok(bytes) = to_bytes(response.into_body(), 1024 * 1024).await else {
                    return;
                };
                let Ok(body) = serde_json::from_slice(&bytes) else {
                    return;
                };
                NodeReceipt::Failure { status, body }
            }
        };
        if let Ok(bytes) = serde_json::to_vec(&receipt) {
            let _ = tx.send(Ok(bytes.into())).await;
        }
    });
    (
        StatusCode::ACCEPTED,
        [
            ("content-type", "application/json"),
            ("cache-control", "private, no-store, no-transform"),
            ("x-accel-buffering", "no"),
            ("content-encoding", "identity"),
        ],
        Body::from_stream(ReceiverStream::new(rx)),
    )
        .into_response()
}

async fn publish_node(
    store: Store,
    id: String,
    confirmed: bool,
    update: Option<UpdateNode>,
    headers: HeaderMap,
) -> Response {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let Some(token) = bearer_token(&headers) else {
        return store_error(StoreError::Forbidden);
    };
    let actor = match store
        .check_server_access(token, &id, ServerAccess::Manage)
        .await
    {
        Ok(actor) => actor,
        Err(e) => return store_error(e),
    };
    let row = match store.server(&id).await {
        Ok(row) => row,
        Err(e) => return store_error(e),
    };
    if !confirmed || row.host_key_confirmed == 0 || row.host_key_fingerprint.trim().is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "node_install_confirmation_required",
        );
    }
    let Ok(slot) = SLOTS.try_acquire() else {
        return login::limited(Duration::from_secs(10), "node_install_busy");
    };
    let Some(guard) = probes::Guard::acquire(&id) else {
        return login::limited(Duration::from_secs(10), "probe_busy");
    };
    let offline = matches!(update, Some(UpdateNode::Offline { .. }));
    let rolling = matches!(update, Some(UpdateNode::Rollout { .. }));
    let managed = offline || rolling;
    let unavailable = || {
        error(
            StatusCode::CONFLICT,
            if rolling {
                "node_rollout_unavailable"
            } else {
                "node_offline_unavailable"
            },
        )
    };
    if let Some(UpdateNode::Rollout {
        name,
        host_key_fingerprint,
        ..
    }) = &update
    {
        if row.name != *name || row.host_key_fingerprint != *host_key_fingerprint {
            return unavailable();
        }
    }
    let options = match connection_options(&store, &row, !managed).await {
        Ok(options) => options,
        Err(StoreError::Conflict) if managed => return unavailable(),
        Err(e) => return store_error(e),
    };
    let event = match update {
        None => "server.install_node",
        Some(UpdateNode::Check {}) => "server.check_node_update",
        Some(UpdateNode::Apply { .. }) => "server.update_node",
        Some(UpdateNode::Rollout { .. }) => "server.rollout_node",
        Some(UpdateNode::Offline { .. }) => "server.update_node_offline",
    };
    let server_id = id.clone();
    let operator = actor.clone();
    let audit_event =
        move |outcome: &str, arch: Option<&str>, digest: Option<&str>, previous: Option<&str>| {
            json!({"event":event, "server_id":server_id, "previous_sha256":previous,
                "actor":actor,"arch":arch,"sha256":digest,"outcome":outcome})
        };
    let audit =
        |outcome: &str, arch: Option<&str>, digest: Option<&str>, previous: Option<&str>| {
            audit_event(outcome, arch, digest, previous).to_string()
        };
    // Recheck the original operator after the slow SSH reads. A rollout
    // pauses dispatch only at final admission, never for a stale comparison.
    let admit = async |event: &str, start: bool| {
        if rolling {
            store.admit_worker_rollout(token, &row, start, event).await
        } else if offline {
            store.admit_worker_preparation(token, &row, event).await
        } else {
            store
                .admit_server_action(token, &row, ServerAccess::Manage, event)
                .await
        }
    };
    if let Err(e) = admit(&audit("checking_platform", None, None, None), false).await {
        if managed && matches!(e, StoreError::Conflict) {
            return unavailable();
        }
        return store_error(e);
    }
    let installer = match NodeInstaller::connect(options).await {
        Ok(installer) => installer,
        Err(e) => {
            let (status, code) = install_error(e);
            tracing::warn!(server_id=%id, "node platform check failed");
            if let Err(e) = store.append_audit(&audit(code, None, None, None)).await {
                return store_error(e);
            }
            return error(status, code);
        }
    };
    let arch = installer.arch();
    let binary = async {
        let exe = std::env::current_exe()?;
        bundled_node(exe.parent().context("missing executable directory")?, arch).await
    }
    .await;
    let Ok(binary) = binary else {
        let code = "node_binary_unavailable";
        if let Err(e) = store
            .append_audit(&audit(code, Some(arch.name()), None, None))
            .await
        {
            return store_error(e);
        }
        return error(StatusCode::SERVICE_UNAVAILABLE, code);
    };
    let digest = hex::encode(Sha256::digest(&binary));
    let previous = if let Some(request) = update {
        let comparison = match request {
            UpdateNode::Check {} => installer.checked_digest(&binary).await,
            UpdateNode::Apply { .. } | UpdateNode::Offline { .. } | UpdateNode::Rollout { .. } => {
                installer.installed_digest().await.map(|hash| (hash, None))
            }
        };
        let (installed, prefix) = match comparison {
            Ok(value) => value,
            Err(e) => {
                let (status, code) = install_error(e);
                tracing::warn!(server_id=%id, "node digest check failed");
                if let Err(e) = store
                    .append_audit(&audit(code, Some(arch.name()), Some(&digest), None))
                    .await
                {
                    return store_error(e);
                }
                return error(status, code);
            }
        };
        let checked = |code| audit(code, Some(arch.name()), Some(&digest), Some(&installed));
        if let UpdateNode::Rollout { arch: target, .. } = &request {
            if target != arch.name() {
                if let Err(e) = store.append_audit(&checked("node_update_changed")).await {
                    return store_error(e);
                }
                return error(StatusCode::CONFLICT, "node_update_changed");
            }
        }
        match request {
            UpdateNode::Check {} => {
                if let Err(e) = store
                    .admit_server_action(token, &row, ServerAccess::Manage, &checked("checked"))
                    .await
                {
                    if matches!(e, StoreError::Forbidden) {
                        let _ = store.append_audit(&checked("forbidden")).await;
                    }
                    return store_error(e);
                }
                return Json(NodeUpdateResult::Checked(NodeComparison {
                    arch: arch.name(),
                    resume: prefix
                        .filter(|_| installed != digest)
                        .map(|verified_bytes| NodeResume {
                            verified_bytes,
                            total_bytes: binary.len(),
                        }),
                    installed_sha256: installed,
                    bundled_sha256: digest,
                }))
                .into_response();
            }
            UpdateNode::Apply {
                installed_sha256,
                bundled_sha256,
                ..
            }
            | UpdateNode::Rollout {
                installed_sha256,
                bundled_sha256,
                ..
            }
            | UpdateNode::Offline {
                installed_sha256,
                bundled_sha256,
                ..
            } if installed_sha256 == installed
                && bundled_sha256 == digest
                && installed != digest => {}
            _ => {
                let code = "node_update_changed";
                if let Err(e) = store.append_audit(&checked(code)).await {
                    return store_error(e);
                }
                return error(StatusCode::CONFLICT, code);
            }
        }
        Some(installed)
    } else {
        None
    };
    // Commit admission after the slow SSH reads. There is no await between
    // this commit and spawning the bounded operation that owns the guard.
    let record = |outcome: &str| {
        audit(
            outcome,
            Some(arch.name()),
            Some(&digest),
            previous.as_deref(),
        )
    };
    if let Err(e) = admit(&record("started"), true).await {
        if managed && matches!(e, StoreError::Conflict) {
            let code = if rolling {
                "node_rollout_unavailable"
            } else {
                "node_offline_unavailable"
            };
            if let Err(e) = store.append_audit(&record(code)).await {
                return store_error(e);
            }
            return unavailable();
        }
        if matches!(e, StoreError::Forbidden) {
            let _ = store.append_audit(&record("forbidden")).await;
        }
        return store_error(e);
    }
    let token = token.to_owned();
    node_receipt(
        headers,
        jewel_store::with_request_actor(operator.clone(), async move {
            let _slot = slot;
            let total = binary.len();
            let (mut reused, mut confirmed) = (0, 0);
            let installed = if offline {
                let old = previous
                    .as_deref()
                    .expect("offline requires a checked digest");
                installer.install_offline(&digest, total, old).await
            } else {
                guard.uploading(previous.is_some(), total);
                installer
                    .install_with_receipts(
                        &digest,
                        binary,
                        previous.as_deref(),
                        |prefix, received| {
                            reused = prefix;
                            confirmed = received;
                            guard.received(prefix, received);
                        },
                    )
                    .await
            };
            let (status, code) = match installed {
                Ok(()) if previous.is_some() => (StatusCode::OK, "updated"),
                Ok(()) => (StatusCode::OK, "installed"),
                Err(SshClientError::RemoteExit(86)) if offline => {
                    (StatusCode::CONFLICT, "node_offline_source")
                }
                Err(e @ SshClientError::RemoteExit(74)) => {
                    tracing::warn!(server_id=%id, "node startup check failed");
                    install_error(e)
                }
                Err(e) => install_error(e),
            };
            let mut result =
                audit_event(code, Some(arch.name()), Some(&digest), previous.as_deref());
            if !offline {
                // The last block has no separate acknowledgement. Only successful
                // publication confirms it; the capability probe comes afterwards.
                if status == StatusCode::OK {
                    confirmed = total;
                }
                result["reused_bytes"] = reused.into();
                result["confirmed_bytes"] = confirmed.into();
                result["total_bytes"] = total.into();
            }
            if let Err(e) = store.append_audit(&result.to_string()).await {
                return Err(store_error(e));
            }
            if status != StatusCode::OK {
                if managed {
                    store
                        .check_admin_session(&token)
                        .await
                        .map_err(store_error)?;
                }
                return Err(error(status, code));
            }
            if !offline {
                guard.received(reused, total);
            }
            let result = probes::run(&store, guard, Some(&operator)).await;
            if managed {
                store
                    .check_admin_session(&token)
                    .await
                    .map_err(store_error)?;
            } else {
                store
                    .check_server_access(&token, &id, ServerAccess::Manage)
                    .await
                    .map_err(store_error)?;
            }
            result
        }),
    )
    .await
}

fn valid(host: &str, port: u16) -> bool {
    port != 0
        && !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b))
}

/// Discover an SSH host key without sending credentials. Human superadmin only.
#[utoipa::path(post, path = "/api/v1/servers/identity", operation_id = "server_identity", tag = "Servers", request_body = Target,
    responses((status = 200, body = ServerIdentity), (status = 400, description = "Invalid address or name"),
        (status = 409, description = "Name taken"), (status = 413, description = "Body exceeds 4096 bytes"),
        (status = 422, description = "Invalid request fields"), (status = 502, description = "SSH host key unavailable")))]
pub(super) async fn identity(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<Target>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(target) = match body {
        Ok(target) => target,
        Err(e) => return invalid_body(e),
    };
    if !valid(&target.host, target.port) {
        return error(StatusCode::BAD_REQUEST, "SSH 地址或端口无效。");
    }
    let token = match server_access::admin(&auth, &headers) {
        Ok(token) => token,
        Err(e) => return e,
    };
    if let Err(e) = store
        .check_server_identity(token, target.name.as_deref())
        .await
    {
        return store_error(e);
    }
    match jewel_ssh::host_identity(&target.host, target.port).await {
        Ok(fingerprint) => match store
            .check_server_identity(token, target.name.as_deref())
            .await
        {
            Ok(()) => Json(ServerIdentity { fingerprint }).into_response(),
            Err(e) => store_error(e),
        },
        Err(_) => error(
            StatusCode::BAD_GATEWAY,
            "无法读取服务器身份，请检查地址、端口和 SSH 服务。",
        ),
    }
}

pub(super) fn managed(
    server: SshServer,
    ciphertext: Vec<u8>,
    master: MasterKey,
) -> SshConnectOptions {
    let context = format!("server-key:{}", server.id);
    let revision = ciphertext.clone();
    SshConnectOptions::managed(
        server,
        revision,
        Arc::new(move || {
            let plaintext = master
                .open(&ciphertext, context.as_bytes())
                .map_err(|_| SshClientError::Decryption)?;
            PrivateKey::from_openssh(&plaintext).map_err(|_| SshClientError::Decryption)
        }),
    )
}

pub(super) async fn options(
    store: &Store,
    row: &jewel_store::ServerRecord,
) -> Result<SshConnectOptions, StoreError> {
    connection_options(store, row, true).await
}

pub(super) async fn managed_options(
    store: &Store,
    row: &jewel_store::ServerRecord,
) -> Result<SshConnectOptions, StoreError> {
    connection_options(store, row, false).await
}

async fn connection_options(
    store: &Store,
    row: &jewel_store::ServerRecord,
    allow_legacy: bool,
) -> Result<SshConnectOptions, StoreError> {
    let server = SshServer {
        id: row.id.clone(),
        host: row.host.clone(),
        user: row.user.clone(),
        port: u16::try_from(row.port).map_err(|_| StoreError::InvalidValue("SSH port".into()))?,
        host_key_fingerprint: row.host_key_fingerprint.clone(),
    };
    let scoped = |options: SshConnectOptions| match row.role.as_str() {
        "worker" | "trusted" => options.for_worker(),
        _ => options,
    };
    if let Some(ciphertext) = store.server_key(&row.id).await? {
        return Ok(scoped(managed(
            server,
            ciphertext,
            configured_master_key()?,
        )));
    }
    if !allow_legacy || row.role == "trusted" {
        return Err(StoreError::Conflict);
    }
    let path = std::env::var_os("JEWEL_SSH_PRIVATE_KEY")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            StoreError::InvalidValue("JEWEL_SSH_PRIVATE_KEY is not configured".into())
        })?;
    Ok(scoped(SshConnectOptions::with_default_timeout(
        server,
        path.into(),
    )))
}

fn enrollment_error(e: StoreError) -> Response {
    match e {
        StoreError::NotFound => error(StatusCode::NOT_FOUND, "ssh_key_missing"),
        other => store_error(other),
    }
}

pub(super) async fn create(
    store: Store,
    id: String,
    request: CreateServerRequest,
    login: Login,
    session: &str,
) -> Response {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    let labels = serde_json::to_string(&request.labels).unwrap_or_else(|_| "[]".into());
    let input = request.input(&labels);
    if let Err(e) = Store::validate_server(&input) {
        return store_error(e);
    }
    if !input.host_key_confirmed || !valid(input.host, input.port) {
        return error(StatusCode::BAD_REQUEST, "请核对并确认服务器身份。");
    }
    if let Err(e) = store.check_enrollment(session, &input, None).await {
        return store_error(e);
    }
    let Ok(slot) = SLOTS.try_acquire() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "node_install_busy");
    };
    let Ok(master) = configured_master_key() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "ssh_key_master");
    };
    let mut saved_key = None;
    let bootstrap = match login {
        Login::Password { password } if !password.is_empty() && password.len() <= 4096 => {
            jewel_ssh::Login::Password(password)
        }
        Login::PrivateKey {
            private_key,
            passphrase,
        } => match parse_key(private_key, passphrase).await {
            Ok(key) => jewel_ssh::Login::PrivateKey(Arc::new(key)),
            Err(e) => return e,
        },
        Login::SavedKey { key_id } => {
            let secret = match store.personal_key(session, &key_id, &master).await {
                Ok(key) => key,
                Err(e) => return enrollment_error(e),
            };
            saved_key = Some(key_id);
            let Ok(key) = PrivateKey::from_openssh(&secret) else {
                return store_error(StoreError::Encryption);
            };
            jewel_ssh::Login::PrivateKey(Arc::new(key))
        }
        _ => return error(StatusCode::BAD_REQUEST, "请填写有效的 SSH 登录凭据。"),
    };
    let server = SshServer {
        id: id.clone(),
        host: input.host.into(),
        port: input.port,
        user: input.user.into(),
        host_key_fingerprint: input.host_key_fingerprint.into(),
    };
    let Ok(key) = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519) else {
        return store_error(StoreError::Encryption);
    };
    let Ok(encoded) = key.to_openssh(LineEnding::LF) else {
        return store_error(StoreError::Encryption);
    };
    let Ok(ciphertext) = master.seal(encoded.as_bytes(), format!("server-key:{id}").as_bytes())
    else {
        return store_error(StoreError::Encryption);
    };
    drop(encoded);
    if let Err(e) = store
        .check_enrollment(session, &input, saved_key.as_deref())
        .await
    {
        return enrollment_error(e);
    }
    let connection = match Enrollment::connect(server.clone(), bootstrap, &key).await {
        Ok(session) => session,
        Err(SshClientError::FingerprintMismatch { .. }) => {
            return error(
                StatusCode::CONFLICT,
                "服务器身份已变化，已中止登录，请重新核对。",
            )
        }
        Err(SshClientError::Authentication | SshClientError::PublicKeyRejected) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "SSH 登录失败，请检查用户名、登录方式和凭据。",
            )
        }
        Err(_) => return error(StatusCode::BAD_GATEWAY, "无法连接 SSH 服务器。"),
    };
    drop(key);
    // From the first remote mutation through commit or compensation, the
    // operation must outlive a disconnected HTTP client. Carry the original
    // actor explicitly: Tokio task-local values are not inherited by spawn.
    let actor = match store
        .check_enrollment(session, &input, saved_key.as_deref())
        .await
    {
        Ok(actor) => actor,
        Err(e) => return enrollment_error(e),
    };
    let session = session.to_owned();
    tokio::spawn(jewel_store::with_request_actor(actor, async move {
        let _slot = slot;
        let input = request.input(&labels);
        let result = if connection.install().await.is_err() {
            // The final sync or SSH reply may have failed after rename.
            Err(error(
                StatusCode::BAD_GATEWAY,
                "无法写入专用公钥，请检查用户目录权限。",
            ))
        } else if matches!(
            timeout(
                Duration::from_secs(20),
                LoopbackSession::connect(managed(server, ciphertext.clone(), master))
            )
            .await,
            Ok(Ok(_))
        ) {
            let enrolled = store
                .enroll_server(
                    &session,
                    &id,
                    &input,
                    Some(&ciphertext),
                    saved_key.as_deref(),
                )
                .await;
            // A database failure may have lost the COMMIT receipt. Never
            // remove a key unless a fresh read confirms the ID is absent.
            if matches!(enrolled, Err(StoreError::Database(_)))
                && !matches!(store.server(&id).await, Err(StoreError::NotFound))
            {
                tracing::warn!(server_id=%id, "could not confirm enrollment commit");
                return error(StatusCode::BAD_GATEWAY, "server_registration_unknown");
            }
            enrolled.map_err(enrollment_error)
        } else {
            Err(error(
                StatusCode::BAD_GATEWAY,
                "专用密钥验证失败，请检查服务器是否允许公钥登录。",
            ))
        };
        match result {
            Ok(row) => (StatusCode::CREATED, Json(row)).into_response(),
            Err(response) => {
                if connection.undo().await.is_err() {
                    tracing::warn!(server_id=%id,"could not remove unused enrollment key");
                    return error(StatusCode::BAD_GATEWAY, "server_registration_unknown");
                }
                response
            }
        }
    }))
    .await
    .unwrap_or_else(|_| error(StatusCode::BAD_GATEWAY, "server_registration_unknown"))
}

#[cfg(test)]
mod node_tests {
    use super::*;

    #[tokio::test]
    async fn installation_outlives_disconnected_clients_and_reports_final_status() {
        let mut headers = HeaderMap::new();
        headers.insert("x-jewel-node-receipt", HeaderValue::from_static("1"));
        let (finish, wait) = tokio::sync::oneshot::channel();
        let (done, completed) = tokio::sync::oneshot::channel();
        let response = node_receipt(headers.clone(), async move {
            wait.await.unwrap();
            done.send(()).unwrap();
            Err(error(StatusCode::BAD_GATEWAY, "node_transfer_interrupted"))
        })
        .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(response.headers()["x-accel-buffering"], "no");
        use tokio_stream::StreamExt;
        let mut body = response.into_body().into_data_stream();
        let first = timeout(Duration::from_secs(2), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first, "\n");
        drop(body);
        finish.send(()).unwrap();
        timeout(Duration::from_secs(2), completed)
            .await
            .unwrap()
            .unwrap();

        let refuse = || async { Err(error(StatusCode::CONFLICT, "node_already_exists")) };
        let plain = node_receipt(HeaderMap::new(), refuse()).await;
        assert_eq!(plain.status(), StatusCode::CONFLICT);
        let streamed = node_receipt(headers, refuse()).await;
        let bytes = to_bytes(streamed.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            json!({"status":409,"body":{"error":"node_already_exists"}})
        );
    }

    #[tokio::test]
    async fn select_only_matching_node_images() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut header = [0u8; 64];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        header[18] = 62;
        std::fs::write(root.join("jewel-node"), header).unwrap();
        if std::env::consts::ARCH == "x86_64" {
            assert_eq!(bundled_node(root, NodeArch::X86_64).await.unwrap(), header);
            assert!(bundled_node(root, NodeArch::Aarch64).await.is_err());
        }
        let arm = root.join("jewel-node-aarch64");
        std::fs::write(&arm, header).unwrap();
        assert!(bundled_node(root, NodeArch::Aarch64).await.is_err());
        header[18] = 183;
        std::fs::write(&arm, header).unwrap();
        assert_eq!(bundled_node(root, NodeArch::Aarch64).await.unwrap(), header);
        std::fs::write(root.join("jewel-node-x86_64"), header).unwrap();
        assert!(bundled_node(root, NodeArch::X86_64).await.is_err());
        #[cfg(unix)]
        {
            std::fs::remove_file(&arm).unwrap();
            std::os::unix::fs::symlink(root.join("jewel-node-x86_64"), arm).unwrap();
            assert!(bundled_node(root, NodeArch::Aarch64).await.is_err());
        }
    }
}
