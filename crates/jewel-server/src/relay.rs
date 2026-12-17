// SPDX-License-Identifier: GPL-3.0-or-later
//! Measure the authenticated SSH data path, including framing and flow control.
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use jewel_node::{RpcRequest, RELAY_CHUNK};
use jewel_ssh::NodeSession;
use serde_json::json;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

pub type Rate = Option<NonZeroU32>;

#[derive(serde::Serialize, utoipa::ToSchema)]
#[schema(as = ProbeLink)]
pub struct Link {
    pub rtt_us: u64,
    pub bytes_per_second: u64,
}

impl Link {
    pub fn from_probe(probe: &serde_json::Value, cap: u32) -> Option<Self> {
        let rtt_us = probe["rtt_us"].as_u64()?;
        let measured = probe["bytes_per_second"].as_u64()?;
        if !(1..=5_000_000).contains(&rtt_us) || measured == 0 {
            return None;
        }
        Some(Self {
            rtt_us,
            bytes_per_second: measured
                .min(NonZeroU32::new(cap).map_or(u64::MAX, |r| u64::from(r.get()))),
        })
    }

    pub fn estimate(&self, bytes: usize) -> Duration {
        Duration::from_micros(
            self.rtt_us + (bytes as u64 * 1_000_000).div_ceil(self.bytes_per_second),
        )
    }

    pub fn deadline(&self, bytes: usize) -> Duration {
        (self.estimate(bytes) * 4 + Duration::from_secs(5)).max(Duration::from_secs(30))
    }
}

pub struct Chunk {
    pub offset: u64,
    pub end: u64,
    pub encoding: &'static str,
    pub payload_bytes: usize,
    pub wire_bytes: usize,
    pub estimate_ms: u64,
    request: RpcRequest,
}

impl Chunk {
    pub fn request(&self, archive: &[u8]) -> RpcRequest {
        let start = self.offset as usize;
        let mut request = self.request.clone();
        request.params["data"] = STANDARD
            .encode(&archive[start..start + self.payload_bytes])
            .into();
        request
    }
}

/// Reuse the archive allocation after the target has validated its manifest.
/// Only the current frame needs a base64 buffer, even for incompressible archives.
pub fn prepare_chunks(
    archive: &mut [u8],
    digest: &str,
    receipt: Option<&str>,
    received: u64,
    link: &Link,
) -> Result<Vec<Chunk>> {
    let total = archive.len() as u64;
    let mut chunks = Vec::new();
    let mut offset = received;
    for data in archive[received as usize..].chunks_mut(RELAY_CHUNK) {
        let end = offset + data.len() as u64;
        let compressed = zstd::bulk::compress(data, 1)?;
        let (encoding, payload_bytes) = if compressed.len() < data.len() {
            data[..compressed.len()].copy_from_slice(&compressed);
            ("zstd", compressed.len())
        } else {
            ("identity", data.len())
        };
        let mut request = RpcRequest {
            id: chunks.len() as u64 + 2,
            method: "artifact.put_chunk".into(),
            params: json!({"digest":digest,"data":"","encoding":encoding,"offset":offset,"total_size":total,"complete":end==total}),
        };
        if let Some(receipt) = receipt.filter(|_| end == total) {
            request.params["archive_receipt"] = json!(receipt);
        }
        // The standard base64 alphabet needs no escaping in NDJSON.
        let wire_bytes = jewel_node::encode_line(&request)?.len() + payload_bytes.div_ceil(3) * 4;
        chunks.push(Chunk {
            offset,
            end,
            encoding,
            payload_bytes,
            wire_bytes,
            estimate_ms: link.estimate(wire_bytes).as_micros().div_ceil(1000) as u64,
            request,
        });
        offset = end;
    }
    Ok(chunks)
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
    fn preview_uses_the_slower_of_measured_speed_and_operator_cap() {
        let sample = json!({"rtt_us":200000,"bytes_per_second":131072});
        for (cap, expected) in [(0, 1200), (65536, 2200), (200000, 1200)] {
            let link = Link::from_probe(&sample, cap).unwrap();
            assert_eq!(link.estimate(131072).as_millis(), expected);
        }
        for missing in [
            json!(null),
            json!({"rtt_us":1,"bytes_per_second":0}),
            json!({"rtt_us":-1,"bytes_per_second":1}),
        ] {
            assert!(Link::from_probe(&missing, 4096).is_none());
        }
    }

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

    #[test]
    fn resumed_budget_counts_only_missing_frames_including_compression_and_rtt() {
        let link = Link {
            rtt_us: 200_000,
            bytes_per_second: 131072,
        };
        let mut data = vec![7; RELAY_CHUNK * 2];
        data.extend_from_slice(b"tail!");
        let original = data.clone();
        let receipt = "a".repeat(32);
        let chunks =
            prepare_chunks(&mut data, "sha", Some(&receipt), RELAY_CHUNK as u64, &link).unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!(&data[..RELAY_CHUNK], &original[..RELAY_CHUNK]);
        assert_eq!(
            (chunks[0].encoding, chunks[1].encoding),
            ("zstd", "identity")
        );
        let mut ms = 0;
        for chunk in chunks {
            let request = chunk.request(&data);
            assert_eq!(
                request.params["archive_receipt"].as_str(),
                (chunk.end == data.len() as u64).then_some(receipt.as_str())
            );
            assert_eq!(
                jewel_node::encode_line(&request).unwrap().len(),
                chunk.wire_bytes
            );
            let bytes = STANDARD
                .decode(request.params["data"].as_str().unwrap())
                .unwrap();
            let decoded = if chunk.encoding == "zstd" {
                zstd::bulk::decompress(&bytes, RELAY_CHUNK).unwrap()
            } else {
                bytes
            };
            assert_eq!(decoded, original[chunk.offset as usize..chunk.end as usize]);
            ms += chunk.estimate_ms;
        }
        assert!((400..420).contains(&ms));
    }
}
