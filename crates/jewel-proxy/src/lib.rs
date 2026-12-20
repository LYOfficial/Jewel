// SPDX-License-Identifier: GPL-3.0-or-later
//! Proxy engine abstraction and safe route validation.
use std::sync::{Arc, RwLock};
use thiserror::Error;

mod access;
mod policy;
mod runtime;
mod traffic;
pub use access::AccessList;
pub use runtime::{Certificate, Engine, Site};
pub use traffic::{Totals, Traffic};

pub trait ProxyEngine {
    fn name(&self) -> &'static str;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamTarget {
    pub server_id: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyHost {
    pub hostname: String,
    pub upstream: UpstreamTarget,
    pub tls: bool,
}

#[derive(Clone, Default)]
pub struct RouteTable {
    snapshot: Arc<RwLock<Vec<ProxyHost>>>,
}

impl RouteTable {
    pub fn new(
        mut routes: Vec<ProxyHost>,
        suffixes: &[&str],
    ) -> Result<Self, ProxyValidationError> {
        validate_routes(&mut routes, suffixes)?;
        Ok(Self {
            snapshot: Arc::new(RwLock::new(routes)),
        })
    }

    pub fn replace(
        &self,
        mut routes: Vec<ProxyHost>,
        suffixes: &[&str],
    ) -> Result<(), ProxyValidationError> {
        validate_routes(&mut routes, suffixes)?;
        let mut snapshot = self
            .snapshot
            .write()
            .map_err(|_| ProxyValidationError::RouteTableUnavailable)?;
        *snapshot = routes;
        Ok(())
    }

    pub fn lookup(&self, hostname: &str) -> Option<ProxyHost> {
        let hostname = validate_hostname(hostname).ok()?;
        self.snapshot
            .read()
            .ok()?
            .iter()
            .find(|route| route.hostname == hostname)
            .cloned()
    }

    pub fn snapshot(&self) -> Vec<ProxyHost> {
        self.snapshot
            .read()
            .map(|routes| routes.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProxyValidationError {
    #[error("hostname is required")]
    EmptyHostname,
    #[error("hostname must be an ASCII DNS name")]
    InvalidHostname,
    #[error("IP literals and localhost are not valid proxy hostnames")]
    ReservedHostname,
    #[error("an enrolled server and valid port are required")]
    InvalidUpstream,
    #[error("hostname is outside the allowed suffixes")]
    DomainNotAllowed,
    #[error("proxy route table is unavailable")]
    RouteTableUnavailable,
    #[error("upstream port is not declared for this deployment")]
    PortNotDeclared,
    #[error("application ports must bind to loopback")]
    PublicPortBinding,
}

fn validate_routes(
    routes: &mut [ProxyHost],
    suffixes: &[&str],
) -> Result<(), ProxyValidationError> {
    let mut hostnames = std::collections::HashSet::new();
    for route in routes {
        validate_proxy_host(route, suffixes)?;
        route.hostname = validate_hostname(&route.hostname)?;
        if !hostnames.insert(route.hostname.clone()) {
            return Err(ProxyValidationError::InvalidHostname);
        }
    }
    Ok(())
}

pub fn validate_hostname(value: &str) -> Result<String, ProxyValidationError> {
    let value = value.trim();
    let hostname = value
        .strip_suffix('.')
        .unwrap_or(value)
        .to_ascii_lowercase();
    if hostname.is_empty() {
        return Err(ProxyValidationError::EmptyHostname);
    }
    if hostname == "localhost"
        || hostname.ends_with(".localhost")
        || hostname.parse::<std::net::IpAddr>().is_ok()
    {
        return Err(ProxyValidationError::ReservedHostname);
    }
    if !hostname.contains('.')
        || !hostname
            .rsplit('.')
            .next()
            .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || hostname.len() > 253
        || hostname.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.starts_with("xn--")
                || label.ends_with('-')
                || !label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
    {
        return Err(ProxyValidationError::InvalidHostname);
    }
    Ok(hostname)
}

pub fn is_allowed_suffix(hostname: &str, suffixes: &[&str]) -> bool {
    let Ok(hostname) = validate_hostname(hostname) else {
        return false;
    };
    suffixes.iter().any(|suffix| {
        let suffix = suffix.trim();
        let wildcard = suffix.starts_with("*.");
        let Ok(suffix) = validate_hostname(
            suffix
                .strip_prefix("*.")
                .unwrap_or(suffix)
                .trim_start_matches('.'),
        ) else {
            return false;
        };
        (!wildcard && hostname == suffix) || hostname.ends_with(&format!(".{suffix}"))
    })
}

pub fn validate_proxy_host(
    host: &ProxyHost,
    suffixes: &[&str],
) -> Result<(), ProxyValidationError> {
    let hostname = validate_hostname(&host.hostname)?;
    if !suffixes.is_empty() && !is_allowed_suffix(&hostname, suffixes) {
        return Err(ProxyValidationError::DomainNotAllowed);
    }
    if host.upstream.server_id.trim().is_empty() || host.upstream.port == 0 {
        return Err(ProxyValidationError::InvalidUpstream);
    }
    Ok(())
}

pub fn validate_declared_upstream_port(
    port: u16,
    declared_ports: &[u16],
) -> Result<(), ProxyValidationError> {
    if port == 0 || !declared_ports.contains(&port) {
        return Err(ProxyValidationError::PortNotDeclared);
    }
    Ok(())
}

pub fn validate_loopback_binding(host: &str, port: u16) -> Result<(), ProxyValidationError> {
    if port == 0 {
        return Err(ProxyValidationError::PublicPortBinding);
    }
    let normalized = host.trim().trim_matches(['[', ']']);
    if matches!(normalized, "127.0.0.1" | "localhost" | "::1") {
        Ok(())
    } else {
        Err(ProxyValidationError::PublicPortBinding)
    }
}

pub fn sanitize_forwarded_headers(
    headers: &[(String, String)],
    client_ip: &str,
    scheme: &str,
    host: &str,
) -> Vec<(String, String)> {
    let mut output: Vec<(String, String)> = headers
        .iter()
        .filter(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "connection"
                    | "keep-alive"
                    | "proxy-authenticate"
                    | "proxy-authorization"
                    | "te"
                    | "trailer"
                    | "transfer-encoding"
                    | "upgrade"
                    | "x-forwarded-for"
                    | "x-forwarded-host"
                    | "x-forwarded-proto"
            )
        })
        .cloned()
        .collect();
    output.push(("x-forwarded-for".into(), client_ip.into()));
    output.push(("x-forwarded-proto".into(), scheme.into()));
    output.push(("x-forwarded-host".into(), host.into()));
    output
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Disabled;
    impl ProxyEngine for Disabled {
        fn name(&self) -> &'static str {
            "disabled"
        }
    }
    #[test]
    fn engine_boundary_is_stable() {
        assert_eq!(Disabled.name(), "disabled");
    }

    #[test]
    fn hostname_and_upstream_are_bounded() {
        assert_eq!(
            validate_hostname(" App.Example.COM. ").unwrap(),
            "app.example.com"
        );
        assert!(validate_hostname("169.254.169.254").is_err());
        assert!(is_allowed_suffix("app.example.com", &["example.com"]));
        assert!(!is_allowed_suffix("app.other.com", &["example.com"]));
        assert!(validate_proxy_host(
            &ProxyHost {
                hostname: "app.example.com".into(),
                upstream: UpstreamTarget {
                    server_id: "b".into(),
                    port: 8080
                },
                tls: true,
            },
            &["example.com"],
        )
        .is_ok());
    }

    #[test]
    fn forwarded_headers_are_rewritten() {
        let result = sanitize_forwarded_headers(
            &[
                ("X-Forwarded-For".into(), "attacker".into()),
                ("Connection".into(), "upgrade".into()),
                ("x-test".into(), "ok".into()),
            ],
            "192.0.2.1",
            "https",
            "app.example.com",
        );
        assert!(!result.iter().any(|(_, value)| value == "attacker"));
        assert!(result
            .iter()
            .any(|(name, value)| name == "x-forwarded-for" && value == "192.0.2.1"));
        assert!(!result
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("connection")));
    }

    #[test]
    fn route_table_replaces_snapshots_atomically() {
        let first = ProxyHost {
            hostname: "api.example.com".into(),
            upstream: UpstreamTarget {
                server_id: "server-a".into(),
                port: 8080,
            },
            tls: true,
        };
        let second = ProxyHost {
            hostname: "web.example.com".into(),
            upstream: UpstreamTarget {
                server_id: "server-b".into(),
                port: 8081,
            },
            tls: false,
        };
        let table = RouteTable::new(vec![first.clone()], &["example.com"]).unwrap();
        let mut upper = first.clone();
        upper.hostname = "API.Example.com.".into();
        assert!(table
            .replace(vec![first.clone(), upper.clone()], &[])
            .is_err());
        table.replace(vec![upper], &["*.example.com"]).unwrap();
        assert!(!is_allowed_suffix("example.com", &["*.example.com"]));
        for domain in [
            "app.localhost",
            "xn--pp-6kc.example.com",
            "аpp.example.com",
            "api.example.com..",
            "127.1",
        ] {
            assert!(validate_hostname(domain).is_err());
        }
        assert_eq!(table.lookup("API.EXAMPLE.COM").unwrap(), first);
        table
            .replace(vec![second.clone()], &["example.com"])
            .unwrap();
        assert!(table.lookup("api.example.com").is_none());
        assert_eq!(table.lookup("web.example.com").unwrap(), second);
    }

    #[test]
    fn proxy_requires_declared_ports_and_loopback_bindings() {
        assert!(validate_declared_upstream_port(8080, &[8080, 8081]).is_ok());
        assert_eq!(
            validate_declared_upstream_port(9000, &[8080]),
            Err(ProxyValidationError::PortNotDeclared)
        );
        assert!(validate_loopback_binding("127.0.0.1", 8080).is_ok());
        assert_eq!(
            validate_loopback_binding("0.0.0.0", 8080),
            Err(ProxyValidationError::PublicPortBinding)
        );
    }
}
