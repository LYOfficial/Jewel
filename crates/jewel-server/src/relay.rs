// SPDX-License-Identifier: GPL-3.0-or-later
//! Measure the authenticated SSH data path, including framing and flow control.
use anyhow::{ensure, Context, Result};
use jewel_node::RpcRequest;
use jewel_ssh::NodeSession;
use serde_json::json;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

pub type Rate = Option<NonZeroU32>;

pub fn configured_rate() -> Result<Rate> {
    let Some(value) = std::env::var_os("JEWEL_RELAY_BYTES_PER_SECOND") else {
        return Ok(None);
    };
    let rate = value
        .to_string_lossy()
        .parse::<u32>()
        .context("invalid JEWEL_RELAY_BYTES_PER_SECOND")?;
    ensure!(
        rate == 0 || rate >= 4096,
        "JEWEL_RELAY_BYTES_PER_SECOND must be 0 or at least 4096"
    );
    Ok(NonZeroU32::new(rate))
}

#[derive(serde::Serialize)]
pub struct Link {
    rtt_us: u64,
    bytes_per_second: u64,
}

impl Link {
    pub fn estimate(&self, bytes: usize) -> Duration {
        Duration::from_micros(
            self.rtt_us + (bytes as u64 * 1_000_000).div_ceil(self.bytes_per_second),
        )
    }

    pub fn deadline(&self, bytes: usize) -> Duration {
        (self.estimate(bytes) * 4 + Duration::from_secs(5)).max(Duration::from_secs(30))
    }
}

pub async fn measure(session: &mut NodeSession, rate: Rate) -> Result<Link> {
    const SAMPLE: u64 = 32 * 1024;
    let mut elapsed = [0; 2];
    for (index, size) in [0, SAMPLE].into_iter().enumerate() {
        let request = RpcRequest {
            id: 5000 + index as u64,
            method: "node.relay_probe".into(),
            params: json!({"sample":"x".repeat(size as usize)}),
        };
        let start = Instant::now();
        let reply = session
            .request_paced(request, Duration::from_secs(30), rate)
            .await?;
        elapsed[index] = start.elapsed().as_micros().max(1) as u64;
        ensure!(
            reply.result.and_then(|v| v.as_u64()) == Some(size),
            "invalid SSH link probe reply"
        );
    }
    let [rtt_us, loaded] = elapsed;
    let bps = SAMPLE * 1_000_000 / loaded.saturating_sub(rtt_us).max(1);
    Ok(Link {
        rtt_us,
        bytes_per_second: bps
            .min(rate.map_or(u64::MAX, |r| u64::from(r.get())))
            .max(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_transfer_can_outlive_the_default_rpc_deadline() {
        let link = Link {
            rtt_us: 200_000,
            bytes_per_second: 8192,
        };
        assert_eq!(link.estimate(512 * 1024), Duration::from_millis(64_200));
        assert!(link.deadline(512 * 1024) > Duration::from_secs(256));
        assert_eq!(link.deadline(50), Duration::from_secs(30));
    }
}
