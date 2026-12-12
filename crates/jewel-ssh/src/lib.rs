// SPDX-License-Identifier: GPL-3.0-or-later
//! SSH pool policy and typed command boundaries.
//!
//! This crate deliberately contains no network client.  It models the data and
//! checks that a future `russh` adapter must obey.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshServer {
    pub id: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub user: String,
    /// OpenSSH SHA256 fingerprint, normally `SHA256:<base64>`.
    pub host_key_fingerprint: String,
}

const fn default_port() -> u16 {
    22
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SshError {
    #[error("server id, host, and user are required")]
    InvalidServer,
    #[error("host-key fingerprint is required")]
    MissingFingerprint,
    #[error("host-key fingerprint mismatch: expected {expected}, got {actual}")]
    FingerprintMismatch { expected: String, actual: String },
    #[error("command must contain a program")]
    EmptyCommand,
    #[error("empty command argument")]
    EmptyArgument,
    #[error("path must be a safe relative path: {0}")]
    UnsafePath(String),
}

impl SshServer {
    pub fn validate(&self) -> Result<(), SshError> {
        if self.id.trim().is_empty() || self.host.trim().is_empty() || self.user.trim().is_empty() {
            return Err(SshError::InvalidServer);
        }
        if self.host_key_fingerprint.trim().is_empty() {
            return Err(SshError::MissingFingerprint);
        }
        Ok(())
    }

    pub fn confirm_host_key(&self, actual: &str) -> Result<(), SshError> {
        self.validate()?;
        let expected = normalize_fingerprint(&self.host_key_fingerprint);
        let actual = normalize_fingerprint(actual);
        if expected == actual {
            Ok(())
        } else {
            Err(SshError::FingerprintMismatch { expected, actual })
        }
    }
}

fn normalize_fingerprint(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

/// An argv command, never a shell command string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgvCommand {
    pub argv: Vec<String>,
}

impl ArgvCommand {
    pub fn new<I, S>(argv: I) -> Result<Self, SshError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let command = Self {
            argv: argv.into_iter().map(Into::into).collect(),
        };
        command.validate()?;
        Ok(command)
    }

    pub fn validate(&self) -> Result<(), SshError> {
        if self.argv.is_empty() {
            return Err(SshError::EmptyCommand);
        }
        if self.argv.iter().any(String::is_empty) {
            return Err(SshError::EmptyArgument);
        }
        if self.argv.iter().any(|arg| arg.contains('\0')) {
            return Err(SshError::EmptyArgument);
        }
        Ok(())
    }
}

pub fn validate_argv(argv: &[String]) -> Result<(), SshError> {
    ArgvCommand {
        argv: argv.to_vec(),
    }
    .validate()
}

/// Validate a path before passing it to a remote filesystem operation.
pub fn validate_safe_path(path: &str) -> Result<(), SshError> {
    if path.is_empty()
        || path.contains('\0')
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.as_bytes().get(1) == Some(&b':')
    {
        return Err(SshError::UnsafePath(path.into()));
    }
    for component in path.split(['/', '\\']) {
        if component.is_empty() || component == "." || component == ".." {
            return Err(SshError::UnsafePath(path.into()));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxBackend {
    None,
    Bubblewrap,
    Docker,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SandboxCapabilities {
    pub bubblewrap: bool,
    pub docker: bool,
}

pub fn select_sandbox(
    preferred: Option<SandboxBackend>,
    caps: SandboxCapabilities,
) -> SandboxBackend {
    match preferred {
        Some(SandboxBackend::Bubblewrap) if caps.bubblewrap => SandboxBackend::Bubblewrap,
        Some(SandboxBackend::Docker) if caps.docker => SandboxBackend::Docker,
        Some(SandboxBackend::None) => SandboxBackend::None,
        _ if caps.bubblewrap => SandboxBackend::Bubblewrap,
        _ if caps.docker => SandboxBackend::Docker,
        _ => SandboxBackend::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fingerprint_must_match() {
        let server = SshServer {
            id: "a".into(),
            host: "host".into(),
            port: 22,
            user: "u".into(),
            host_key_fingerprint: "SHA256:ABC".into(),
        };
        assert!(server.confirm_host_key(" sha256:abc ").is_ok());
        assert!(server.confirm_host_key("SHA256:def").is_err());
    }
    #[test]
    fn paths_are_confined_to_relative_paths() {
        assert!(validate_safe_path("releases/app.tar").is_ok());
        assert!(validate_safe_path("../etc/passwd").is_err());
        assert!(validate_safe_path("C:\\temp").is_err());
    }
    #[test]
    fn argv_and_backend_are_deterministic() {
        assert!(ArgvCommand::new(["echo", "hello world"]).is_ok());
        assert!(ArgvCommand::new(["echo", ""]).is_err());
        assert_eq!(
            select_sandbox(
                None,
                SandboxCapabilities {
                    bubblewrap: true,
                    docker: true
                }
            ),
            SandboxBackend::Bubblewrap
        );
    }
}
