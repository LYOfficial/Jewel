// SPDX-License-Identifier: GPL-3.0-or-later
//! Proxy engine abstraction and safe route validation.
use thiserror::Error;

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
}

pub fn validate_hostname(value: &str) -> Result<String, ProxyValidationError> {
    let hostname = value.trim().trim_end_matches('.').to_ascii_lowercase();
    if hostname.is_empty() {
        return Err(ProxyValidationError::EmptyHostname);
    }
    if hostname == "localhost"
        || hostname.parse::<std::net::IpAddr>().is_ok()
        || hostname.len() > 253
        || hostname.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
    {
        return Err(
            if hostname == "localhost" || hostname.parse::<std::net::IpAddr>().is_ok() {
                ProxyValidationError::ReservedHostname
            } else {
                ProxyValidationError::InvalidHostname
            },
        );
    }
    Ok(hostname)
}

pub fn is_allowed_suffix(hostname: &str, suffixes: &[&str]) -> bool {
    let Ok(hostname) = validate_hostname(hostname) else {
        return false;
    };
    suffixes.iter().any(|suffix| {
        let suffix = suffix.trim().trim_start_matches('.').to_ascii_lowercase();
        hostname == suffix || hostname.ends_with(&format!(".{suffix}"))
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
                "x-forwarded-for" | "x-forwarded-host" | "x-forwarded-proto"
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
    }
}
