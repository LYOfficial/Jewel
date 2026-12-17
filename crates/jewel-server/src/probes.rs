// SPDX-License-Identifier: GPL-3.0-or-later
//! Periodic checks and operator-triggered checks share a per-host exclusion guard.
use super::*;
use jewel_ssh::SshClientError;
use jewel_store::ProbeFailure;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex, time::Instant};

struct Upload {
    updating: bool,
    started: Instant,
    received: usize,
    total: usize,
}

static ACTIVE: Mutex<BTreeMap<String, Option<Upload>>> = Mutex::new(BTreeMap::new());
pub(super) struct Guard(String);

impl Guard {
    pub(super) fn acquire(id: &str) -> Option<Self> {
        let mut active = ACTIVE.lock().unwrap();
        if active.len() >= 8 || active.contains_key(id) {
            return None;
        }
        active.insert(id.to_owned(), None);
        Some(Self(id.to_owned()))
    }

    pub(super) fn uploading(&self, updating: bool, total: usize) {
        ACTIVE.lock().unwrap().insert(
            self.0.clone(),
            Some(Upload {
                updating,
                started: Instant::now(),
                received: 0,
                total,
            }),
        );
    }

    pub(super) fn received(&self, bytes: usize) {
        if let Some(Some(upload)) = ACTIVE.lock().unwrap().get_mut(&self.0) {
            upload.received = bytes.min(upload.total);
        }
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ServerView {
    #[serde(flatten)]
    server: jewel_store::ServerRecord,
    /// Only present while uploading or verifying, for managers and superadmins.
    #[serde(skip_serializing_if = "Option::is_none")]
    node_upload: Option<NodeUpload>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct NodeUpload {
    updating: bool,
    /// Confirmed bytes. A full transfer can still be awaiting a probe.
    received: usize,
    total: usize,
    elapsed_seconds: u64,
}

// Both initial rendering and refresh use the same live, manager-only summary.
// Guard ownership ties its lifetime to the operation even after disconnect.
pub(super) fn server_rows(servers: Vec<jewel_store::ServerRecord>, admin: bool) -> Vec<ServerView> {
    let mut uploads: HashMap<_, _> = ACTIVE
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(id, slot)| {
            let u = slot.as_ref()?;
            Some((
                id.clone(),
                NodeUpload {
                    updating: u.updating,
                    received: u.received,
                    total: u.total,
                    elapsed_seconds: u.started.elapsed().as_secs(),
                },
            ))
        })
        .collect();
    servers
        .into_iter()
        .map(|server| {
            let node_upload = if admin || server.permissions.as_ref().is_some_and(|p| p.manage) {
                uploads.remove(&server.id)
            } else {
                None
            };
            ServerView {
                server,
                node_upload,
            }
        })
        .collect()
}

impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

#[test]
fn upload_visibility_follows_management_and_guard_lifetime() {
    let server: jewel_store::ServerRecord = serde_json::from_value(json!({
        "id":"test-upload", "name":"upload", "host":"localhost", "port":22, "user":"user",
        "role":"worker", "region":"west", "status":"pending", "host_key_confirmed":1,
        "host_key_fingerprint":"SHA256:test", "labels":"[]", "capacity":1,
    }))
    .unwrap();
    let view = |admin, manage| {
        let mut row = server.clone();
        row.permissions = Some(jewel_store::ServerGrant {
            manage,
            operate: true,
            ..Default::default()
        });
        json!(server_rows(vec![row], admin).pop().unwrap())
    };
    let guard = Guard::acquire(&server.id).unwrap();
    assert!(view(true, false).get("node_upload").is_none());
    guard.uploading(true, 600000);
    guard.received(262144);
    assert!(Guard::acquire(&server.id).is_none());
    assert!(view(false, false).get("node_upload").is_none());
    for row in [view(true, false), view(false, true)] {
        assert_eq!(row["node_upload"]["received"], 262144);
        assert_eq!(row["node_upload"]["updating"], true);
    }
    drop(guard);
    assert!(view(false, true).get("node_upload").is_none());
}

#[derive(Serialize, utoipa::ToSchema)]
struct ProbeHistory {
    #[schema(max_items = 96)]
    items: Vec<jewel_store::ProbeSample>,
    /// Zero when automatic probing is disabled or unavailable for this server.
    interval_seconds: u32,
}

/// Latest checks first. Requires management or operator access.
#[utoipa::path(get, path = "/api/v1/servers/{id}/probe-history", operation_id = "server_probe_history", tag = "Servers",
    responses((status = 200, body = ProbeHistory), (status = 404, description = "Unknown server")))]
pub(super) async fn history(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return store_error(StoreError::Forbidden);
    };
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
    let result = store.probe_history(&id).await;
    if let Err(e) = store
        .check_server_access(token, &id, ServerAccess::Probe)
        .await
    {
        return store_error(e);
    }
    match result {
        Ok(items) => (
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(ProbeHistory {
                items,
                interval_seconds: interval,
            }),
        )
            .into_response(),
        Err(e) => store_error(e),
    }
}

pub(super) async fn manual(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return store_error(StoreError::Forbidden);
    };
    let actor = match store
        .check_server_access(token, &id, ServerAccess::Probe)
        .await
    {
        Ok(actor) => actor,
        Err(e) => return store_error(e),
    };
    let Some(guard) = Guard::acquire(&id) else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":"probe_busy"})),
        )
            .into_response();
    };
    let result = run(&store, guard, Some(&actor)).await;
    if let Err(e) = store
        .check_server_access(token, &id, ServerAccess::Probe)
        .await
    {
        return store_error(e);
    }
    result.unwrap_or_else(store_error)
}

async fn measure(options: SshConnectOptions, role: &str) -> Result<(Value, Value), ProbeFailure> {
    let started = Instant::now();
    let mut session = NodeSession::connect(options).await.map_err(|e| match e {
        SshClientError::FingerprintMismatch { .. } => ProbeFailure::Identity,
        SshClientError::Key(_)
        | SshClientError::Authentication
        | SshClientError::PublicKeyRejected
        | SshClientError::Decryption => ProbeFailure::Credentials,
        SshClientError::Timeout => ProbeFailure::Timeout,
        _ => ProbeFailure::Connection,
    })?;
    let worker = matches!(role, "worker" | "trusted");
    let mut result = capabilities(&mut session, worker).await;
    let _ = timeout(Duration::from_secs(1), session.close()).await;
    // Preserve successful node.info even when a restricted account cannot open
    // another channel. Never promote a failed sandbox based on file presence.
    if let Ok((node, _)) = &mut result {
        if worker
            && node["os"] == "linux"
            && (node["job_sandbox"] != 1 || (role == "worker" && node["agent_sandbox"] != 1))
        {
            let budget = Duration::from_secs(43)
                .saturating_sub(started.elapsed())
                .min(Duration::from_secs(5));
            if !budget.is_zero() {
                if let Ok(Some(checks)) = timeout(budget, session.worker_checks()).await {
                    node["worker_checks"] = json!(checks);
                }
            }
        }
    }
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
        Ok(options) => timeout(Duration::from_secs(45), measure(options, &server.role))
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
