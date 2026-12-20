// SPDX-License-Identifier: GPL-3.0-or-later
//! Authorization codes are exchanged by Jewel. Provider tokens never reach the browser.
use super::*;
use anyhow::ensure;
use axum::Extension;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jewel_store::imports::{Grant, GrantToken, ImportAuthorization};
use jewel_store::{OAuthClient, ProviderProfile};
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

const PROVIDERS: [&str; 2] = ["github", "gitee"];

pub(super) async fn expire_grants(store: Store) {
    loop {
        if store.expire_import_grants().await.is_err() {
            tracing::warn!("import authorization cleanup unavailable");
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

#[derive(Clone, Default)]
pub(super) struct Flows(Arc<Mutex<HashMap<String, Pending>>>);
struct Pending {
    started: Instant,
    provider: ExternalProvider,
    generation: String,
    verifier: String,
    browser: [u8; 32],
    session: Option<([u8; 32], jewel_store::OAuthLinkPin)>,
    import_history: Option<bool>,
    register: bool,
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
    api_error::response(status, message)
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

fn failure(e: StoreError) -> Response {
    match e {
        StoreError::Conflict => error(StatusCode::CONFLICT, "账号已关联或提供方配置已变更"),
        StoreError::Database(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        other => store_error(other),
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct OAuthProviders {
    #[schema(value_type = Vec<ExternalProvider>)]
    items: Vec<String>,
    /// Enabled providers configured for invitation-only registration, when present.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schema(value_type = Vec<ExternalProvider>, required = false)]
    registration: Vec<String>,
}

fn invitations(provider: &str) -> impl Iterator<Item = &'static config::Invitation> + '_ {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok();
    config::get()
        .oauth
        .invitations
        .iter()
        .filter(move |invite| {
            invite.provider == provider
                && now.is_some_and(|time| time.as_secs() < invite.expires_at as u64)
        })
}

/// Enabled providers with a usable callback. The invitation list stays private.
#[utoipa::path(get, path="/api/v1/oauth/providers", operation_id="oauth_providers", tag="OAuth",
    responses((status=200, body=OAuthProviders)))]
pub(super) async fn providers(State(store): State<Store>) -> Result<Response, Response> {
    let mut items = store.enabled_oauth().await.map_err(failure)?;
    items.retain(|provider| callback(provider).is_ok());
    let registration = items
        .iter()
        .filter(|p| invitations(p).next().is_some())
        .cloned()
        .collect();
    Ok(private_json(OAuthProviders {
        items,
        registration,
    }))
}

#[derive(Serialize, utoipa::ToSchema)]
struct OAuthSetting {
    #[schema(value_type = ExternalProvider)]
    provider: String,
    #[schema(required = true)]
    callback: Option<String>,
    #[schema(required = true)]
    client_id: Option<String>,
    revision: String,
}

/// Superadmin only. Read both providers in one snapshot, without secrets.
#[utoipa::path(get, path="/api/v1/admin/oauth", operation_id="oauth_settings", tag="OAuth",
    responses((status=200, body=openapi::Items<OAuthSetting>)))]
pub(super) async fn settings(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let items = store
        .oauth_settings(session)
        .await
        .map_err(failure)?
        .into_iter()
        .map(|(provider, client_id, revision)| OAuthSetting {
            callback: callback(&provider).ok(),
            provider,
            client_id,
            revision,
        })
        .collect();
    Ok(private_json(openapi::Items { items }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = OAuthConfiguration)]
#[serde(deny_unknown_fields)]
pub(super) struct Configuration {
    expected_revision: String,
    enabled: bool,
    client_id: Option<String>,
    #[schema(write_only)]
    client_secret: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct OAuthConfigured {
    ok: bool,
    provider: String,
    enabled: bool,
    revision: String,
}

/// Replace application credentials or disable login using the displayed revision.
#[utoipa::path(post, path="/api/v1/admin/oauth/{provider}", operation_id="configure_oauth", tag="OAuth", request_body=Configuration,
    responses((status=200,body=OAuthConfigured),(status=400),(status=404),(status=409),(status=413),(status=422),(status=500),(status=503)))]
pub(super) async fn configure(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Json(input): Json<Configuration>,
) -> Response {
    let session = match server_access::admin(&auth, &headers) {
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
    } else if input.client_id.is_some() || input.client_secret.is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    } else {
        None
    };
    match store
        .configure_oauth(session, &provider, &input.expected_revision, credentials)
        .await
    {
        Ok(revision) => private_json(OAuthConfigured {
            ok: true,
            provider,
            enabled: input.enabled,
            revision,
        }),
        Err(e) => failure(e),
    }
}

/// List the caller's verified external identities, including disabled providers.
#[utoipa::path(get, path="/api/v1/external-identities", operation_id="oauth_links", tag="OAuth",
    responses((status=200,body=openapi::Items<jewel_store::OAuthLink>)))]
pub(super) async fn links(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let items = store.oauth_links(session).await.map_err(failure)?;
    Ok(private_json(openapi::Items { items }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OAuthUnlink {
    expected_revision: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct OAuthUnlinked {
    ok: bool,
    provider: String,
    removed_revision: String,
}

/// Remove this link and its aliases, retaining a sign-in method.
#[utoipa::path(post, path="/api/v1/external-identities/{provider}/unlink", operation_id="unlink_oauth", tag="OAuth", request_body=OAuthUnlink,
    responses((status=200,body=OAuthUnlinked),(status=404),(status=409),(status=413),(status=422),(status=500)))]
pub(super) async fn unlink(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Json(input): Json<OAuthUnlink>,
) -> Result<Response, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    if !PROVIDERS.contains(&provider.as_str()) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    store
        .unlink_oauth(session, &provider, &input.expected_revision)
        .await
        .map_err(failure)?;
    Ok(private_json(OAuthUnlinked {
        ok: true,
        provider,
        removed_revision: input.expected_revision,
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = OAuthIntent)]
#[serde(rename_all = "lowercase")]
enum Intent {
    Login,
    Register,
    Link,
    Import,
}
#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = OAuthStart)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    provider: ExternalProvider,
    intent: Intent,
    /// Required only for repository authorization. Controls discussion access.
    history: Option<bool>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct OAuthRedirect {
    url: String,
    browser: String,
}

/// Login and invited registration omit Authorization. Link and import require the original session; import requires an existing link.
#[utoipa::path(post, path="/api/v1/oauth/start", operation_id="start_oauth", tag="OAuth", request_body=Start,
    responses((status=200,body=OAuthRedirect),(status=400),(status=403),(status=404),(status=409),(status=413),(status=422),(status=429),(status=503)))]
pub(super) async fn start(
    State(store): State<Store>,
    Extension(flows): Extension<Flows>,
    headers: HeaderMap,
    Json(input): Json<Start>,
) -> Response {
    let provider = input.provider;
    let register = matches!(input.intent, Intent::Register);
    if matches!(input.intent, Intent::Import) != input.history.is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let session = match input.intent {
        Intent::Link | Intent::Import => {
            let Some(token) = bearer_token(&headers) else {
                return StatusCode::FORBIDDEN.into_response();
            };
            match store.oauth_link_pin(token, name(provider)).await {
                Ok(pin) if input.history.is_some() && pin.external_id().is_none() => {
                    return StatusCode::FORBIDDEN.into_response();
                }
                Ok(pin) => Some((digest(token), pin)),
                Err(e) => return failure(e),
            }
        }
        Intent::Login | Intent::Register if headers.contains_key(header::AUTHORIZATION) => {
            return StatusCode::CONFLICT.into_response()
        }
        Intent::Register if invitations(name(provider)).next().is_none() => {
            return StatusCode::NOT_FOUND.into_response()
        }
        Intent::Login | Intent::Register => None,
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
        input.history,
    ) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut flows = flows.0.lock().unwrap();
    flows.retain(|_, v| v.started.elapsed() < Duration::from_secs(600));
    if flows.len() >= 1024 {
        return login::limited(Duration::from_secs(60), "oauth_busy");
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
            import_history: input.history,
            register,
        },
    );
    private_json(OAuthRedirect { url, browser })
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = OAuthFinish)]
#[serde(deny_unknown_fields)]
pub(super) struct Finish {
    provider: ExternalProvider,
    state: String,
    #[schema(write_only)]
    code: String,
    #[schema(write_only)]
    browser: String,
}
impl Flows {
    fn take(&self, input: &Finish, session: Option<&str>) -> Option<Pending> {
        let mut flows = self.0.lock().unwrap();
        let pending = flows.get(&input.state)?;
        if pending.provider != input.provider
            || pending.session.as_ref().map(|(hash, _)| *hash) != session.map(digest)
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

#[derive(Serialize, utoipa::ToSchema)]
struct OAuthSession {
    #[schema(required = true)]
    token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    authorization: Option<ImportAuthorization>,
}

/// Login and invited registration return sessions. New accounts must first set a password. Import returns session-bound metadata, never provider credentials.
#[utoipa::path(post, path="/api/v1/oauth/finish", operation_id="finish_oauth", tag="OAuth", request_body=Finish,
    responses((status=200,body=OAuthSession),(status=400),(status=403),(status=404),(status=409),(status=413),(status=422),(status=429),(status=500),(status=502)))]
pub(super) async fn finish(
    State(store): State<Store>,
    Extension(flows): Extension<Flows>,
    headers: HeaderMap,
    Json(input): Json<Finish>,
) -> Response {
    let session = bearer_token(&headers);
    if session.is_none() && headers.contains_key(header::AUTHORIZATION) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(flow) = flows.take(&input, session) else {
        return error(
            StatusCode::BAD_REQUEST,
            "授权已失效，请在原浏览器重新发起授权",
        );
    };
    let provider = name(flow.provider);
    let link = session.zip(flow.session.as_ref().map(|(_, pin)| pin));
    if let Some((token, pin)) = link {
        match store.oauth_link_pin(token, provider).await {
            Ok(current) if &current == pin => (),
            Ok(_) => return failure(StoreError::Conflict),
            Err(e) => return failure(e),
        }
    }
    let Ok(Some(client)) = store.oauth_client(provider).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if client.generation != flow.generation {
        return StatusCode::CONFLICT.into_response();
    }
    let Ok(Ok((profile, token))) = timeout(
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
    if let Some(history) = flow.import_history {
        let Some((session, pin)) = link else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let grant = Grant {
            info: ImportAuthorization {
                id: uuid::Uuid::now_v7().to_string(),
                provider: provider.into(),
                external_id: profile.external_id,
                history,
                expires: 0,
            },
            generation: flow.generation,
            token,
        };
        let Ok(key) = configured_master_key() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        return match store.issue_import_grant(session, pin, grant, &key).await {
            Ok(authorization) => private_json(OAuthSession {
                token: None,
                authorization: Some(authorization),
            }),
            Err(e) => failure(e),
        };
    }
    if flow.register {
        let denied = || error(StatusCode::FORBIDDEN, "此账号没有有效的注册邀请");
        let Some(invite) = invitations(provider).find(|i| i.external_id == profile.external_id)
        else {
            return denied();
        };
        return match store
            .register_oauth(
                provider,
                &flow.generation,
                profile,
                &invite.username,
                invite.expires_at,
            )
            .await
        {
            Ok(token) => private_json(OAuthSession {
                token: Some(token),
                authorization: None,
            }),
            Err(StoreError::Forbidden) => denied(),
            Err(StoreError::Conflict) => {
                error(StatusCode::CONFLICT, "注册邀请已使用或本地名称不可用")
            }
            Err(e) => failure(e),
        };
    }
    match store
        .finish_oauth(provider, &flow.generation, profile, link)
        .await
    {
        Ok(token) => private_json(OAuthSession {
            token,
            authorization: None,
        }),
        Err(StoreError::NotFound) => error(
            StatusCode::FORBIDDEN,
            "请先登录本地账号，在个人设置中关联此账号",
        ),
        Err(e) => failure(e),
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
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
}

impl Token {
    fn validate(self, provider: ExternalProvider, history: Option<bool>) -> Result<GrantToken> {
        let valid =
            |s: &str| (8..=4096).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_graphic());
        ensure!(valid(&self.access_token));
        if let Some(history) = history {
            let scope = self.scope.as_deref().context("missing import scope")?;
            let scopes: Vec<_> = scope.split([',', ' ']).filter(|s| !s.is_empty()).collect();
            let expected = provider.import_scopes(history);
            ensure!(scopes.len() == expected.len() && expected.iter().all(|v| scopes.contains(v)));
            ensure!(self.expires_in.is_none_or(|n| n > 0));
        }
        let refresh = self
            .refresh_token
            .filter(|_| history.is_some() && provider == ExternalProvider::Gitee);
        ensure!(refresh.as_deref().is_none_or(valid));
        let expires = self
            .expires_in
            .map(|n| jiff::Timestamp::now().as_second().saturating_add(n));
        Ok(GrantToken {
            access: self.access_token,
            refresh,
            expires,
        })
    }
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

pub(super) async fn refresh_gitee(
    http: &reqwest::Client,
    client: &OAuthClient,
    grant: &mut Grant,
) -> Result<()> {
    ensure!(grant.info.provider == "gitee" && client.generation == grant.generation);
    let refresh = grant
        .token
        .refresh
        .as_deref()
        .context("missing refresh token")?;
    let secret = client.secret("gitee", &configured_master_key()?)?;
    let token: Token = json_response(
        http.post(ExternalProvider::Gitee.token_endpoint())
            .header(header::ACCEPT, "application/json")
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", &client.client_id),
                ("client_secret", &secret),
            ]),
    )
    .await?;
    let mut next = token.validate(ExternalProvider::Gitee, Some(grant.info.history))?;
    let user: User = json_response(
        http.get("https://gitee.com/api/v5/user")
            .bearer_auth(&next.access),
    )
    .await?;
    ensure!(user.id.to_string() == grant.info.external_id);
    if next.refresh.is_none() {
        next.refresh = grant.token.refresh.take();
    }
    grant.token = next;
    Ok(())
}

async fn exchange(
    client: &OAuthClient,
    flow: &Pending,
    code: &str,
) -> Result<(ProviderProfile, GrantToken)> {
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
    let token = token.validate(provider, flow.import_history)?;
    let root = match provider {
        ExternalProvider::Github => "https://api.github.com",
        ExternalProvider::Gitee => "https://gitee.com/api/v5",
    };
    let get = |path: &str| {
        http.get(format!("{root}{path}"))
            .bearer_auth(&token.access)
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
    if flow.import_history.is_none() && provider == ExternalProvider::Github {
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
    Ok((
        ProviderProfile {
            external_id: user.id.to_string(),
            login: user.login,
            verified_emails: emails,
        },
        token,
    ))
}
