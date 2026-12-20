// SPDX-License-Identifier: GPL-3.0-or-later
//! One credential is scoped to a single, fully qualified repository. Never
//! infer a default domain, strip a port or silently normalize a caller's input.
use super::StoreError;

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

pub(super) fn validate(repository: &str) -> Result<(), StoreError> {
    if repository.len() <= 255
        && repository.split_once('/').is_some_and(|(domain, path)| {
            host(domain)
                && path.contains('/')
                && path.split('/').all(|segment| {
                    segment
                        .split(['.', '_', '-'])
                        .all(|word| !word.is_empty() && word.bytes().all(alnum))
                })
        })
    {
        Ok(())
    } else {
        Err(StoreError::InvalidValue("registry repository".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_repository_only() {
        for valid in ["ghcr.io/acme/site", "r-1.example.org/a.b/c_d/e-1"] {
            assert!(validate(valid).is_ok());
        }
        let longest = format!("ghcr.io/a/{}", "b".repeat(245));
        assert!(validate(&longest).is_ok());
        assert!(validate(&(longest + "c")).is_err());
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
            assert!(validate(&format!("{bad}/acme/site")).is_err());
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
            assert!(validate(&format!("ghcr.io/{bad}")).is_err());
        }
    }
}
