// SPDX-License-Identifier: GPL-3.0-or-later
//! Only approved declarations from a successful managed release can become routes.
use super::*;
use anyhow::ensure;
use axum::Extension;
use instant_acme::{
    Account, AuthorizationStatus, ChallengeType, Identifier, LetsEncrypt, NewAccount, NewOrder,
    OrderStatus, RetryPolicy,
};
use jewel_proxy::{is_allowed_suffix, validate_hostname, Certificate, Engine, Site};
use jewel_store::ProxyRoute;
use std::sync::Arc;
use tokio::sync::{Mutex, Notify};
mod cloudflare;
mod dns;
mod verify;
pub(super) use verify::ReleaseCheck;

pub(super) type Control = Option<Arc<Manager>>;
pub(super) struct Manager {
    store: Store,
    engine: Arc<Engine>,
    key: MasterKey,
    suffixes: Vec<String>,
    reserved: String,
    ingress: Vec<std::net::IpAddr>,
    ports: Vec<u16>,
    listeners: [std::net::SocketAddr; 2],
    directory: String,
    root: Option<PathBuf>,
    acme: bool,
    refresh: Mutex<()>,
    wake: Notify,
}

pub(super) async fn start(store: &Store) -> Result<Control> {
    let settings = config::get();
    let proxy = &settings.proxy;
    if !proxy.enabled {
        return Ok(None);
    }
    let public = reqwest::Url::parse(
        settings
            .http
            .public_base_url
            .as_deref()
            .context("public URL required")?,
    )?;
    let reserved = public
        .host_str()
        .context("public host required")?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let http = TokioListener::bind(&proxy.http).await?;
    let https = TokioListener::bind(&proxy.https).await?;
    let suffixes = proxy
        .suffixes
        .as_deref()
        .context("proxy suffixes required")?
        .split(',')
        .map(|s| s.trim().to_owned())
        .collect::<Vec<_>>();
    let directory = settings
        .acme
        .directory
        .clone()
        .unwrap_or_else(|| LetsEncrypt::Staging.url().into());
    let ingress = match &proxy.addresses {
        Some(value) => value
            .split(',')
            .map(|s| s.trim().parse())
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    let manager = Arc::new(Manager {
        store: store.clone(),
        engine: Arc::new(
            Engine::new(proxy.global_rps, proxy.domain_rps, proxy.hsts_seconds)
                .with_access(proxy.access_lists()?),
        ),
        key: configured_master_key()?,
        suffixes,
        reserved,
        ingress,
        listeners: [http.local_addr()?, https.local_addr()?],
        ports: vec![
            http.local_addr()?.port(),
            https.local_addr()?.port(),
            settings.http.port,
            public
                .port_or_known_default()
                .context("public port required")?,
            2222,
        ],
        directory,
        root: settings.acme.root.clone(),
        acme: settings.acme.agree_tos,
        refresh: Mutex::new(()),
        wake: Notify::new(),
    });
    manager.reload().await?;
    for (listener, tls) in [(http, false), (https, true)] {
        let engine = manager.engine.clone();
        tokio::spawn(async move {
            if let Err(error) = engine.listen(listener, tls).await {
                tracing::error!(%error,tls,"proxy listener stopped")
            }
        });
    }
    tokio::spawn(manager.clone().scheduler());
    Ok(Some(manager))
}

impl Manager {
    async fn check_dns(&self, host: &str) -> Result<()> {
        #[cfg(test)]
        if dns::fixture_host(host) {
            return Ok(());
        }
        let expected = if self.ingress.is_empty() {
            tokio::net::lookup_host((self.reserved.as_str(), 0))
                .await?
                .map(|a| a.ip())
                .collect()
        } else {
            self.ingress.clone()
        };
        let mut observed = tokio::net::lookup_host((host, 0)).await?.peekable();
        ensure!(
            observed.peek().is_some() && observed.all(|a| expected.contains(&a.ip())),
            "DNS mismatch"
        );
        Ok(())
    }

    fn allowed(&self, host: &str, port: u16) -> bool {
        host != self.reserved
            && !self.ports.contains(&port)
            && (1024..32768).contains(&port)
            && is_allowed_suffix(
                host,
                &self.suffixes.iter().map(String::as_str).collect::<Vec<_>>(),
            )
    }

    async fn declarations(&self, id: &str) -> Result<Vec<jewel_actions::Exposure>> {
        let d = self
            .store
            .proxy_targets()
            .await?
            .into_iter()
            .find(|d| d.id == id)
            .context("需要当前成功的受管部署")?;
        let binding = self.store.release(&d.run_id).await?;
        let task = self.store.task_for_run(&d.run_id).await?;
        let repo = browse_repository_path(&task.repository_owner, &task.repository_name)
            .map_err(|_| anyhow::anyhow!("仓库不可用"))?;
        let (digest, plan) =
            tokio::task::spawn_blocking(move || releases::config_at(&repo, &d.revision)).await??;
        ensure!(digest == binding.config_digest, "部署配置摘要不匹配");
        Ok(plan
            .expose
            .into_iter()
            .filter_map(|mut e| {
                e.host = validate_hostname(&e.host).ok()?;
                self.allowed(&e.host, e.port).then_some(e)
            })
            .collect())
    }

    fn seal(&self, host: &str, chain: &str, private: &str) -> Result<(Vec<u8>, i64)> {
        ensure!(
            chain.len() + private.len() <= 128 * 1024,
            "certificate too large"
        );
        let cert = Certificate::parse(host, chain.as_bytes(), private.as_bytes())?;
        let blob = self.key.seal(
            &serde_json::to_vec(&(chain, private))?,
            format!("proxy:{host}").as_bytes(),
        )?;
        Ok((blob, cert.expires))
    }

    fn certificate(&self, r: &ProxyRoute) -> Result<Option<Certificate>> {
        if r.source == "none" {
            return Ok(None);
        }
        let blob = r.certificate.as_deref().context("pending")?;
        let clear = self
            .key
            .open(blob, format!("proxy:{}", r.hostname).as_bytes())?;
        let (chain, private): (String, String) = serde_json::from_slice(&clear)?;
        Ok(Some(Certificate::parse(
            &r.hostname,
            chain.as_bytes(),
            private.as_bytes(),
        )?))
    }

    pub(super) async fn reload(&self) -> Result<()> {
        let _lock = self.refresh.lock().await;
        let mut sites = Vec::new();
        for r in self.store.proxy_routes().await? {
            let port = u16::try_from(r.port)?;
            if !r.enabled || !r.current || !self.allowed(&r.hostname, port) {
                continue;
            }
            let Ok(certificate) = self.certificate(&r) else {
                continue;
            };
            let Some(access) = server_revocation::access(&r.server_id) else {
                continue;
            };
            let s = self.store.server(&r.server_id).await?;
            if s.status != "ready"
                || s.host_key_confirmed != 1
                || s.role != "deploy"
                || s.port == r.port
            {
                continue;
            }
            let ssh = enrollment::options(&self.store, &s).await?;
            sites.push(Site {
                hostname: r.hostname,
                generation: r.generation,
                port,
                ssh,
                access,
                certificate,
            });
        }
        self.engine.replace(sites)
    }

    async fn account(&self) -> Result<Account> {
        let builder = match &self.root {
            Some(path) => Account::builder_with_root(path)?,
            None => Account::builder()?,
        };
        let aad = format!("acme:{}", self.directory);
        if let Some(blob) = self.store.acme_account(&self.directory).await? {
            let clear = self.key.open(&blob, aad.as_bytes())?;
            return Ok(builder
                .from_credentials(serde_json::from_slice(&clear)?)
                .await?);
        }
        let (account, credentials) = builder
            .create(
                &NewAccount {
                    contact: &[],
                    terms_of_service_agreed: true,
                    only_return_existing: false,
                },
                self.directory.clone(),
                None,
            )
            .await?;
        let blob = self
            .key
            .seal(&serde_json::to_vec(&credentials)?, aad.as_bytes())?;
        self.store.save_acme_account(&self.directory, &blob).await?;
        Ok(account)
    }

    async fn issue(&self, route: &ProxyRoute) -> Result<(Vec<u8>, i64)> {
        let host = route.hostname.as_str();
        let dns = if route.source == dns::SOURCE {
            Some(dns::client(host, None).await?)
        } else {
            None
        };
        let account = self.account().await?;
        let mut order = account
            .new_order(&NewOrder::new(&[Identifier::Dns(host.to_owned())]))
            .await?;
        ensure!(
            order.state().authorizations.len() == 1,
            "unexpected authorization count"
        );
        let mut auths = order.authorizations();
        while let Some(auth) = auths.next().await {
            let mut auth = auth?;
            let identity = auth.identifier();
            ensure!(
                !identity.wildcard
                    && matches!(identity.identifier, Identifier::Dns(name) if name == host),
                "unexpected ACME identity"
            );
            if auth.status == AuthorizationStatus::Valid {
                continue;
            }
            ensure!(
                auth.status == AuthorizationStatus::Pending,
                "unexpected ACME authorization"
            );
            let kind = if dns.is_some() {
                ChallengeType::Dns01
            } else {
                ChallengeType::Http01
            };
            let mut challenge = auth.challenge(kind).context("ACME challenge unavailable")?;
            if let Some((zone, client)) = &dns {
                let value = challenge.key_authorization().dns_value();
                self.present_dns(route, zone, client, &value).await?;
            } else {
                self.engine.challenge(
                    host,
                    &challenge.token,
                    challenge.key_authorization().as_str(),
                );
            }
            challenge.set_ready().await?;
        }
        let retry = RetryPolicy::new().timeout(Duration::from_secs(75));
        ensure!(
            order.poll_ready(&retry).await? == OrderStatus::Ready,
            "order not ready"
        );
        let private = order.finalize().await?;
        let chain = order.poll_certificate(&retry).await?;
        self.seal(host, &chain, &private)
    }

    async fn maintain(&self) -> Result<()> {
        // Reconcile an interrupted order even when its route has since been
        // removed or the operator has disabled new orders. Keep HTTP-01 live.
        let dns_ready = self.cleanup_dns().await;
        self.reload().await?;
        if !self.acme {
            return Ok(());
        }
        let now = jiff::Timestamp::now().as_second();
        let Some(route) = self.store.proxy_routes().await?.into_iter().find(|r| {
            r.current
                && r.due(now)
                && self.allowed(&r.hostname, r.port as u16)
                && (r.source != dns::SOURCE || dns_ready)
        }) else {
            return Ok(());
        };
        let is_dns = route.source == dns::SOURCE;
        let limit = if is_dns {
            dns::order_timeout()
        } else {
            Duration::from_secs(180)
        };
        let result = timeout(limit, self.issue(&route)).await;
        let cleaned = if is_dns {
            self.cleanup_dns().await
        } else {
            self.engine.clear_challenge(&route.hostname);
            true
        };
        let outcome = match &result {
            Ok(Ok((blob, expires))) if cleaned => Ok((blob.as_slice(), *expires)),
            _ if is_dns => Err("acme_dns_failed"),
            Ok(Ok(_)) => unreachable!("HTTP cleanup is infallible"),
            Ok(Err(_)) => Err("HTTP-01 签发失败，请核对域名解析、80 端口与 CA 配置"),
            Err(_) => Err("ACME 签发超时"),
        };
        self.store.finish_certificate(&route, outcome).await?;
        self.reload().await?;
        self.wake.notify_one();
        Ok(())
    }

    async fn scheduler(self: Arc<Self>) {
        loop {
            if let Err(error) = self.maintain().await {
                tracing::warn!(%error,"proxy reconciliation failed")
            }
            let _ = timeout(Duration::from_secs(30), self.wake.notified()).await;
        }
    }
}

pub(super) fn totals(control: &Control) -> jewel_proxy::Totals {
    control
        .as_ref()
        .map(|manager| manager.engine.totals())
        .unwrap_or_default()
}

pub(super) fn notify_promotion(control: &Control) {
    if let Some(manager) = control {
        manager.wake.notify_one();
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct ProxyTraffic {
    requests: u64,
    errors_5xx: u64,
    samples: usize,
    #[schema(required = true)]
    p95_us: Option<u64>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct AccessCounts {
    #[schema(minimum = 0, maximum = 64)]
    allow: usize,
    #[schema(minimum = 0, maximum = 64)]
    deny: usize,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ProxySite {
    #[serde(flatten)]
    route: ProxyRoute,
    active: bool,
    access: AccessCounts,
    #[schema(required = true)]
    traffic: Option<ProxyTraffic>,
}

fn flag(value: bool) -> utoipa::openapi::schema::Object {
    use utoipa::openapi::schema::{ObjectBuilder, Type};
    ObjectBuilder::new()
        .schema_type(Type::Boolean)
        .enum_values(Some([value]))
        .build()
}

fn on() -> utoipa::openapi::schema::Object {
    flag(true)
}
fn off() -> utoipa::openapi::schema::Object {
    flag(false)
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum ProxySettings {
    Disabled {
        #[schema(schema_with = off)]
        enabled: bool,
    },
    Enabled {
        #[schema(schema_with = on)]
        enabled: bool,
        suffixes: Vec<String>,
        acme: bool,
        directory: String,
        targets: Vec<jewel_store::DeploymentRecord<String>>,
        items: Vec<ProxySite>,
        global_rps: u32,
        domain_rps: u32,
        #[schema(required = true)]
        hsts_seconds: Option<u32>,
    },
}

/// Human superadmin. Routes and current release targets share one authorized snapshot.
#[utoipa::path(get, path = "/api/v1/proxy", operation_id = "proxy_settings", tag = "Proxy",
    responses((status = 200, body = ProxySettings)))]
pub(super) async fn list(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let Some(manager) = control else {
        store
            .check_admin_session(session)
            .await
            .map_err(store_error)?;
        return Ok(private_json(ProxySettings::Disabled { enabled: false }));
    };
    let (routes, targets) = store.proxy_snapshot(session).await.map_err(store_error)?;
    let policy = &config::get().proxy;
    let items = routes
        .into_iter()
        .map(|r| {
            let traffic = manager.engine.traffic(&r.hostname, &r.generation);
            let access = policy
                .access
                .iter()
                .find(|entry| entry.hostname == r.hostname);
            ProxySite {
                access: AccessCounts {
                    allow: access.map_or(0, |entry| entry.allow.len()),
                    deny: access.map_or(0, |entry| entry.deny.len()),
                },
                active: r.enabled && r.current && traffic.is_some(),
                route: r,
                traffic: traffic.map(|t| ProxyTraffic {
                    requests: t.totals.requests,
                    errors_5xx: t.totals.errors_5xx,
                    samples: t.samples,
                    p95_us: t.p95_us,
                }),
            }
        })
        .collect::<Vec<_>>();
    Ok(private_json(ProxySettings::Enabled {
        enabled: true,
        suffixes: manager.suffixes.clone(),
        acme: manager.acme,
        directory: manager.directory.clone(),
        targets,
        items,
        global_rps: policy.global_rps,
        domain_rps: policy.domain_rps,
        hsts_seconds: policy.hsts_seconds,
    }))
}

#[derive(Serialize, utoipa::ToSchema)]
struct DeploymentSite {
    hostname: String,
    /// Earlier of the stored and loaded certificate expiry, in Unix seconds.
    #[schema(minimum = 1)]
    expires: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
struct DeploymentSites {
    deployment_id: String,
    run_id: String,
    server_id: String,
    revision: String,
    items: Vec<DeploymentSite>,
}

pub(super) fn reader_routes(auth: &server_access::Session) -> Vec<(&'static str, &'static str)> {
    server_access::member(auth)
        .map(|member| config::get().proxy.reader_routes(&member.user.id))
        .unwrap_or_default()
}

pub(super) fn loaded_site(
    control: &Control,
    host: &str,
    generation: &str,
    server: &str,
    port: u16,
) -> Option<i64> {
    let manager = control.as_ref()?;
    if validate_hostname(host).ok()? != host || !manager.allowed(host, port) {
        return None;
    }
    manager
        .engine
        .tls_expiry(host, generation, server, port)
        .filter(|expiry| *expiry > jiff::Timestamp::now().as_second())
}

/// List loaded, approved HTTPS domains for the current release. A member needs
/// a personal Run, deploy permission and an exact local grant for each generation.
/// This snapshot neither probes the application nor grants access to it.
#[utoipa::path(get, path = "/api/v1/deployments/{id}/sites", tag = "Proxy",
    responses((status = 200, body = DeploymentSites),
        (status = 404, description = "No unambiguous current managed release for this deployment")))]
pub(super) async fn deployment_sites(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let (target, routes) = store
        .deployment_sites_with_readers(session, &id, &reader_routes(&auth))
        .await
        .map_err(store_error)?;
    let now = jiff::Timestamp::now().as_second();
    let items: Vec<_> = routes
        .into_iter()
        .filter_map(|route| {
            let port = u16::try_from(route.port).ok()?;
            let hostname = route.hostname;
            let loaded = loaded_site(
                &control,
                &hostname,
                &route.generation,
                &target.server_id,
                port,
            )?;
            let expires = loaded.min(route.expires?);
            (expires > now).then_some(DeploymentSite { hostname, expires })
        })
        .collect();
    if items.is_empty() && server_access::member(&auth).is_some() {
        return Err(store_error(StoreError::Forbidden));
    }
    Ok(private_json(DeploymentSites {
        deployment_id: target.id,
        run_id: target.run_id,
        server_id: target.server_id,
        revision: target.revision,
        items,
    }))
}

#[derive(Serialize, utoipa::ToSchema)]
struct ProxyDeclaration {
    host: String,
    #[schema(minimum = 1024, maximum = 32767)]
    port: u16,
    tls: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(schema_with = on, required = false)]
    dns01: Option<bool>,
}

/// Read allowed domains from the verified release revision as a human superadmin.
#[utoipa::path(get, path = "/api/v1/deployments/{id}/expose", operation_id = "proxy_declarations", tag = "Proxy",
    responses((status = 200, body = openapi::Items<ProxyDeclaration>), (status = 409, description = "Release no longer current or manifest unavailable"), (status = 503, description = "Proxy disabled")))]
pub(super) async fn proposals(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let manager = control.ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let entries = manager
        .declarations(&id)
        .await
        .map_err(|_| StatusCode::CONFLICT.into_response())?;
    store
        .check_admin_session(session)
        .await
        .map_err(store_error)?;
    let items = entries
        .into_iter()
        .map(|e| ProxyDeclaration {
            dns01: (manager.acme && e.tls && dns::target(&e.host).is_some()).then_some(true),
            host: e.host,
            port: e.port,
            tls: e.tls,
        })
        .collect();
    Ok(private_json(openapi::Items { items }))
}

#[derive(Serialize, utoipa::ToSchema)]
struct ProxyReceipt {
    #[schema(schema_with = on)]
    ok: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ProxyApproval)]
#[serde(deny_unknown_fields)]
pub(super) struct Approval {
    hostname: String,
    deployment_id: String,
    #[schema(minimum = 1024, maximum = 32767)]
    port: u16,
    #[schema(pattern = "^(none|acme-http01|acme-dns01|custom)$")]
    source: String,
    #[schema(write_only)]
    chain: Option<String>,
    #[schema(write_only)]
    private_key: Option<String>,
}

/// Approve one exact release declaration. Custom TLS requires a matching PEM chain and private key.
#[utoipa::path(post, path = "/api/v1/proxy", operation_id = "approve_proxy", tag = "Proxy", request_body = Approval,
    responses((status = 200, body = ProxyReceipt), (status = 400, description = "Invalid hostname, certificate or source"),
        (status = 409, description = "DNS, hostname or deployment conflict"), (status = 413, description = "Body exceeds 256 KiB"),
        (status = 415), (status = 422), (status = 503, description = "Disabled or reload failed; reread before retrying")))]
pub(super) async fn create(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
    body: Result<Json<Approval>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let session = match server_access::admin(&auth, &headers) {
        Ok(session) => session,
        Err(e) => return e,
    };
    let Json(input) = match body {
        Ok(input) => input,
        Err(e) => return e.status().into_response(),
    };
    let Some(manager) = control else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(host) = validate_hostname(&input.hostname) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !manager.allowed(&host, input.port)
        || !manager
            .declarations(&input.deployment_id)
            .await
            .is_ok_and(|entries| {
                entries.iter().any(|e| {
                    e.host == host && e.port == input.port && e.tls == (input.source != "none")
                })
            })
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let cert = match (input.source.as_str(), input.chain, input.private_key) {
        ("none", None, None) => None,
        ("acme-http01", None, None) if manager.acme => None,
        (dns::SOURCE, None, None) if manager.acme && dns::target(&host).is_some() => None,
        ("custom", Some(chain), Some(private)) => match manager.seal(&host, &chain, &private) {
            Ok(c) => Some(c),
            Err(_) => {
                return api_error::response(
                    StatusCode::BAD_REQUEST,
                    "请检查证书有效期、域名及私钥是否匹配",
                )
            }
        },
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    if !matches!(
        timeout(Duration::from_secs(5), manager.check_dns(&host)).await,
        Ok(Ok(()))
    ) {
        return api_error::response(
            StatusCode::CONFLICT,
            "请将该域名的所有 A / AAAA 记录指向 Jewel 入口，待 DNS 生效后重试。",
        );
    }
    let result = store
        .approve_proxy(
            session,
            &host,
            &input.deployment_id,
            input.port,
            &input.source,
            cert.as_ref().map(|(b, t)| (b.as_slice(), *t)),
        )
        .await;
    refresh(manager, result).await
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ProxyChange)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    generation: String,
    #[schema(pattern = "^(enable|disable|delete)$")]
    action: String,
}
/// Compare the route generation before enabling, disabling or deleting a hostname.
#[utoipa::path(post, path = "/api/v1/proxy/{host}", operation_id = "change_proxy", tag = "Proxy", request_body = Change,
    responses((status = 200, body = ProxyReceipt), (status = 400, description = "Invalid action"),
        (status = 409, description = "Stale generation or unavailable target"), (status = 413, description = "Body exceeds 4096 bytes"),
        (status = 415), (status = 422), (status = 503, description = "Disabled or reload failed; reread before retrying")))]
pub(super) async fn change(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
    Path(host): Path<String>,
    Json(input): Json<Change>,
) -> Response {
    let session = match server_access::admin(&auth, &headers) {
        Ok(session) => session,
        Err(e) => return e,
    };
    let Some(manager) = control else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = store
        .change_proxy(session, &host, &input.generation, &input.action)
        .await;
    refresh(manager, result).await
}

async fn refresh(manager: Arc<Manager>, result: Result<(), StoreError>) -> Response {
    match result {
        Ok(()) => {}
        Err(StoreError::Conflict) => return StatusCode::CONFLICT.into_response(),
        Err(e) => return store_error(e),
    }
    manager.wake.notify_one();
    match manager.reload().await {
        Ok(()) => private_json(ProxyReceipt { ok: true }),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
