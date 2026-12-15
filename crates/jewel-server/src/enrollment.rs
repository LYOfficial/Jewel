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
    SavedKey {
        key_id: String,
    },
}

type Session = Option<axum::Extension<jewel_store::AuthUserRecord>>;

fn owner(auth: &Session) -> Option<&str> {
    auth.as_ref()
        .filter(|a| a.user.kind == "human" && !a.must_change_password)
        .map(|a| a.user.id.as_str())
}

pub(super) async fn list_keys(State(store): State<Store>, auth: Session) -> Response {
    let Some(user) = owner(&auth) else {
        return error(StatusCode::FORBIDDEN, "ssh_key_session");
    };
    match store.personal_keys(user).await {
        Ok(items) => (
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(json!({"items":items,"enabled":configured_master_key().is_ok()})),
        )
            .into_response(),
        Err(e) => store_error(e),
    }
}

pub(super) async fn remove_key(
    State(store): State<Store>,
    auth: Session,
    Path(id): Path<String>,
) -> Response {
    let Some(user) = owner(&auth) else {
        return error(StatusCode::FORBIDDEN, "ssh_key_session");
    };
    match store.remove_personal_key(user, &id).await {
        Ok(()) => Json(json!({"removed":true})).into_response(),
        Err(StoreError::NotFound) => error(StatusCode::NOT_FOUND, "ssh_key_missing"),
        Err(e) => store_error(e),
    }
}

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum KeyInput {
    Generate {
        title: String,
    },
    Import {
        title: String,
        private_key: String,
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

pub(super) async fn save_key(
    State(store): State<Store>,
    auth: Session,
    Json(input): Json<KeyInput>,
) -> Response {
    let Some(user) = owner(&auth) else {
        return error(StatusCode::FORBIDDEN, "ssh_key_session");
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
        .save_personal_key(user, title, &fp, &public, secret.as_bytes(), &master)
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
        return error(StatusCode::SERVICE_UNAVAILABLE, "ssh_key_master");
    };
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
            let secret = match store.personal_key(actor, &key_id, &master).await {
                Ok(key) => key,
                Err(StoreError::NotFound) => {
                    return error(StatusCode::NOT_FOUND, "ssh_key_missing")
                }
                Err(e) => return store_error(e),
            };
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
