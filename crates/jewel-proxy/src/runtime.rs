// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP ingress is deliberately separate from the forge API router.
use crate::{
    policy::{Bucket, Hsts},
    traffic::Window,
    validate_hostname, AccessList, ProxyEngine, Totals, Traffic,
};
use anyhow::{ensure, Result};
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode, Version},
    response::{IntoResponse, Response},
};
use hyper::{body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto,
};
use jewel_ssh::{LoopbackSession, SshConnectOptions};
use std::{
    collections::HashMap,
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::{Mutex, OwnedRwLockReadGuard, Semaphore},
    time::timeout,
};
use tokio_rustls::{
    rustls::{
        self,
        pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
        server::ResolvesServerCertUsingSni,
        sign::CertifiedKey,
    },
    TlsAcceptor,
};

pub struct Certificate {
    key: CertifiedKey,
    pub expires: i64,
}

impl Certificate {
    pub fn parse(host: &str, chain: &[u8], private: &[u8]) -> Result<Self> {
        let certs = CertificateDer::pem_slice_iter(chain).collect::<Result<Vec<_>, _>>()?;
        let private = PrivateKeyDer::from_pem_slice(private)?;
        let key = CertifiedKey::new(
            certs,
            rustls::crypto::ring::sign::any_supported_type(&private)?,
        );
        key.keys_match()?;
        ResolvesServerCertUsingSni::new().add(host, key.clone())?;
        let (_, leaf) = x509_parser::parse_x509_certificate(key.end_entity_cert()?.as_ref())
            .map_err(|_| anyhow::anyhow!("invalid certificate"))?;
        ensure!(
            leaf.validity().is_valid(),
            "certificate is not currently valid"
        );
        let expires = leaf.validity().not_after.timestamp();
        Ok(Self { key, expires })
    }
}

pub struct Site {
    pub hostname: String,
    pub generation: String,
    pub ssh: SshConnectOptions,
    pub access: OwnedRwLockReadGuard<()>,
    pub port: u16,
    pub certificate: Option<Certificate>,
}

struct Backend {
    ssh: SshConnectOptions,
    access: Arc<OwnedRwLockReadGuard<()>>,
    port: u16,
    session: Mutex<Option<Arc<LoopbackSession>>>,
    permits: Arc<Semaphore>,
}

impl Backend {
    async fn session(&self) -> Result<Arc<LoopbackSession>> {
        let mut guard = self.session.lock().await;
        if let Some(session) = guard.as_ref().filter(|s| !s.is_closed()) {
            return Ok(session.clone());
        }
        let session = Arc::new(LoopbackSession::connect(self.ssh.clone()).await?);
        *guard = Some(session.clone());
        Ok(session)
    }
}

struct Route {
    generation: String,
    backend: Arc<Backend>,
    tls_expires: Option<i64>,
    window: Arc<Window>,
    limit: Arc<Bucket>,
}

#[derive(Default)]
struct Snapshot {
    routes: HashMap<String, Arc<Route>>,
    tls: Option<TlsAcceptor>,
}

#[derive(Default)]
pub struct Engine {
    global_limit: Bucket,
    domain_rps: u32,
    hsts: Hsts,
    access_lists: HashMap<String, AccessList>,
    snapshot: RwLock<Snapshot>,
    totals: std::sync::Mutex<Totals>,
    challenges: RwLock<HashMap<String, (String, String)>>,
}

impl ProxyEngine for Engine {
    fn name(&self) -> &'static str {
        "hyper"
    }
}

impl Engine {
    pub fn new(global_rps: u32, domain_rps: u32, hsts_seconds: Option<u32>) -> Self {
        Self {
            global_limit: Bucket::new(global_rps),
            domain_rps,
            hsts: Hsts::new(hsts_seconds),
            ..Self::default()
        }
    }

    /// Keys are exact, normalized hostnames. Lists survive route replacements.
    pub fn with_access(mut self, lists: HashMap<String, AccessList>) -> Self {
        self.access_lists = lists;
        self
    }

    pub fn totals(&self) -> Totals {
        *self.totals.lock().unwrap()
    }

    pub fn traffic(&self, host: &str, generation: &str) -> Option<Traffic> {
        let route = self.snapshot.read().unwrap().routes.get(host)?.clone();
        (route.generation == generation).then(|| route.window.snapshot())
    }

    /// The currently loaded leaf can differ from the stored one during ACME renewal.
    pub fn tls_expiry(&self, host: &str, generation: &str, server: &str, port: u16) -> Option<i64> {
        let snapshot = self.snapshot.read().unwrap();
        let route = snapshot.routes.get(host)?;
        route.tls_expires.filter(|_| {
            route.generation == generation
                && route.backend.ssh.server.id == server
                && route.backend.port == port
        })
    }

    pub fn replace(&self, sites: Vec<Site>) -> Result<()> {
        let mut next = Snapshot::default();
        let mut resolver = ResolvesServerCertUsingSni::new();
        let previous = self.snapshot.read().unwrap();
        for site in sites {
            let host = validate_hostname(&site.hostname)?;
            ensure!(
                site.port > 1023 && site.port != site.ssh.server.port,
                "reserved port"
            );
            site.ssh.server.validate()?;
            let tls_expires = site.certificate.as_ref().map(|cert| cert.expires);
            if let Some(cert) = site.certificate {
                resolver.add(&host, cert.key)?;
            }
            let backend = next
                .routes
                .values()
                .chain(previous.routes.values())
                .map(|route| &route.backend)
                .find(|b| b.ssh.same_target(&site.ssh) && b.port == site.port)
                .cloned()
                .unwrap_or_else(|| {
                    Arc::new(Backend {
                        ssh: site.ssh,
                        access: Arc::new(site.access),
                        port: site.port,
                        session: Mutex::new(None),
                        permits: Arc::new(Semaphore::new(16)),
                    })
                });
            let window = previous
                .routes
                .get(&host)
                .filter(|r| {
                    r.generation == site.generation
                        && r.tls_expires.is_some() == tls_expires.is_some()
                        && Arc::ptr_eq(&r.backend, &backend)
                })
                .map(|r| r.window.clone())
                .unwrap_or_default();
            let route = Route {
                limit: previous
                    .routes
                    .get(&host)
                    .map(|r| r.limit.clone())
                    .unwrap_or_else(|| Arc::new(Bucket::new(self.domain_rps))),
                generation: site.generation,
                backend,
                tls_expires,
                window,
            };
            ensure!(
                next.routes.insert(host, Arc::new(route)).is_none(),
                "duplicate route"
            );
        }
        drop(previous);
        // ADR 0009: the binary uses ring consistently, including the ACME client.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(resolver));
        cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        next.tls = Some(TlsAcceptor::from(Arc::new(cfg)));
        *self.snapshot.write().unwrap() = next;
        Ok(())
    }

    pub fn challenge(&self, host: &str, token: &str, answer: &str) {
        self.challenges
            .write()
            .unwrap()
            .insert(host.into(), (token.into(), answer.into()));
    }
    pub fn clear_challenge(&self, host: &str) {
        self.challenges.write().unwrap().remove(host);
    }

    pub async fn listen(self: Arc<Self>, listener: TcpListener, tls: bool) -> std::io::Result<()> {
        let limit = Arc::new(Semaphore::new(256));
        loop {
            let permit = limit.clone().acquire_owned().await.unwrap();
            let (socket, peer) = listener.accept().await?;
            // Headers and small streaming frames can be separate writes. Avoid
            // waiting for a delayed ACK before flushing the next frame.
            if socket.set_nodelay(true).is_err() {
                tracing::warn!("Could not disable proxy TCP coalescing");
            }
            let engine = self.clone();
            tokio::spawn(async move {
                let _permit = permit;
                if tls {
                    let Some(acceptor) = engine.snapshot.read().unwrap().tls.clone() else {
                        return;
                    };
                    if let Ok(Ok(stream)) =
                        timeout(Duration::from_secs(5), acceptor.accept(socket)).await
                    {
                        let Some(sni) = stream.get_ref().1.server_name().map(str::to_owned) else {
                            return;
                        };
                        engine.serve(stream, peer, Some(sni)).await;
                    }
                } else {
                    engine.serve(socket, peer, None).await;
                }
            });
        }
    }

    async fn serve<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        self: Arc<Self>,
        stream: T,
        peer: SocketAddr,
        sni: Option<String>,
    ) {
        let mut builder = auto::Builder::new(TokioExecutor::new());
        builder
            .http1()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(8))
            .max_buf_size(32768);
        builder
            .http2()
            .max_header_list_size(32768)
            .max_concurrent_streams(16);
        let service = service_fn(move |request| {
            let engine = self.clone();
            let sni = sni.clone();
            async move {
                let result = engine.handle(request, peer, sni.as_deref()).await;
                Ok::<_, Infallible>(result.unwrap_or_else(IntoResponse::into_response))
            }
        });
        let _ = builder
            .serve_connection_with_upgrades(TokioIo::new(stream), service)
            .await;
    }

    async fn handle(
        &self,
        req: Request<Incoming>,
        peer: SocketAddr,
        sni: Option<&str>,
    ) -> Result<Response, StatusCode> {
        let host = authority(&req).ok_or(StatusCode::BAD_REQUEST)?;
        if sni.is_some_and(|name| !name.eq_ignore_ascii_case(&host)) {
            return Err(StatusCode::MISDIRECTED_REQUEST);
        }
        if let Some(token) = req
            .uri()
            .path()
            .strip_prefix("/.well-known/acme-challenge/")
        {
            let challenges = self.challenges.read().unwrap();
            let (_, answer) = challenges
                .get(&host)
                .filter(|(key, _)| key == token && req.method() == Method::GET)
                .ok_or(StatusCode::NOT_FOUND)?;
            return Ok(answer.clone().into_response());
        }
        let route = self
            .snapshot
            .read()
            .unwrap()
            .routes
            .get(&host)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)?;
        let start = Instant::now();
        let mut response = if self
            .access_lists
            .get(&host)
            .is_some_and(|list| !list.permits(peer.ip()))
        {
            (StatusCode::FORBIDDEN, [(header::CACHE_CONTROL, "no-store")]).into_response()
        } else if route.limit.admit(&self.global_limit, start) {
            Self::forward(req, peer, sni, &host, &route)
                .await
                .unwrap_or_else(IntoResponse::into_response)
        } else {
            (
                StatusCode::TOO_MANY_REQUESTS,
                [
                    (header::RETRY_AFTER, "1"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
            )
                .into_response()
        };
        self.hsts.apply(
            response.headers_mut(),
            route.tls_expires.is_some() && sni.is_some(),
        );
        let status = response.status();
        let elapsed = start.elapsed();
        let failed = status.is_server_error();
        self.totals.lock().unwrap().observe(failed);
        route.window.observe(failed, elapsed);
        tracing::info!(
            status = status.as_u16(),
            elapsed_us = elapsed.as_micros() as u64,
            "proxy response"
        );
        Ok(response)
    }

    async fn forward(
        mut req: Request<Incoming>,
        peer: SocketAddr,
        sni: Option<&str>,
        host: &str,
        route: &Route,
    ) -> Result<Response, StatusCode> {
        let tls = route.tls_expires.is_some();
        let backend = &route.backend;
        if tls && sni.is_none() {
            let target = format!(
                "https://{host}{}",
                req.uri().path_and_query().ok_or(StatusCode::BAD_REQUEST)?
            );
            return Ok(
                (StatusCode::PERMANENT_REDIRECT, [(header::LOCATION, target)]).into_response(),
            );
        }
        if tls != sni.is_some() {
            return Err(StatusCode::MISDIRECTED_REQUEST);
        }
        let permit = backend
            .permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let upgrade = if req.method() == Method::GET && is_websocket(req.headers()) {
            Some(hyper::upgrade::on(&mut req))
        } else {
            None
        };
        let (mut parts, incoming) = req.into_parts();
        let bytes = timeout(
            Duration::from_secs(20),
            to_bytes(Body::new(incoming), 2 * 1024 * 1024),
        )
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        parts.uri = parts
            .uri
            .path_and_query()
            .ok_or(StatusCode::BAD_REQUEST)?
            .as_str()
            .parse()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let client_version = parts.version;
        parts.version = Version::HTTP_11;
        strip(&mut parts.headers, upgrade.is_some());
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.remove(header::EXPECT);
        let host_value = HeaderValue::from_str(host).map_err(|_| StatusCode::BAD_REQUEST)?;
        parts.headers.insert(header::HOST, host_value.clone());
        parts.headers.insert("x-forwarded-host", host_value);
        parts.headers.insert(
            "x-forwarded-proto",
            HeaderValue::from_static(if tls { "https" } else { "http" }),
        );
        parts.headers.insert(
            "x-forwarded-for",
            HeaderValue::from_str(&peer.ip().to_string()).unwrap(),
        );
        if upgrade.is_none() {
            parts
                .headers
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        let request = Request::from_parts(parts, Body::from(bytes));
        let connect = async {
            let session = backend.session().await?;
            let stream = session.open(backend.port).await?;
            let (sender, conn) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
            Ok::<_, anyhow::Error>((sender, conn, session))
        };
        let (mut sender, conn, session) = timeout(Duration::from_secs(5), connect)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        // A removed route can still have live SSE or upgraded WebSocket traffic.
        // Keep the SSH registration leased until both forwarding tasks exit.
        let permit = Arc::new((permit, backend.access.clone()));
        let guard = (permit.clone(), session.clone());
        tokio::spawn(async move {
            let _guard = guard;
            let _ = conn.with_upgrades().await;
        });
        let mut res = timeout(Duration::from_secs(30), sender.send_request(request))
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let switched = res.status() == StatusCode::SWITCHING_PROTOCOLS;
        if switched {
            let client = upgrade
                .filter(|_| is_websocket(res.headers()))
                .ok_or(StatusCode::BAD_GATEWAY)?;
            let server = hyper::upgrade::on(&mut res);
            tokio::spawn(async move {
                let _guard = (session, permit);
                if let Ok((a, b)) = tokio::try_join!(client, server) {
                    let _ =
                        tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b))
                            .await;
                }
            });
        }
        strip(res.headers_mut(), switched);
        // Frame the two HTTP hops independently. An HTTP/1.0 origin ending
        // a body with EOF must not also close an HTTP/1.1 client's connection.
        *res.version_mut() = client_version;
        Ok(res.map(Body::new))
    }
}

fn authority<B>(req: &Request<B>) -> Option<String> {
    if req.method() == Method::CONNECT
        || !req.uri().path().starts_with('/')
        || req.headers().get_all(header::HOST).iter().count() > 1
    {
        return None;
    }
    let host = req
        .headers()
        .get(header::HOST)
        .map(|v| v.to_str())
        .transpose()
        .ok()?;
    let raw = match req.uri().authority() {
        Some(a)
            if req.version() == Version::HTTP_2
                && host.is_none_or(|s| a.as_str().eq_ignore_ascii_case(s)) =>
        {
            a.as_str()
        }
        None => host?,
        _ => return None,
    };
    if raw.contains('@') {
        return None;
    }
    let a = raw.parse::<hyper::http::uri::Authority>().ok()?;
    if raw.contains(':') && a.port_u16().is_none() {
        return None;
    }
    validate_hostname(a.host()).ok()
}

fn is_websocket(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"))
        && headers.get_all(header::CONNECTION).iter().any(|v| {
            v.to_str().is_ok_and(|s| {
                s.split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
            })
        })
}

fn strip(headers: &mut HeaderMap, websocket: bool) {
    let mut remove = vec![];
    for field in headers.get_all(header::CONNECTION) {
        for token in field.as_bytes().split(|b| *b == b',') {
            if let Ok(name) = header::HeaderName::from_bytes(token.trim_ascii()) {
                remove.push(name);
            }
        }
    }
    for name in headers.keys() {
        if name.as_str().starts_with("x-forwarded-") {
            remove.push(name.clone());
        }
    }
    for name in remove {
        headers.remove(name);
    }
    for name in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "forwarded",
        "x-real-ip",
    ] {
        headers.remove(name);
    }
    if websocket {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jewel_ssh::SshServer;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    const HOST: &str = "app.example.com";

    fn site(host: &str, ssh_port: u16) -> Site {
        let server = SshServer {
            id: "test".into(),
            host: "127.0.0.1".into(),
            port: ssh_port,
            user: "test".into(),
            host_key_fingerprint: "unused".into(),
        };
        Site {
            hostname: host.into(),
            generation: "v1".into(),
            ssh: SshConnectOptions::with_default_timeout(server, Default::default()),
            access: Arc::new(tokio::sync::RwLock::new(()))
                .try_read_owned()
                .unwrap(),
            port: if ssh_port == 8080 { 8081 } else { 8080 },
            certificate: None,
        }
    }

    async fn get(addr: SocketAddr, host: &str, path: &str) -> String {
        timeout(Duration::from_secs(5), async {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            let request = format!(
                "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\
                 Forwarded: for=192.0.2.1\r\nX-Forwarded-For: 192.0.2.1\r\n\
                 X-Real-IP: 192.0.2.1\r\nX-Forwarded-Host: public.example.com\r\n\r\n"
            );
            socket.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).await.unwrap();
            response
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn listener_checks_the_peer_before_limits_and_preserves_active_challenges() {
        let ssh = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        ssh.set_nonblocking(true).unwrap();
        let port = ssh.local_addr().unwrap().port();
        let list = AccessList::parse(&["192.0.2.0/24".into()], &[]).unwrap();
        let engine = Arc::new(
            Engine::new(1, 1, Some(600)).with_access(HashMap::from([(HOST.into(), list)])),
        );
        engine.replace(vec![site(HOST, port)]).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(engine.clone().listen(listener, false));

        let before = Instant::now();
        let denied = get(addr, "APP.Example.com.:80", "/").await;
        assert!(denied.starts_with("HTTP/1.1 403 "));
        assert!(denied.contains("\r\ncache-control: no-store\r\n"));
        assert!(!denied.contains("strict-transport-security"));
        assert_eq!(engine.traffic(HOST, "v1").unwrap().totals.requests, 1);
        let route = engine.snapshot.read().unwrap().routes[HOST].clone();
        // Check both budgets at the original instant, before any refill.
        assert!(route.limit.admit(&engine.global_limit, before));

        let path = "/.well-known/acme-challenge/token";
        engine.challenge(HOST, "token", "proof");
        let challenge = get(addr, HOST, path).await;
        assert!(challenge.starts_with("HTTP/1.1 200 "));
        assert!(challenge.ends_with("\r\n\r\nproof"));
        engine.clear_challenge(HOST);
        assert!(get(addr, HOST, path).await.starts_with("HTTP/1.1 404 "));
        engine.replace(vec![]).unwrap();
        assert!(get(addr, HOST, "/").await.starts_with("HTTP/1.1 404 "));

        // Exhaust the global budget across the reload without depending on test speed.
        assert!(route.limit.admit(
            &engine.global_limit,
            Instant::now() + Duration::from_secs(60)
        ));
        let child = "child.app.example.com";
        engine
            .replace(vec![site(HOST, port), site(child, port)])
            .unwrap();
        assert!(get(addr, HOST, "/").await.starts_with("HTTP/1.1 403 "));
        assert!(get(addr, child, "/").await.starts_with("HTTP/1.1 429 "));
        assert_eq!(engine.totals().requests, 3);
        assert_eq!(engine.totals().errors_5xx, 0);
        assert_eq!(
            ssh.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        task.abort();
    }
}
