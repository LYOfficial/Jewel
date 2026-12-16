// SPDX-License-Identifier: GPL-3.0-or-later
//! Check the actual virtual host and SSH upstream, never a repository-supplied destination.
use super::*;
use jewel_node::HealthProbe;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub(crate) struct ReleaseCheck {
    manager: Arc<Manager>,
    routes: Vec<Endpoint>,
}

struct Endpoint {
    host: String,
    generation: String,
    request: reqwest::RequestBuilder,
    expected: u16,
}

fn client_for(host: &str, listener: SocketAddr) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .resolve(host, local(listener))
}

fn local(mut addr: SocketAddr) -> SocketAddr {
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        });
    }
    addr
}

fn endpoint_url(host: &str, tls: bool, path: &str) -> Result<reqwest::Url> {
    ensure!(validate_hostname(host)? == host, "invalid proxy host");
    let scheme = if tls { "https" } else { "http" };
    ensure!(
        path.starts_with('/') && !path.starts_with("//") && !path.contains(['\\', '#']),
        "invalid proxy health path"
    );
    let raw = format!("{scheme}://{host}{path}");
    let url = reqwest::Url::parse(&raw)?;
    ensure!(
        url.host_str() == Some(host)
            && url.as_str() == raw
            && !url.path().starts_with("/.well-known/acme-challenge/"),
        "invalid proxy health path"
    );
    Ok(url)
}

impl ReleaseCheck {
    pub(crate) fn generations(&self) -> Vec<String> {
        self.routes.iter().map(|r| r.generation.clone()).collect()
    }

    pub(crate) async fn prepare(
        store: &Store,
        control: &Control,
        server: &str,
        config: &jewel_actions::GeneratedDeploymentPlan,
    ) -> Result<Option<Self>> {
        let approved: Vec<_> = store
            .proxy_routes()
            .await?
            .into_iter()
            .filter(|r| r.server_id == server && r.enabled)
            .collect();
        if approved.is_empty() {
            return Ok(None);
        }
        ensure!(
            approved.len() <= 32,
            "proxy verification exceeds the deployment declaration limit"
        );
        let manager = control
            .as_ref()
            .context("enabled routes require the built-in proxy")?;
        let Some(HealthProbe::Http {
            port,
            path,
            expected_status,
            host,
        }) = config.health.as_ref().map(|c| &c.probe)
        else {
            anyhow::bail!("enabled routes require an HTTP health check");
        };
        ensure!(
            jewel_node::validate_loopback_port(host, *port),
            "proxy health requires a loopback check"
        );
        ensure!(
            (200..300).contains(expected_status),
            "proxy health requires a 2xx status"
        );
        let mut routes = Vec::new();
        let mut root = None;
        for route in approved {
            let host = route.hostname;
            let tls = route.source != "none";
            ensure!(
                route.current
                    && route.port == i64::from(*port)
                    && manager.allowed(&host, *port)
                    && config.expose.iter().any(|e| e.tls == tls
                        && e.port == *port
                        && validate_hostname(&e.host).as_deref() == Ok(host.as_str())),
                "proxy route does not match the reviewed health port and declaration"
            );
            let url = endpoint_url(&host, tls, path)?;
            let mut client = client_for(&host, manager.listeners[usize::from(tls)]);
            if let (true, Some(file)) = (tls, &config::get().proxy.health_root) {
                if root.is_none() {
                    let pem = tokio::fs::read(file)
                        .await
                        .context("cannot read proxy health CA")?;
                    root = Some(reqwest::Certificate::from_pem(&pem)?);
                }
                if let Some(cert) = &root {
                    client = client.add_root_certificate(cert.clone());
                }
            }
            routes.push(Endpoint {
                host,
                generation: route.generation,
                request: client.build()?.get(url),
                expected: *expected_status,
            });
        }
        Ok(Some(Self {
            manager: manager.clone(),
            routes,
        }))
    }

    pub(crate) async fn verify(self, deployment: &str) -> bool {
        matches!(
            timeout(Duration::from_secs(12), self.run(deployment)).await,
            Ok(Ok(()))
        )
    }

    async fn run(self, deployment: &str) -> Result<()> {
        let generations = self.generations();
        let manager = self.manager;
        ensure!(
            manager
                .store
                .proxy_verdict_allowed(deployment, &generations)
                .await?,
            "release grant changed"
        );
        manager.reload().await?;
        // Serialize with route swaps. An old hostname cannot be reassigned to
        // another deployment during an in-flight verification request.
        let _guard = manager.refresh.lock().await;
        for endpoint in &self.routes {
            ensure!(
                manager
                    .engine
                    .traffic(&endpoint.host, &endpoint.generation)
                    .is_some(),
                "inactive proxy generation"
            );
        }
        // Leave half of the shared upstream's 16 slots for application traffic.
        let mut checks = tokio::task::JoinSet::new();
        for endpoint in self.routes {
            if checks.len() == 8 {
                ensure!(
                    checks.join_next().await.unwrap()?,
                    "proxy health check failed"
                );
            }
            checks.spawn(async move {
                endpoint
                    .request
                    .send()
                    .await
                    .is_ok_and(|r| r.status().as_u16() == endpoint.expected)
            });
        }
        while let Some(checked) = checks.join_next().await {
            ensure!(checked?, "proxy health check failed");
        }
        ensure!(
            manager
                .store
                .proxy_verdict_allowed(deployment, &generations)
                .await?,
            "release grant changed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_requests_pin_the_listener_preserve_host_and_never_follow_redirects() {
        use tokio::io::AsyncReadExt;
        let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let host = "app.invalid";
        for path in [
            "//other.test/",
            "/../health",
            "/%2e%2e/",
            "/\\other",
            "/#fragment",
            "/.well-known/acme-challenge/test",
        ] {
            assert!(endpoint_url(host, true, path).is_err());
        }
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                buf.push(stream.read_u8().await.unwrap());
            }
            let text = String::from_utf8(buf).unwrap().to_lowercase();
            assert!(text.starts_with("get /health?ready=1 http/1.1\r\n"));
            assert!(text.contains("\r\nhost: app.invalid\r\n"));
            stream
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let response = client_for(host, ([0, 0, 0, 0], addr.port()).into())
            .build()
            .unwrap()
            .get(endpoint_url(host, false, "/health?ready=1").unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 302);
        server.await.unwrap();
    }
}
