// SPDX-License-Identifier: GPL-3.0-or-later
//! Authorization codes are exchanged by Jewel. Provider tokens never reach the browser.
use super::*;
use anyhow::ensure;
use axum::Extension;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jewel_store::{OAuthClient, ProviderProfile};
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

const PROVIDERS: [&str; 2] = ["github", "gitee"];

#[derive(Clone, Default)]
pub(super) struct Flows(Arc<Mutex<HashMap<String, Pending>>>);
struct Pending {
    started: Instant,
    provider: ExternalProvider,
    generation: String,
    verifier: String,
    browser: [u8; 32],
    session: Option<[u8; 32]>,
}

fn random() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}
fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}
pub(super) fn name(provider: ExternalProvider) -> &'static str {
    match provider {
        ExternalProvider::Github => "github",
        ExternalProvider::Gitee => "gitee",
    }
}
fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

fn callback(provider: &str) -> Result<String> {
    let base = reqwest::Url::parse(
        config::get()
            .http
            .public_base_url
            .as_deref()
            .context("public URL required")?,
    )?;
    ensure!(
        base.username().is_empty()
            && base.password().is_none()
            && base.path() == "/"
            && base.query().is_none()
            && base.fragment().is_none()
            && base.host_str().is_some()
            && (base.scheme() == "https"
                || (base.scheme() == "http"
                    && matches!(base.host_str(), Some("127.0.0.1" | "[::1]")))),
        "invalid public URL"
    );
    Ok(format!(
        "{}/oauth/{provider}/callback",
        base.origin().ascii_serialization()
    ))
}

async fn actor(store: &Store, headers: &HeaderMap) -> Result<String, Response> {
    match store
        .session_auth_user(bearer_token(headers).unwrap_or_default())
        .await
    {
        Ok(Some(user)) if !user.must_change_password => Ok(user.user.id),
        Ok(_) => Err(StatusCode::FORBIDDEN.into_response()),
        Err(e) => Err(store_error(e)),
    }
}

pub(super) async fn providers(State(store): State<Store>) -> Response {
    listing(&store, false).await
}
pub(super) async fn settings(State(store): State<Store>, headers: HeaderMap) -> Response {
    if let Err(e) = superadmin_id(&store, &headers).await {
        return e;
    }
    listing(&store, true).await
}
async fn listing(store: &Store, admin: bool) -> Response {
    let mut items = vec![];
    for provider in PROVIDERS {
        let client = match store.oauth_client(provider).await {
            Ok(c) => c,
            Err(e) => return store_error(e),
        };
        let url = callback(provider).ok();
        if admin {
            items.push(
                json!({"provider":provider,"callback":url,"client_id":client.map(|c|c.client_id)}),
            );
        } else if url.is_some() && client.is_some() {
            items.push(json!(provider));
        }
    }
    Json(json!({"items":items})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Configuration {
    enabled: bool,
    client_id: Option<String>,
    client_secret: Option<String>,
}
pub(super) async fn configure(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Json(input): Json<Configuration>,
) -> Response {
    let actor = match superadmin_id(&store, &headers).await {
        Ok(a) => a,
        Err(e) => return e,
    };
    if !PROVIDERS.contains(&provider.as_str()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let key;
    let credentials = if input.enabled {
        let (Some(client), Some(secret)) =
            (input.client_id.as_deref(), input.client_secret.as_deref())
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if callback(&provider).is_err()
            || client.trim().is_empty()
            || client.len() > 256
            || secret.trim().is_empty()
            || secret.len() > 4096
        {
            return error(
                StatusCode::BAD_REQUEST,
                "请检查应用凭据和实例的 HTTPS 回调地址",
            );
        }
        key = match configured_master_key() {
            Ok(k) => k,
            Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "请先配置实例主密钥"),
        };
        Some((client, secret, &key))
    } else {
        None
    };
    match store.configure_oauth(&actor, &provider, credentials).await {
        Ok(()) => Json(json!({"ok":true})).into_response(),
        Err(e) => store_error(e),
    }
}

pub(super) async fn links(State(store): State<Store>, headers: HeaderMap) -> Response {
    let actor = match actor(&store, &headers).await {
        Ok(a) => a,
        Err(e) => return e,
    };
    match store.oauth_links(&actor).await {
        Ok(items) => Json(json!({"items":items})).into_response(),
        Err(e) => store_error(e),
    }
}
pub(super) async fn unlink(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(provider): Path<String>,
) -> Response {
    let actor = match actor(&store, &headers).await {
        Ok(a) => a,
        Err(e) => return e,
    };
    match store.unlink_oauth(&actor, &provider).await {
        Ok(()) => Json(json!({"ok":true})).into_response(),
        Err(e) => store_error(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Intent {
    Login,
    Link,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    provider: ExternalProvider,
    intent: Intent,
}
pub(super) async fn start(
    State(store): State<Store>,
    Extension(flows): Extension<Flows>,
    headers: HeaderMap,
    Json(input): Json<Start>,
) -> Response {
    let provider = input.provider;
    let session = match input.intent {
        Intent::Link => {
            if let Err(e) = actor(&store, &headers).await {
                return e;
            }
            bearer_token(&headers).map(digest)
        }
        Intent::Login if headers.contains_key(header::AUTHORIZATION) => {
            return StatusCode::CONFLICT.into_response()
        }
        Intent::Login => None,
    };
    let Ok(Some(client)) = store.oauth_client(name(provider)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(redirect) = callback(name(provider)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let state = random();
    let verifier = random();
    let browser = random();
    let challenge = URL_SAFE_NO_PAD.encode(digest(&verifier));
    let Ok(url) = jewel_core::build_oauth_authorization_url(
        provider,
        &client.client_id,
        &redirect,
        &state,
        &challenge,
        false,
    ) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut flows = flows.0.lock().unwrap();
    flows.retain(|_, v| v.started.elapsed() < Duration::from_secs(600));
    if flows.len() >= 1024 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    flows.insert(
        state,
        Pending {
            started: Instant::now(),
            provider,
            generation: client.generation,
            verifier,
            browser: digest(&browser),
            session,
        },
    );
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"url":url,"browser":browser})),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Finish {
    provider: ExternalProvider,
    state: String,
    code: String,
    browser: String,
}
impl Flows {
    fn take(&self, input: &Finish, session: Option<&str>) -> Option<Pending> {
        let mut flows = self.0.lock().unwrap();
        let pending = flows.get(&input.state)?;
        if pending.provider != input.provider
            || pending.session != session.map(digest)
            || pending.started.elapsed() >= Duration::from_secs(600)
            || !constant_time_equal(&pending.browser, &digest(&input.browser))
            || input.code.is_empty()
            || input.code.len() > 2048
        {
            return None;
        }
        flows.remove(&input.state)
    }
}
pub(super) async fn finish(
    State(store): State<Store>,
    Extension(flows): Extension<Flows>,
    headers: HeaderMap,
    Json(input): Json<Finish>,
) -> Response {
    let session = bearer_token(&headers);
    let Some(flow) = flows.take(&input, session) else {
        return error(
            StatusCode::BAD_REQUEST,
            "授权已失效，请在原浏览器重新发起授权",
        );
    };
    let provider = name(flow.provider);
    let Ok(Some(client)) = store.oauth_client(provider).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if client.generation != flow.generation {
        return StatusCode::CONFLICT.into_response();
    }
    let Ok(Ok(profile)) = timeout(
        Duration::from_secs(25),
        exchange(&client, &flow, &input.code),
    )
    .await
    else {
        return error(
            StatusCode::BAD_GATEWAY,
            "无法向提供方确认身份，请检查授权或应用配置",
        );
    };
    match store
        .finish_oauth(provider, &flow.generation, profile, session)
        .await
    {
        Ok(token) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"token":token})),
        )
            .into_response(),
        Err(StoreError::NotFound) => error(
            StatusCode::FORBIDDEN,
            "请先登录本地账号，在个人设置中关联此账号",
        ),
        Err(StoreError::Conflict) => error(StatusCode::CONFLICT, "账号已关联或提供方配置已变更"),
        Err(e) => store_error(e),
    }
}

async fn json_response<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T> {
    let mut response = request.send().await?;
    ensure!(response.status().is_success(), "provider rejected request");
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 256 * 1024,
            "response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}
#[derive(Deserialize)]
struct User {
    id: u64,
    login: String,
    email: Option<String>,
    email_verified: Option<bool>,
}
#[derive(Deserialize)]
struct Email {
    email: String,
    verified: bool,
}

// Scoped to forge calls. An isolated instance can use a local CONNECT gateway
// and private trust root without changing system DNS or global TLS settings.
pub(super) fn transport() -> Result<Option<(String, PathBuf)>> {
    let Some(path) = std::env::var_os("JEWEL_FORGE_CA") else {
        return Ok(None);
    };
    let addr: std::net::SocketAddr = std::env::var("JEWEL_FORGE_PROXY")?.parse()?;
    ensure!(
        addr.ip().is_loopback() && addr.port() != 0,
        "expected a loopback proxy"
    );
    Ok(Some((
        format!("http://{addr}"),
        std::fs::canonicalize(path)?,
    )))
}

pub(super) fn http_client() -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
        .user_agent("Jewel/0.1")
        .timeout(Duration::from_secs(10));
    if let Some((proxy, ca)) = transport()? {
        builder = builder
            .proxy(reqwest::Proxy::https(proxy)?)
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(ca)?)?);
    }
    Ok(builder.build()?)
}

async fn exchange(client: &OAuthClient, flow: &Pending, code: &str) -> Result<ProviderProfile> {
    let provider = flow.provider;
    let name = name(provider);
    let redirect = callback(name)?;
    let secret = client.secret(name, &configured_master_key()?)?;
    let http = http_client()?;
    let token: Token = json_response(
        http.post(provider.token_endpoint())
            .header(header::ACCEPT, "application/json")
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client.client_id),
                ("client_secret", &secret),
                ("code", code),
                ("redirect_uri", &redirect),
                ("code_verifier", &flow.verifier),
            ]),
    )
    .await?;
    ensure!(!token.access_token.is_empty(), "missing token");
    let root = match provider {
        ExternalProvider::Github => "https://api.github.com",
        ExternalProvider::Gitee => "https://gitee.com/api/v5",
    };
    let get = |path: &str| {
        http.get(format!("{root}{path}"))
            .bearer_auth(&token.access_token)
            .header(header::ACCEPT, "application/json")
    };
    let user: User = json_response(get("/user")).await?;
    ensure!(
        user.id > 0
            && !user.login.is_empty()
            && user.login.len() <= 100
            && user
                .login
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_' | b'.')),
        "invalid identity"
    );
    let mut emails = Vec::new();
    if provider == ExternalProvider::Github {
        let rows: Vec<Email> = json_response(get("/user/emails?per_page=100")).await?;
        emails.extend(rows.into_iter().filter(|r| r.verified).map(|r| r.email));
        emails.push(format!(
            "{}+{}@users.noreply.github.com",
            user.id, user.login
        ));
        emails.push(format!("{}@users.noreply.github.com", user.login));
    } else if user.email_verified == Some(true) {
        emails.extend(user.email);
    }
    emails.retain(|e| e.len() <= 254 && e.contains('@') && !e.chars().any(char::is_whitespace));
    Ok(ProviderProfile {
        external_id: user.id.to_string(),
        login: user.login,
        verified_emails: emails,
    })
}
