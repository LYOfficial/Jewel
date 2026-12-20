// SPDX-License-Identifier: GPL-3.0-or-later
//! Admin-only offboarding. An interrupted remote edit remains fenced until a
//! fresh SSH connection to the pinned host explicitly rejects the old key.
use super::*;
use jewel_ssh::{Enrollment, Login, SshClientError};
use jewel_store::Revocation;
use russh::keys::{HashAlg, PrivateKey};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::sync::RwLock;

// Keep SSH operations fenced even if cancellation frees a slot before the
// session closes. Durable scheduling checks still run inside BEGIN IMMEDIATE.
fn gate(id: &str) -> Arc<RwLock<()>> {
    static GATES: LazyLock<Mutex<HashMap<String, Weak<RwLock<()>>>>> =
        LazyLock::new(Mutex::default);
    let mut gates = GATES.lock().unwrap();
    if let Some(gate) = gates.get(id).and_then(Weak::upgrade) {
        return gate;
    }
    gates.retain(|_, gate| gate.strong_count() > 0);
    let gate = Arc::new(RwLock::new(()));
    gates.insert(id.to_owned(), Arc::downgrade(&gate));
    gate
}

pub(super) fn access(id: &str) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
    gate(id).try_read_owned().ok()
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ServerRevocationRequest)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Check {},
    Disable {
        confirm: bool,
        name: String,
        expected: Preview,
    },
    Apply {
        confirm: bool,
        expected: Preview,
    },
}

#[derive(Deserialize, Serialize, PartialEq, utoipa::ToSchema)]
#[schema(as = ServerRevocationPreview)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    host_key: String,
    key: String,
    pending: bool,
    #[schema(minimum = 0)]
    archives: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum ServerRevocationReceipt {
    Check(Preview),
    Disabled {
        #[schema(pattern = "^disabled_local$")]
        phase: &'static str,
        key: String,
    },
    Removed {
        #[schema(pattern = "^revoked$")]
        phase: &'static str,
        key: String,
    },
}

fn conflict(code: &str) -> Response {
    api_error::response(StatusCode::CONFLICT, code)
}

fn db_error(e: StoreError) -> Response {
    match e {
        StoreError::InvalidTransition(code) => conflict(&code),
        StoreError::Conflict => conflict("revoke_changed"),
        StoreError::NotFound => conflict("revoke_unavailable"),
        _ => store_error(e),
    }
}

fn remote(e: SshClientError) -> Response {
    match e {
        SshClientError::RemoteExit(79) | SshClientError::PublicKeyRejected => {
            conflict("revoke_inspect")
        }
        SshClientError::FingerprintMismatch { .. } => {
            conflict("服务器身份已变化，已中止登录，请重新核对。")
        }
        _ => api_error::response(StatusCode::BAD_GATEWAY, "revoke_connection"),
    }
}

/// Superadmin only. Echo the checked preview to disable locally or remove the dedicated SSH key.
#[utoipa::path(post, path = "/api/v1/servers/{id}/revoke", operation_id = "revoke_server", tag = "Servers",
    request_body = Action, responses((status = 200, body = ServerRevocationReceipt),
        (status = 409, description = "Unavailable, blocked, changed or needs inspection"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid removal request"),
        (status = 429, description = "Host busy"), (status = 502, description = "SSH verification interrupted; check again")))]
pub(super) async fn handle(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> Response {
    let mut response = match server_access::admin(&auth, &headers) {
        Ok(token) => revoke(&store, &id, token, action)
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

async fn revoke(
    store: &Store,
    id: &str,
    token: &str,
    action: Action,
) -> Result<Response, Response> {
    let busy = || api_error::response(StatusCode::TOO_MANY_REQUESTS, "revoke_busy");
    let _guard = probes::Guard::acquire(id).ok_or_else(busy)?;
    let row = store.server(id).await.map_err(db_error)?;
    if row.host_key_confirmed != 1 || row.host_key_fingerprint.is_empty() {
        return Err(conflict("revoke_unavailable"));
    }
    let state = store
        .server_rotation(id, token, true)
        .await
        .map_err(db_error)?;
    if state.other.is_some() {
        return Err(conflict("revoke_rotation"));
    }
    let master = configured_master_key().map_err(store_error)?;
    let mut bytes = master
        .open(&state.current, format!("server-key:{id}").as_bytes())
        .map_err(store_error)?;
    let key = PrivateKey::from_openssh(&bytes);
    bytes.fill(0);
    let key = Arc::new(key.map_err(|_| store_error(StoreError::Encryption))?);
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let transition = |step| store.revoke_server(token, &row, &state.current, &fingerprint, step);
    let pending = row.status == "revoking";
    let archives = transition(Revocation::Check).await.map_err(db_error)?;
    let preview = Preview {
        host_key: row.host_key_fingerprint.clone(),
        key: fingerprint.clone(),
        pending,
        archives,
    };
    match action {
        Action::Check {} => {
            return Ok(Json(ServerRevocationReceipt::Check(preview)).into_response())
        }
        Action::Disable {
            confirm: true,
            name,
            expected,
        } if !pending && name == row.name && expected == preview => {
            // Exclude active SSH users without dialing the unavailable host.
            // The durable fence retains the envelope for a later Apply.
            let _exclusive = gate(id).try_write_owned().map_err(|_| busy())?;
            transition(Revocation::Disable { archives })
                .await
                .map_err(db_error)?;
            return Ok(Json(ServerRevocationReceipt::Disabled {
                phase: "disabled_local",
                key: fingerprint,
            })
            .into_response());
        }
        Action::Apply {
            confirm: true,
            expected,
        } if expected == preview => (),
        _ => return Err(conflict("revoke_changed")),
    }
    let server = SshServer {
        id: id.into(),
        host: row.host.clone(),
        port: u16::try_from(row.port).map_err(|_| conflict("revoke_unavailable"))?,
        user: row.user.clone(),
        host_key_fingerprint: row.host_key_fingerprint.clone(),
    };
    let login = || Enrollment::connect(server.clone(), Login::PrivateKey(key.clone()), &key);
    let session = login().await;
    let _exclusive = gate(id).try_write_owned().map_err(|_| busy())?;
    match session {
        Ok(session) => {
            // Commit the fence after authenticating and before the first edit.
            transition(if pending {
                Revocation::Retry
            } else {
                Revocation::Start { archives }
            })
            .await
            .map_err(db_error)?;
            session.undo().await.map_err(remote)?;
        }
        Err(SshClientError::PublicKeyRejected) if pending => (),
        Err(e) => return Err(remote(e)),
    }
    match login().await {
        Err(SshClientError::PublicKeyRejected) => (),
        Ok(_) => return Err(conflict("revoke_inspect")),
        Err(e) => return Err(remote(e)),
    }
    transition(Revocation::Finish).await.map_err(db_error)?;
    Ok(Json(ServerRevocationReceipt::Removed {
        phase: "revoked",
        key: fingerprint,
    })
    .into_response())
}

#[test]
fn ssh_session_excludes_only_its_own_host_until_the_last_reader_closes() {
    let first = access("machine").unwrap();
    let second = access("machine").unwrap();
    drop(first);
    assert!(gate("machine").try_write_owned().is_err());
    drop(second);
    let writer = gate("machine").try_write_owned().unwrap();
    assert!(access("machine").is_none());
    assert!(access("other").is_some());
    drop(writer);
    assert!(access("machine").is_some());
}
