// SPDX-License-Identifier: GPL-3.0-or-later
//! Periodic checks and operator-triggered checks share a per-host exclusion guard.
use super::*;
use jewel_ssh::SshClientError;
use jewel_store::ProbeFailure;
use serde_json::Value;
use std::{collections::BTreeSet, sync::Mutex};

static ACTIVE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
pub(super) struct Guard(String);

impl Guard {
    pub(super) fn acquire(id: &str) -> Option<Self> {
        let mut active = ACTIVE.lock().unwrap();
        (active.len() < 8 && active.insert(id.to_owned())).then(|| Self(id.to_owned()))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

pub(super) async fn history(State(store): State<Store>, Path(id): Path<String>) -> Response {
    let server = match store.server(&id).await {
        Ok(row) => row,
        Err(e) => return store_error(e),
    };
    let managed = match store.server_key(&id).await {
        Ok(key) => key.is_some(),
        Err(StoreError::Conflict) if matches!(server.status.as_str(), "revoking" | "revoked") => {
            false
        }
        Err(e) => return store_error(e),
    };
    let interval = if managed
        && server.host_key_confirmed != 0
        && !server.host_key_fingerprint.is_empty()
        && server.last_probe.is_some()
    {
        config::get().probes.interval_seconds
    } else {
        0
    };
    match store.probe_history(&id).await {
        Ok(items) => (
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(json!({"items":items,"interval_seconds":interval})),
        )
            .into_response(),
        Err(e) => store_error(e),
    }
}

pub(super) async fn manual(
    State(store): State<Store>,
    Path(id): Path<String>,
    axum::Extension(auth): axum::Extension<jewel_store::AuthUserRecord>,
) -> Response {
    let Some(guard) = Guard::acquire(&id) else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":"probe_busy"})),
        )
            .into_response();
    };
    run(&store, guard, Some(&auth.user.id))
        .await
        .unwrap_or_else(store_error)
}

async fn measure(options: SshConnectOptions, worker: bool) -> Result<(Value, Value), ProbeFailure> {
    let mut session = NodeSession::connect(options).await.map_err(|e| match e {
        SshClientError::FingerprintMismatch { .. } => ProbeFailure::Identity,
        SshClientError::Key(_)
        | SshClientError::Authentication
        | SshClientError::PublicKeyRejected
        | SshClientError::Decryption => ProbeFailure::Credentials,
        SshClientError::Timeout => ProbeFailure::Timeout,
        _ => ProbeFailure::Connection,
    })?;
    let result = capabilities(&mut session, worker).await;
    let _ = timeout(Duration::from_secs(1), session.close()).await;
    result
}

// Admit only consistent integer totals. A timeout or incomplete response must
// never look like a successful cleanup or expose arbitrary fields from a node.
fn cache_sample(report: &Value) -> Option<Value> {
    let bytes = report["bytes"].as_i64()?;
    let idle = report["idle_bytes"].as_i64()?;
    (0..=bytes)
        .contains(&idle)
        .then(|| json!({"bytes":bytes,"idle_bytes":idle}))
}

async fn capabilities(
    session: &mut NodeSession,
    worker: bool,
) -> Result<(Value, Value), ProbeFailure> {
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "node.info".into(),
            params: json!({}),
        })
        .await
        .map_err(|e| match e {
            SshClientError::RemoteExit(127) => ProbeFailure::Missing,
            SshClientError::Timeout => ProbeFailure::Timeout,
            _ => ProbeFailure::Channel,
        })?;
    let node = response
        .result
        .filter(|_| response.error.is_none())
        .and_then(|v| serde_json::from_value::<jewel_node::NodeInfo>(v).ok())
        .filter(|n| {
            !n.os.is_empty()
                && !n.arch.is_empty()
                && n.os.len() <= 64
                && n.arch.len() <= 64
                && n.version.len() <= 64
                && n.hostname.len() <= 255
        })
        .ok_or(ProbeFailure::Invalid)?;
    let mut snapshot = json!(node);
    if node.docker {
        snapshot["build_cache"] = json!({"unknown":true});
    }
    if worker && node.workspace_gc == 1 {
        let request = session.request(RpcRequest {
            id: 2,
            method: "workspace.gc".into(),
            params: json!({}),
        });
        let report = timeout(Duration::from_secs(8), request)
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|r| r.error.is_none())
            .and_then(|r| r.result)
            .and_then(|r| {
                Some(json!({
                    "removed": r["removed"].as_u64()?,
                    "errors": r["errors"].as_u64()?,
                    "pressure": r["pressure"].as_bool()?
                }))
            });
        let Some(report) = report else {
            // A timed-out RPC may still have a reply pending on this channel.
            snapshot["workspace_cleanup"] = json!({"failed":true});
            return Ok((snapshot, Value::Null));
        };
        snapshot["workspace_cleanup"] = report;
    }
    // A slow optional link sample must not invalidate a successful capability check.
    let link = timeout(Duration::from_secs(5), relay::measure(session, None))
        .await
        .ok()
        .and_then(Result::ok);
    // This is the last request: a timed-out channel cannot be reused. Never
    // issue a full docker.df on a worker or make the optional read a ready gate.
    if node.docker && node.cache_probe == 1 && link.is_some() {
        let request = session.request(RpcRequest {
            id: 5002,
            method: "node.build_cache".into(),
            params: json!({}),
        });
        if let Some(report) = timeout(Duration::from_secs(5), request)
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|r| r.error.is_none())
            .and_then(|r| r.result)
            .and_then(|v| cache_sample(&v))
        {
            snapshot["build_cache"] = report;
        }
    }
    Ok((snapshot, json!(link)))
}

#[test]
fn cache_probe_filters_untrusted_fields_and_invalid_sizes() {
    let expected = json!({"bytes":8,"idle_bytes":0});
    assert_eq!(
        cache_sample(&json!({"bytes":8,"idle_bytes":0,"description":"private"})),
        Some(expected)
    );
    for report in [
        json!({"bytes":5}),
        json!({"bytes":5,"idle_bytes":6}),
        json!({"bytes":5,"idle_bytes":-1}),
        json!({"bytes":u64::MAX,"idle_bytes":1}),
    ] {
        assert!(cache_sample(&report).is_none());
    }
}

pub(super) async fn run(
    store: &Store,
    guard: Guard,
    actor: Option<&str>,
) -> Result<Response, StoreError> {
    let server = store.server(&guard.0).await?;
    if server.host_key_confirmed == 0
        || server.host_key_fingerprint.trim().is_empty()
        || server.status == "revoking"
    {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({"error":"probe_unconfirmed"})),
        )
            .into_response());
    }
    let options = if actor.is_some() {
        enrollment::options(store, &server).await
    } else {
        enrollment::managed_options(store, &server).await
    };
    let measured = match options {
        Ok(options) => timeout(
            Duration::from_secs(45),
            measure(
                options,
                matches!(server.role.as_str(), "worker" | "trusted"),
            ),
        )
        .await
        .unwrap_or(Err(ProbeFailure::Timeout)),
        Err(StoreError::InvalidMasterKey | StoreError::InvalidValue(_)) => {
            Err(ProbeFailure::Credentials)
        }
        Err(e) => return Err(e),
    };
    let server = store
        .record_server_probe(
            &server,
            actor,
            measured.as_ref().map(|(n, l)| (n, l)).map_err(|e| *e),
        )
        .await?;
    Ok(match measured {
        Ok((node, link)) => Json(json!({"server":server,"node":node,"link":link})).into_response(),
        Err(e) => {
            let status = if matches!(e, ProbeFailure::Identity) {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_GATEWAY
            };
            (
                status,
                Json(json!({"error":e.code(),"status":server.status})),
            )
                .into_response()
        }
    })
}

pub(super) async fn scheduler(store: Store, seconds: u32) {
    if seconds == 0 {
        return;
    }
    let mut active = tokio::task::JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        while let Some(result) = active.try_join_next() {
            if result.is_err() {
                tracing::warn!("Server check task interrupted");
            }
        }
        if active.len() >= 4 {
            continue;
        }
        let Ok(ids) = store.due_probes(seconds).await else {
            tracing::warn!("Cannot read scheduled server checks");
            continue;
        };
        for id in ids {
            let Some(guard) = Guard::acquire(&id) else {
                continue;
            };
            let db = store.clone();
            active.spawn(async move {
                if run(&db, guard, None).await.is_err() {
                    tracing::warn!(server_id = %id, "Cannot record scheduled server check");
                }
            });
            if active.len() >= 4 {
                break;
            }
        }
    }
}
