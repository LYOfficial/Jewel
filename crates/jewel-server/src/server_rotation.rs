// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit, resumable SSH key rotation. No request accepts key material.
use super::*;
use jewel_ssh::{Enrollment, LoopbackSession, SshClientError};
use russh::keys::{ssh_key::LineEnding, Algorithm, HashAlg, PrivateKey};
use std::sync::Arc;

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = KeyRotationRequest)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Check {},
    Apply {
        confirm: bool,
        previous: String,
        next: Option<String>,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum KeyRotationReceipt {
    Ready {
        previous: String,
        #[schema(schema_with = null_key)]
        next: (),
    },
    Staging {
        previous: String,
        next: String,
    },
    Retiring {
        previous: String,
        next: String,
    },
    Completed {
        previous: String,
        next: String,
    },
}

fn null_key() -> utoipa::openapi::schema::Object {
    use utoipa::openapi::schema::{Object, Type};
    Object::with_type(Type::Null)
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error":code}))).into_response()
}

fn remote(e: SshClientError) -> Response {
    match e {
        SshClientError::FingerprintMismatch { .. } => error(
            StatusCode::CONFLICT,
            "服务器身份已变化，已中止登录，请重新核对。",
        ),
        SshClientError::RemoteExit(79) => error(StatusCode::CONFLICT, "rotation_inspect"),
        _ => error(StatusCode::BAD_GATEWAY, "rotation_pending"),
    }
}

fn fingerprint(key: &PrivateKey) -> String {
    key.public_key().fingerprint(HashAlg::Sha256).to_string()
}

/// Check or rotate the dedicated SSH key as a host manager. Confirm the checked pair.
#[utoipa::path(post, path = "/api/v1/servers/{id}/key-rotation", operation_id = "rotate_server_key", tag = "Servers",
    request_body = Action, responses((status = 200, body = KeyRotationReceipt),
        (status = 404, description = "Unknown server"), (status = 409, description = "Key unavailable, changed or needs inspection"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid rotation request"),
        (status = 429, description = "Host busy"), (status = 502, description = "Check the last committed phase before resuming")))]
pub(super) async fn handle(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    axum::Extension(proxy): axum::Extension<proxy::Control>,
    Json(action): Json<Action>,
) -> Response {
    let mut response = match server_access::member_session(&auth, &headers) {
        Ok(session) => rotate(&store, &id, session, proxy, action)
            .await
            .unwrap_or_else(|e| e),
        Err(e) => e,
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn rotate(
    store: &Store,
    id: &str,
    session: &str,
    proxy: proxy::Control,
    action: Action,
) -> Result<Response, Response> {
    let _guard = probes::Guard::acquire(id)
        .ok_or_else(|| error(StatusCode::TOO_MANY_REQUESTS, "probe_busy"))?;
    let row = store.server(id).await.map_err(store_error)?;
    let changed = || error(StatusCode::CONFLICT, "rotation_changed");
    let unavailable = || error(StatusCode::CONFLICT, "rotation_unavailable");
    if row.host_key_confirmed != 1
        || row.host_key_fingerprint.trim().is_empty()
        || row.status == "revoking"
    {
        return Err(unavailable());
    }
    let db_error = |e| match e {
        StoreError::Conflict => changed(),
        StoreError::NotFound => unavailable(),
        other => store_error(other),
    };
    let mut state = store
        .server_rotation(id, session, false)
        .await
        .map_err(db_error)?;
    let master = configured_master_key().map_err(store_error)?;
    let aad = format!("server-key:{id}");
    let decode = |blob: &[u8]| {
        let mut bytes = master.open(blob, aad.as_bytes()).map_err(store_error)?;
        let key = PrivateKey::from_openssh(&bytes);
        bytes.fill(0);
        key.map(Arc::new)
            .map_err(|_| store_error(StoreError::Encryption))
    };
    let (old, replacement) = if state.promoted {
        (
            state.other.as_deref().ok_or_else(changed)?,
            Some(state.current.as_slice()),
        )
    } else {
        (state.current.as_slice(), state.other.as_deref())
    };
    let old = decode(old)?;
    let previous = fingerprint(&old);
    let candidate = replacement.map(decode).transpose()?;
    let next = candidate.as_deref().map(fingerprint);
    match action {
        Action::Check {} => {
            return Ok(Json(match next {
                None => KeyRotationReceipt::Ready { previous, next: () },
                Some(next) if state.promoted => KeyRotationReceipt::Retiring { previous, next },
                Some(next) => KeyRotationReceipt::Staging { previous, next },
            })
            .into_response())
        }
        Action::Apply {
            confirm: true,
            previous: expected,
            next: pending,
        } if expected == previous && pending == next => (),
        _ => return Err(changed()),
    }
    let server = SshServer {
        id: id.into(),
        host: row.host.clone(),
        port: u16::try_from(row.port).map_err(|_| unavailable())?,
        user: row.user.clone(),
        host_key_fingerprint: row.host_key_fingerprint.clone(),
    };
    let encryption = || store_error(StoreError::Encryption);
    let new = match candidate {
        Some(key) => key,
        None => {
            let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
                .map_err(|_| encryption())?;
            let encoded = key.to_openssh(LineEnding::LF).map_err(|_| encryption())?;
            let ciphertext = master
                .seal(encoded.as_bytes(), aad.as_bytes())
                .map_err(store_error)?;
            drop(encoded);
            store
                .advance_rotation(
                    session,
                    &row,
                    &state,
                    Some(&ciphertext),
                    &previous,
                    &fingerprint(&key),
                )
                .await
                .map_err(db_error)?;
            state.other = Some(ciphertext);
            Arc::new(key)
        }
    };
    let next = fingerprint(&new);
    if !state.promoted {
        let edit = Enrollment::prepare_rotation(server.clone(), old.clone(), new.clone(), false)
            .await
            .map_err(remote)?;
        store
            .authorize_key_edit(session, &row, &state)
            .await
            .map_err(db_error)?;
        edit.apply().await.map_err(remote)?;
        let options = enrollment::managed(
            server.clone(),
            state.other.clone().ok_or_else(changed)?,
            master.clone(),
        );
        timeout(Duration::from_secs(20), LoopbackSession::connect(options))
            .await
            .map_err(|_| remote(SshClientError::Timeout))?
            .map_err(remote)?;
        store
            .advance_rotation(session, &row, &state, None, &previous, &next)
            .await
            .map_err(db_error)?;
        std::mem::swap(
            &mut state.current,
            state.other.as_mut().ok_or_else(changed)?,
        );
        state.promoted = true;
    }
    if let Some(manager) = proxy.filter(|_| row.role == "deploy") {
        manager
            .reload()
            .await
            .map_err(|_| error(StatusCode::BAD_GATEWAY, "rotation_pending"))?;
    }
    let edit = Enrollment::prepare_rotation(server.clone(), old, new, true)
        .await
        .map_err(remote)?;
    store
        .authorize_key_edit(session, &row, &state)
        .await
        .map_err(db_error)?;
    edit.apply().await.map_err(remote)?;
    // An alternate AuthorizedKeysFile or external key provider can still
    // accept the retired key. Only an explicit authentication refusal counts.
    let retired = enrollment::managed(
        server.clone(),
        state.other.clone().ok_or_else(changed)?,
        master.clone(),
    );
    match timeout(Duration::from_secs(20), LoopbackSession::connect(retired)).await {
        Ok(Err(SshClientError::PublicKeyRejected)) => (),
        Ok(Ok(_)) => return Err(error(StatusCode::CONFLICT, "rotation_inspect")),
        Ok(Err(e)) => return Err(remote(e)),
        Err(_) => return Err(remote(SshClientError::Timeout)),
    }
    let active = enrollment::managed(server, state.current.clone(), master);
    timeout(Duration::from_secs(20), LoopbackSession::connect(active))
        .await
        .map_err(|_| remote(SshClientError::Timeout))?
        .map_err(remote)?;
    store
        .advance_rotation(session, &row, &state, None, &previous, &next)
        .await
        .map_err(db_error)?;
    Ok(Json(KeyRotationReceipt::Completed { previous, next }).into_response())
}
