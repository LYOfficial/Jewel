// SPDX-License-Identifier: GPL-3.0-or-later
//! The repository and node must agree on the exact condition for promotion.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct HealthCheck {
    #[serde(flatten)]
    pub probe: HealthProbe,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
    #[serde(default = "attempts")]
    pub attempts: u8,
    #[serde(default = "interval")]
    pub interval_ms: u64,
    #[serde(default = "successes")]
    pub consecutive_successes: u8,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HealthProbe {
    Tcp {
        host: String,
        port: u16,
    },
    Http {
        host: String,
        port: u16,
        path: String,
        #[serde(default = "expected_status")]
        expected_status: u16,
    },
    Command {
        command: Vec<String>,
    },
}

const fn timeout() -> u64 {
    5000
}
const fn attempts() -> u8 {
    3
}
const fn interval() -> u64 {
    100
}
const fn successes() -> u8 {
    1
}
const fn expected_status() -> u16 {
    200
}

impl HealthCheck {
    pub fn requires_stability_policy(&self) -> bool {
        self.attempts != attempts()
            || self.interval_ms != interval()
            || self.consecutive_successes != successes()
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !(1..=30).contains(&self.attempts)
            || !(1..=self.attempts).contains(&self.consecutive_successes)
            || !(100..=60_000).contains(&self.interval_ms)
        {
            return Err("health check requires 1 <= consecutive_successes <= attempts <= 30 and interval_ms in 100..60000");
        }
        let max_timeout = match &self.probe {
            HealthProbe::Tcp { host, port } | HealthProbe::Http { host, port, .. } => {
                if host.trim().is_empty() || host.contains(['\0', '\r', '\n']) || *port == 0 {
                    return Err("health check host and port are invalid");
                }
                60_000
            }
            HealthProbe::Command { command } => {
                if command.is_empty()
                    || command
                        .iter()
                        .any(|arg| arg.is_empty() || arg.contains('\0'))
                {
                    return Err("health check requires nonempty argv");
                }
                600_000
            }
        };
        if !(1..=max_timeout).contains(&self.timeout_ms) {
            return Err("health check timeout out of range");
        }
        if let HealthProbe::Http {
            path,
            expected_status,
            ..
        } = &self.probe
        {
            if !path.starts_with('/')
                || path.contains(['\0', '\r', '\n', ' '])
                || !(100..=599).contains(expected_status)
            {
                return Err("invalid HTTP health check path or status");
            }
        }
        Ok(())
    }
}
