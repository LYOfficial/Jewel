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
        engine: Arc::new(Engine::new(
            proxy.global_rps,
            proxy.domain_rps,
            proxy.hsts_seconds,
        )),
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

    async fn issue(&self, host: &str) -> Result<(Vec<u8>, i64)> {
        let account = self.account().await?;
        let mut order = account
            .new_order(&NewOrder::new(&[Identifier::Dns(host.to_owned())]))
            .await?;
        let mut auths = order.authorizations();
        while let Some(auth) = auths.next().await {
            let mut auth = auth?;
            if auth.status == AuthorizationStatus::Valid {
                continue;
            }
            ensure!(
                auth.status == AuthorizationStatus::Pending,
                "unexpected ACME authorization"
            );
            let mut challenge = auth
                .challenge(ChallengeType::Http01)
                .context("HTTP-01 unavailable")?;
            self.engine.challenge(
                host,
                &challenge.token,
                challenge.key_authorization().as_str(),
            );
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
        self.reload().await?;
        if !self.acme {
            return Ok(());
        }
        let now = jiff::Timestamp::now().as_second();
        let Some(route) = self
            .store
            .proxy_routes()
            .await?
            .into_iter()
            .find(|r| r.current && r.due(now) && self.allowed(&r.hostname, r.port as u16))
        else {
            return Ok(());
        };
        let result = timeout(Duration::from_secs(180), self.issue(&route.hostname)).await;
        self.engine.clear_challenge(&route.hostname);
        let outcome = match &result {
            Ok(Ok((blob, expires))) => Ok((blob.as_slice(), *expires)),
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

pub(super) async fn list(
    State(store): State<Store>,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
) -> Response {
    if let Err(e) = superadmin_id(&store, &headers).await {
        return e;
    }
    let Some(manager) = control else {
        return Json(json!({"enabled":false})).into_response();
    };
    let routes = match store.proxy_routes().await {
        Ok(r) => r,
        Err(e) => return store_error(e),
    };
    let targets = match store.proxy_targets().await {
        Ok(r) => r,
        Err(e) => return store_error(e),
    };
    let items = routes
        .iter()
        .map(|r| {
            let mut v = json!(r);
            let traffic = manager.engine.traffic(&r.hostname, &r.generation);
            v["active"] = json!(r.enabled && r.current && traffic.is_some());
            v["traffic"] = json!(traffic.map(|t| json!({
                "requests": t.totals.requests,
                "errors_5xx": t.totals.errors_5xx,
                "samples": t.samples,
                "p95_us": t.p95_us,
            })));
            v
        })
        .collect::<Vec<_>>();
    let policy = &config::get().proxy;
    Json(json!({
        "enabled":true,"suffixes":manager.suffixes,"acme":manager.acme,
        "directory":manager.directory,"targets":targets,"items":items,
        "global_rps":policy.global_rps,"domain_rps":policy.domain_rps,"hsts_seconds":policy.hsts_seconds
    })).into_response()
}

pub(super) async fn proposals(
    State(store): State<Store>,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
    Path(id): Path<String>,
) -> Response {
    if let Err(e) = superadmin_id(&store, &headers).await {
        return e;
    }
    let Some(manager) = control else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match manager.declarations(&id).await {
        Ok(items) => Json(json!({"items":items})).into_response(),
        Err(_) => StatusCode::CONFLICT.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approval {
    hostname: String,
    deployment_id: String,
    port: u16,
    source: String,
    chain: Option<String>,
    private_key: Option<String>,
}

pub(super) async fn create(
    State(store): State<Store>,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
    Json(input): Json<Approval>,
) -> Response {
    let actor = match superadmin_id(&store, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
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
        ("custom", Some(chain), Some(private)) => match manager.seal(&host, &chain, &private) {
            Ok(c) => Some(c),
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"请检查证书有效期、域名及私钥是否匹配"})),
                )
                    .into_response()
            }
        },
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    if !matches!(
        timeout(Duration::from_secs(5), manager.check_dns(&host)).await,
        Ok(Ok(()))
    ) {
        return (StatusCode::CONFLICT, Json(json!({"error":"请将该域名的所有 A / AAAA 记录指向 Jewel 入口，待 DNS 生效后重试。"}))).into_response();
    }
    let result = store
        .approve_proxy(
            &actor,
            &host,
            &input.deployment_id,
            input.port,
            &input.source,
            cert.as_ref().map(|(b, t)| (b.as_slice(), *t)),
        )
        .await;
    refresh(manager, result).await
}

#[derive(Deserialize)]
pub(super) struct Change {
    generation: String,
    action: String,
}
pub(super) async fn change(
    State(store): State<Store>,
    headers: HeaderMap,
    Extension(control): Extension<Control>,
    Path(host): Path<String>,
    Json(input): Json<Change>,
) -> Response {
    let actor = match superadmin_id(&store, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let Some(manager) = control else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = store
        .change_proxy(&actor, &host, &input.generation, &input.action)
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
        Ok(()) => Json(json!({"ok":true})).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
