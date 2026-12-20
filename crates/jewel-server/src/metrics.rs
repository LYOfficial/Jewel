// SPDX-License-Identifier: GPL-3.0-or-later
//! Public Prometheus aggregates. No user-controlled labels or resource IDs.
use super::*;
use std::{fmt::Write, sync::Mutex};

const BOUNDS_MS: [u64; 10] = [50, 100, 250, 500, 1000, 2500, 5000, 10000, 30000, 60000];

#[derive(Clone, Copy)]
struct Latency {
    buckets: [u64; BOUNDS_MS.len() + 1],
    sum: Duration,
    retries: u64,
}

static GATEWAY: Mutex<Latency> = Mutex::new(Latency {
    buckets: [0; BOUNDS_MS.len() + 1],
    sum: Duration::ZERO,
    retries: 0,
});

// Measure up to response headers (or transport error/timeout), independent
// of client-side backpressure and the lifetime of streaming responses.
pub(super) fn observe_gateway(elapsed: Duration, retry: bool) {
    let index = BOUNDS_MS.partition_point(|ms| Duration::from_millis(*ms) < elapsed);
    let mut latency = GATEWAY.lock().unwrap();
    latency.buckets[index] += 1;
    latency.sum += elapsed;
    latency.retries += u64::from(retry);
}

impl Latency {
    fn render(self, out: &mut String) {
        writeln!(
            out,
            "# TYPE jewel_gateway_retries_total counter\njewel_gateway_retries_total {}",
            self.retries
        )
        .unwrap();
        let name = "jewel_gateway_response_headers_seconds";
        writeln!(out, "# TYPE {name} histogram").unwrap();
        let mut count = 0;
        for (i, bucket) in self.buckets.iter().enumerate() {
            count += bucket;
            let le = BOUNDS_MS
                .get(i)
                .map_or_else(|| "+Inf".to_owned(), |ms| (*ms as f64 / 1000.).to_string());
            writeln!(out, "{name}_bucket{{le=\"{le}\"}} {count}").unwrap();
        }
        writeln!(
            out,
            "{name}_sum {}\n{name}_count {count}",
            self.sum.as_secs_f64()
        )
        .unwrap();
    }
}

pub(super) async fn ready(State(store): State<Store>) -> Response {
    let (code, status) = match timeout(Duration::from_secs(2), store.check_ready()).await {
        Ok(Ok(())) => (StatusCode::OK, "ready"),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    (
        code,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"status": status})),
    )
        .into_response()
}

pub(super) async fn scrape(
    State(store): State<Store>,
    axum::Extension(control): axum::Extension<proxy::Control>,
) -> Response {
    let Ok(s) = store.activity_counts().await else {
        return (StatusCode::SERVICE_UNAVAILABLE, "jewel_up 0\n").into_response();
    };
    let mut out = String::new();
    let traffic = proxy::totals(&control);
    let disk = data_disk::sample();
    for (name, kind, value) in [
        ("up", "gauge", 1),
        ("data_disk_unknown", "gauge", i64::from(disk.unknown())),
        ("data_disk_low", "gauge", i64::from(disk.low())),
        (
            "data_disk_below_reserve",
            "gauge",
            i64::from(!disk.unknown() && !disk.allows(0)),
        ),
        ("runs_total", "counter", s.runs),
        ("runs_queued", "gauge", s.queued_runs),
        ("runs_unreadable", "gauge", s.unreadable_runs),
        ("jobs_total", "counter", s.jobs),
        ("jobs_queued", "gauge", s.queued_jobs),
        ("jobs_running", "gauge", s.running_jobs),
        ("artifact_copies", "gauge", s.artifact_copies),
        (
            "artifact_copies_expired",
            "gauge",
            s.expired_artifact_copies,
        ),
        (
            "artifact_uploads_pending",
            "gauge",
            s.pending_artifact_uploads,
        ),
        (
            "artifact_uploads_overdue",
            "gauge",
            s.overdue_artifact_uploads,
        ),
        ("pushes_pending", "gauge", s.pending_pushes),
        ("pushes_unconfirmed", "gauge", s.unconfirmed_pushes),
        ("pushes_retrying", "gauge", s.retrying_pushes),
        ("pushes_unresolved", "gauge", s.unresolved_pushes),
        ("webhook_pending", "gauge", s.webhook_pending),
        ("webhook_failed", "gauge", s.webhook_failed),
        ("webhook_dropped", "gauge", s.webhook_dropped),
        (
            "repository_creations_pending",
            "gauge",
            s.pending_repository_creations,
        ),
        (
            "default_branches_pending",
            "gauge",
            s.pending_default_branches,
        ),
        (
            "import_installs_unresolved",
            "gauge",
            s.unresolved_import_installs,
        ),
        (
            "repository_renames_pending",
            "gauge",
            s.pending_repository_renames,
        ),
        ("registry_pulls_pending", "gauge", s.pending_registry_pulls),
        ("deployments_total", "counter", s.deployments),
        ("deployments_finished", "gauge", s.finished),
        ("deployments_succeeded", "gauge", s.succeeded),
        ("releases_retrying", "gauge", s.retrying_releases),
        ("releases_stalled", "gauge", s.stalled_releases),
        ("releases_interrupted", "gauge", s.interrupted_releases),
        (
            "release_archive_receipts",
            "gauge",
            s.release_archive_receipts,
        ),
        ("servers", "gauge", s.servers),
        ("servers_ready", "gauge", s.ready),
        (
            "servers_revocations_pending",
            "gauge",
            s.pending_revocations,
        ),
        (
            "servers_key_rotations_pending",
            "gauge",
            s.pending_key_rotations,
        ),
        ("servers_disk_unknown", "gauge", s.disk_unknown),
        ("servers_disk_low", "gauge", s.disk_low),
        ("servers_disk_critical", "gauge", s.disk_critical),
        (
            "servers_artifact_quota_unknown",
            "gauge",
            s.artifact_unknown,
        ),
        ("servers_artifact_quota_low", "gauge", s.artifact_low),
        ("servers_artifact_quota_full", "gauge", s.artifact_full),
        ("servers_build_cache_unknown", "gauge", s.cache_unknown),
        ("servers_build_cache_high", "gauge", s.cache_high),
        (
            "servers_workspace_cleanup_errors",
            "gauge",
            s.cleanup_errors,
        ),
        ("gateway_requests_total", "counter", s.requests),
        ("gateway_input_tokens", "gauge", s.input_tokens),
        ("gateway_output_tokens", "gauge", s.output_tokens),
        ("proxy_requests_total", "counter", traffic.requests as i64),
        ("proxy_5xx_total", "counter", traffic.errors_5xx as i64),
    ] {
        writeln!(out, "# TYPE jewel_{name} {kind}\njewel_{name} {value}").unwrap();
    }
    for (name, numerator, denominator) in [
        ("deployment_success_ratio", s.succeeded, s.finished),
        ("server_ready_ratio", s.ready, s.servers),
    ] {
        // 0/0 = NaN, not a false outage on an empty instance.
        let ratio = numerator as f64 / denominator as f64;
        writeln!(out, "# TYPE jewel_{name} gauge\njewel_{name} {ratio}").unwrap();
    }
    let snapshot = *GATEWAY.lock().unwrap();
    snapshot.render(&mut out);
    (
        [
            (header::CONTENT_TYPE, "text/plain; version=0.0.4"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        out,
    )
        .into_response()
}
