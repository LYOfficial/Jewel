// SPDX-License-Identifier: GPL-3.0-or-later
//! One credential is scoped to a single, fully qualified repository. Never
//! infer a default domain, strip a port or silently normalize a caller's input.
use uuid::Uuid;

pub fn valid_operation(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| {
        id.get_version() == Some(uuid::Version::Random)
            && id.get_variant() == uuid::Variant::RFC4122
            && id.to_string() == value
    })
}

pub fn valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Extract the repository only from a canonical, tag-free manifest reference.
pub fn digest_repository(reference: &str) -> Option<&str> {
    let (repository, digest) = reference.split_once('@')?;
    (pull_repository(repository) && valid_digest(digest)).then_some(repository)
}

fn alnum(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

fn host(domain: &str) -> bool {
    let Some((_, suffix)) = domain.rsplit_once('.') else {
        return false;
    };
    // Disallow numeric host forms, including the alternate IPv4 spellings
    // accepted by URL parsers (short, octal and hexadecimal components).
    suffix.bytes().any(|b| b.is_ascii_lowercase())
        && !suffix
            .strip_prefix("0x")
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_hexdigit()))
        && domain.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| alnum(b) || b == b'-')
        })
}

pub fn valid_repository(repository: &str) -> bool {
    repository.len() <= 255
        && repository.split_once('/').is_some_and(|(domain, path)| {
            host(domain)
                && path.contains('/')
                && path.split('/').all(|segment| {
                    segment
                        .split(['.', '_', '-'])
                        .all(|word| !word.is_empty() && word.bytes().all(alnum))
                })
        })
}

/// Docker maps these names to the default registry, which may use separate
/// authentication and mirror hosts. A stored G1 path is not pull authorization.
pub fn pull_repository(repository: &str) -> bool {
    valid_repository(repository)
        && !matches!(
            repository.split_once('/').map(|p| p.0),
            Some("docker.io" | "index.docker.io" | "registry-1.docker.io")
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_repository_only() {
        for valid in ["ghcr.io/acme/site", "r-1.example.org/a.b/c_d/e-1"] {
            assert!(valid_repository(valid));
        }
        let longest = format!("ghcr.io/a/{}", "b".repeat(245));
        assert!(valid_repository(&longest));
        assert!(!valid_repository(&(longest + "c")));
        for bad in [
            "localhost",
            "127.1",
            "0177.0.0.1",
            "0x7f.0x1",
            "[::1]",
            "ghcr.io:443",
            "ghcr.io.",
            "GHCR.io",
            "a..b",
            "-a.b",
            "a-.b",
            "x@ghcr.io",
            "https://ghcr.io",
        ] {
            assert!(!valid_repository(&format!("{bad}/acme/site")));
        }
        for bad in [
            "site",
            "/site",
            "a/b/",
            "a//b",
            "a/../b",
            "a/b__c",
            "a/b.-c",
            "a/b:tag",
            "a/b@sha256:00",
            "a/%2fb",
            "a/B",
            "a/b\n",
        ] {
            assert!(!valid_repository(&format!("ghcr.io/{bad}")));
        }
        assert!(!pull_repository("index.docker.io/acme/site"));
        assert!(pull_repository("ghcr.io/acme/site"));
        assert!(valid_digest(&format!("sha256:{}", "af".repeat(32))));
        for invalid in [
            "A".repeat(64),
            "a".repeat(63),
            "a".repeat(65),
            "0".repeat(62) + "__",
        ] {
            assert!(!valid_digest(&format!("sha256:{invalid}")));
        }
    }
}
