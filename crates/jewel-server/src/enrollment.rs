// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_ssh::{Enrollment, LoopbackSession, SshClientError};
use russh::keys::{self, ssh_key::LineEnding, Algorithm, PrivateKey};
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Login {
    Password {
        password: String,
    },
    PrivateKey {
        private_key: String,
        passphrase: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    host: String,
    port: u16,
}

fn error(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({"error": text}))).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallNode {
    confirm: bool,
}

// Never accept a binary, URL, path or command from the client. The Linux
// release ships the matching executable next to the server in a trusted dir.
async fn bundled_node() -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    const MAX: u64 = 64 * 1024 * 1024;
    let path = std::env::current_exe()?.with_file_name("jewel-node");
    let metadata = tokio::fs::symlink_metadata(&path).await?;
    anyhow::ensure!(metadata.is_file() && metadata.len() <= MAX);
    let mut data = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(MAX + 1)
        .read_to_end(&mut data)
        .await?;
    anyhow::ensure!(data.len() <= MAX as usize && data.starts_with(b"\x7fELF"));
    Ok(data)
}

pub(super) async fn install_node(
    State(store): State<Store>,
    Path(id): Path<String>,
    axum::Extension(auth): axum::Extension<jewel_store::AuthUserRecord>,
    Json(request): Json<InstallNode>,
) -> Response {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let row = match store.server(&id).await {
        Ok(row) => row,
        Err(e) => return store_error(e),
    };
    if !request.confirm || row.host_key_confirmed == 0 || row.host_key_fingerprint.trim().is_empty()
    {
        return error(
            StatusCode::BAD_REQUEST,
            "node_install_confirmation_required",
        );
    }
    let Ok(_slot) = SLOTS.try_acquire() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "node_install_busy");
    };
    let options = match options(&store, &row).await {
        Ok(options) => options,
        Err(e) => return store_error(e),
    };
    let Ok(binary) = bundled_node().await else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "node_binary_unavailable");
    };
    let digest = hex::encode(Sha256::digest(&binary));
    let audit = |outcome: &str| {
        json!({"event":"server.install_node", "server_id":id,
        "actor":auth.user.id,"sha256":digest,"outcome":outcome})
        .to_string()
    };
    if let Err(e) = store.append_audit(&audit("started")).await {
        return store_error(e);
    }
    let result = jewel_ssh::install_node(options, &digest, binary).await;
    let (status, code) = match result {
        Ok(()) => (StatusCode::OK, "installed"),
        Err(SshClientError::FingerprintMismatch { .. }) => (
            StatusCode::CONFLICT,
            "服务器身份已变化，已中止登录，请重新核对。",
        ),
        Err(SshClientError::RemoteExit(73)) => (StatusCode::CONFLICT, "node_already_exists"),
        Err(SshClientError::RemoteExit(74)) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "node_incompatible")
        }
        Err(_) => (StatusCode::BAD_GATEWAY, "node_install_failed"),
    };
    if let Err(e) = store.append_audit(&audit(code)).await {
        return store_error(e);
    }
    if status != StatusCode::OK {
        return error(status, code);
    }
    probe_server(State(store), Path(id)).await.into_response()
}

fn valid(host: &str, port: u16) -> bool {
    port != 0
        && !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b))
}

pub(super) async fn identity(Json(target): Json<Target>) -> Response {
    if !valid(&target.host, target.port) {
        return error(StatusCode::BAD_REQUEST, "SSH 地址或端口无效。");
    }
    match jewel_ssh::host_identity(&target.host, target.port).await {
        Ok(fingerprint) => Json(json!({"fingerprint": fingerprint})).into_response(),
        Err(_) => error(
            StatusCode::BAD_GATEWAY,
            "无法读取服务器身份，请检查地址、端口和 SSH 服务。",
        ),
    }
}

fn managed(server: SshServer, ciphertext: Vec<u8>, master: MasterKey) -> SshConnectOptions {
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
    let server = SshServer {
        id: row.id.clone(),
        host: row.host.clone(),
        user: row.user.clone(),
        port: u16::try_from(row.port).map_err(|_| StoreError::InvalidValue("SSH port".into()))?,
        host_key_fingerprint: row.host_key_fingerprint.clone(),
    };
    if let Some(ciphertext) = store.server_key(&row.id).await? {
        return Ok(managed(server, ciphertext, configured_master_key()?));
    }
    let path = std::env::var_os("JEWEL_SSH_PRIVATE_KEY")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            StoreError::InvalidValue("JEWEL_SSH_PRIVATE_KEY is not configured".into())
        })?;
    Ok(SshConnectOptions::with_default_timeout(server, path.into()))
}

pub(super) async fn create(
    store: Store,
    id: String,
    input: CreateServerInput<'_>,
    login: Login,
    actor: &str,
) -> Response {
    if let Err(e) = Store::validate_server(&input) {
        return store_error(e);
    }
    if !input.host_key_confirmed
        || !valid(input.host, input.port)
        || !matches!(input.role, "worker" | "deploy")
    {
        return error(StatusCode::BAD_REQUEST, "请核对并确认服务器身份。");
    }
    let Ok(master) = configured_master_key() else {
        return store_error(StoreError::InvalidMasterKey);
    };
    let bootstrap = match login {
        Login::Password { password } if !password.is_empty() && password.len() <= 4096 => {
            jewel_ssh::Login::Password(password)
        }
        Login::PrivateKey {
            private_key,
            passphrase,
        } if private_key.len() <= 65536 => {
            let parsed = tokio::task::spawn_blocking(move || {
                keys::decode_secret_key(
                    &private_key,
                    passphrase.as_deref().filter(|p| !p.is_empty()),
                )
            })
            .await;
            let Ok(Ok(key)) = parsed else {
                return error(
                    StatusCode::BAD_REQUEST,
                    "无法读取私钥，请检查密钥格式和口令。",
                );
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
    let connection = match Enrollment::connect(server.clone(), bootstrap, &key).await {
        Ok(session) => session,
        Err(SshClientError::FingerprintMismatch { .. }) => {
            return error(
                StatusCode::CONFLICT,
                "服务器身份已变化，已中止登录，请重新核对。",
            )
        }
        Err(SshClientError::Authentication) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "SSH 登录失败，请检查用户名、登录方式和凭据。",
            )
        }
        Err(_) => return error(StatusCode::BAD_GATEWAY, "无法连接 SSH 服务器。"),
    };
    drop(key);
    if connection.install().await.is_err() {
        return error(
            StatusCode::BAD_GATEWAY,
            "无法写入专用公钥，请检查用户目录权限。",
        );
    }
    let options = managed(server, ciphertext.clone(), master);
    let result = if matches!(
        timeout(Duration::from_secs(20), LoopbackSession::connect(options)).await,
        Ok(Ok(_))
    ) {
        store
            .register_server(&id, &input, Some((&ciphertext, actor)))
            .await
            .map_err(store_error)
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
            }
            response
        }
    }
}
