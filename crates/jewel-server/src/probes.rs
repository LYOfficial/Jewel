// SPDX-License-Identifier: GPL-3.0-or-later
//! Periodic checks and operator-triggered checks share a per-host exclusion guard.
use super::*;
use jewel_ssh::{ConnectStage, SshClientError};
use jewel_store::ProbeFailure;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex, time::Instant};
use tokio::time::{timeout_at, Instant as Clock};

struct Upload {
    updating: bool,
    started: Instant,
    reused: usize,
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
                reused: 0,
                received: 0,
                total,
            }),
        );
    }

    pub(super) fn received(&self, prefix: usize, bytes: usize) {
        if let Some(Some(upload)) = ACTIVE.lock().unwrap().get_mut(&self.0) {
            upload.received = bytes.min(upload.total);
            upload.reused = prefix.min(upload.received);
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
    /// Verified prefix included in received, after the receiver accepted it.
    reused: usize,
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
                    reused: u.reused,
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
    guard.received(262144, 524288);
    assert!(Guard::acquire(&server.id).is_none());
    assert!(view(false, false).get("node_upload").is_none());
    for row in [view(true, false), view(false, true)] {
        assert_eq!(row["node_upload"]["reused"], 262144);
        assert_eq!(row["node_upload"]["received"], 524288);
        assert_eq!(row["node_upload"]["updating"], true);
    }
    guard.uploading(false, 600000);
    assert_eq!(view(true, false)["node_upload"]["reused"], 0);
    guard.received(262144, 262144);
    let first_install = view(false, true);
    assert_eq!(first_install["node_upload"]["updating"], false);
    assert_eq!(first_install["node_upload"]["reused"], 262144);
    assert!(view(false, false).get("node_upload").is_none());
    drop(guard);
    assert!(view(false, true).get("node_upload").is_none());
}

/// Latest checks first. Requires management or operator access.
#[utoipa::path(get, path = "/api/v1/servers/{id}/probe-history", operation_id = "server_probe_history", tag = "Servers",
    responses((status = 200, body = jewel_store::ProbeHistory), (status = 404, description = "Unknown server"), (status = 500)))]
pub(super) async fn history(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let token = server_access::member_session(&auth, &headers)?;
    store
        .visible_probe_history(token, &id, config::get().probes.interval_seconds)
        .await
        .map(private_json)
        .map_err(store_error)
}

#[derive(Serialize, utoipa::ToSchema)]
struct NodeSnapshot {
    #[serde(flatten)]
    info: jewel_node::NodeInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_checks: Option<jewel_ssh::WorkerChecks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build_cache: Option<BuildCacheSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_cleanup: Option<WorkspaceCleanup>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum BuildCacheSample {
    Measured { bytes: i64, idle_bytes: i64 },
    Unknown { unknown: bool },
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum WorkspaceCleanup {
    Report {
        removed: u64,
        errors: u64,
        pressure: bool,
    },
    Failed {
        failed: bool,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ProbeReceipt {
    server: jewel_store::ServerRecord,
    #[schema(value_type = NodeSnapshot)]
    node: Value,
    /// Null when the optional link measurement did not complete.
    #[schema(value_type = Option<relay::Link>, required = true)]
    link: Value,
}

impl ProbeReceipt {
    pub(super) fn job_capable(&self) -> bool {
        self.node["job_sandbox"] == 1
            && self.node["job_deadline"] == 1
            && (self.server.role != "trusted" || self.node["job_env_pipe"] == 1)
    }
}

/// Check a pinned host using management or operator access. No body is required.
#[utoipa::path(post, path = "/api/v1/servers/{id}/probe", operation_id = "probe_server", tag = "Servers",
    responses((status = 200, body = ProbeReceipt), (status = 404, description = "Unknown server"),
        (status = 409, description = "Unconfirmed or changed host identity, or server being removed"),
        (status = 429, description = "Probe busy"), (status = 502, description = "SSH or capability check failed")))]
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
        return api_error::response(StatusCode::TOO_MANY_REQUESTS, "probe_busy");
    };
    let result = run(&store, guard, Some(&actor)).await;
    if let Err(e) = store
        .check_server_access(token, &id, ServerAccess::Probe)
        .await
    {
        return store_error(e);
    }
    match result {
        Ok(receipt) => private_json(receipt),
        Err(response) => response,
    }
}

// Only connection and node.info can fail readiness. All subsequent exchanges
// share the original deadline, with two seconds reserved for returning the result.
#[derive(Clone, Copy)]
struct ProbeBudget(Clock);

impl ProbeBudget {
    fn start() -> Self {
        Self(Clock::now() + Duration::from_secs(45))
    }

    async fn required<T>(
        self,
        work: impl std::future::Future<Output = T>,
    ) -> Result<T, ProbeFailure> {
        if Clock::now() >= self.0 {
            return Err(ProbeFailure::Timeout);
        }
        timeout_at(self.0, work)
            .await
            .map_err(|_| ProbeFailure::Timeout)
    }

    async fn optional<T>(
        self,
        seconds: u64,
        work: impl std::future::Future<Output = T>,
    ) -> Option<T> {
        let end = self.0 - Duration::from_secs(2);
        let now = Clock::now();
        // timeout_at may poll the future even if the deadline has already passed.
        if now >= end {
            return None;
        }
        timeout_at(end.min(now + Duration::from_secs(seconds)), work)
            .await
            .ok()
    }
}

#[tokio::test(start_paused = true)]
async fn slow_probe_keeps_capabilities_without_starting_late_requests() {
    use tokio::time::sleep;
    let budget = ProbeBudget::start();
    let secs = Duration::from_secs;
    assert!(budget.required(sleep(secs(14))).await.is_ok());
    assert!(budget.required(sleep(secs(26))).await.is_ok());
    assert_eq!(budget.optional(8, sleep(secs(7))).await, None);
    assert_eq!(Clock::now(), budget.0 - secs(2));
    assert_eq!(
        budget.optional(5, async { panic!("late RPC") }).await,
        None::<()>
    );

    // A slow required reply still gets the full deadline. Short optional
    // limits must also work when the total budget is not close to exhaustion.
    let budget = ProbeBudget::start();
    assert!(budget.optional(5, sleep(secs(6))).await.is_none());
    assert_eq!(Clock::now(), budget.0 - secs(40));
    assert!(budget.required(sleep(secs(39))).await.is_ok());
    assert!(matches!(
        budget.required(sleep(secs(2))).await,
        Err(ProbeFailure::Timeout)
    ));
}

#[tokio::test]
async fn scheduled_probe_retries_a_dropped_banner_but_not_credentials_or_identity() {
    use russh::{
        keys::{Algorithm, HashAlg, PrivateKey},
        server,
    };
    use std::sync::Arc;
    use tokio::io::AsyncReadExt;

    enum Host {
        Interrupt,
        Reject,
        Accept,
    }
    impl server::Handler for Host {
        type Error = russh::Error;

        async fn auth_publickey(
            &mut self,
            _: &str,
            _: server::VerifiedPublicKey<'_>,
        ) -> Result<server::Auth, Self::Error> {
            match self {
                Self::Interrupt => Err(russh::Error::Disconnect),
                Self::Reject => Ok(server::Auth::reject()),
                // Authentication succeeds but the default handler denies channels.
                Self::Accept => Ok(server::Auth::Accept),
            }
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let server = SshServer {
        id: "intermittent".into(),
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        user: "probe".into(),
        host_key_fingerprint: key.public_key().fingerprint(HashAlg::Sha256).to_string(),
    };
    let config = Arc::new(server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let peer = async {
        // Manual failure, two scheduled failures, then a scheduled recovery.
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut id = [0; 4];
            stream.read_exact(&mut id).await.unwrap();
            assert_eq!(&id, b"SSH-");
        }
        for host in [
            Host::Accept,
            Host::Accept,
            Host::Interrupt,
            Host::Reject,
            Host::Accept,
        ] {
            let (stream, _) = listener.accept().await.unwrap();
            let (handle, session) = server::start_stream(config.clone(), stream, host)
                .await
                .unwrap();
            let _ = session.await;
            drop(handle);
        }
    };
    let client = async {
        let mut options = SshConnectOptions::managed(
            server,
            vec![],
            Arc::new(|| Err(SshClientError::Decryption)),
        );
        assert!(matches!(
            measure(options.clone(), "worker", false).await,
            Err(ProbeFailure::Handshake)
        ));
        assert!(matches!(
            measure(options.clone(), "worker", true).await,
            Err(ProbeFailure::HandshakeInterruptedTwice)
        ));
        // Reaching the credential loader requires a successful, pinned handshake.
        assert!(matches!(
            measure(options.clone(), "worker", true).await,
            Err(ProbeFailure::Credentials)
        ));
        let mut wrong = options.clone();
        wrong.server.host_key_fingerprint = "SHA256:wrong".into();
        assert!(matches!(
            measure(wrong, "worker", true).await,
            Err(ProbeFailure::Identity)
        ));
        options = SshConnectOptions::managed(
            options.server,
            vec![],
            Arc::new(|| Ok(PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap())),
        );
        assert!(matches!(
            measure(options.clone(), "worker", true).await,
            Err(ProbeFailure::LoginIncomplete)
        ));
        assert!(matches!(
            measure(options.clone(), "worker", true).await,
            Err(ProbeFailure::Credentials)
        ));
        assert!(matches!(
            measure(options.clone(), "worker", false).await,
            Err(ProbeFailure::NodeChannel)
        ));
        options
    };
    let (_, options) = timeout(Duration::from_secs(10), async {
        tokio::join!(peer, client)
    })
    .await
    .unwrap();
    drop(listener);
    assert!(matches!(
        measure(options, "worker", true).await,
        Err(ProbeFailure::Connection)
    ));
}

async fn measure(
    options: SshConnectOptions,
    role: &str,
    scheduled: bool,
) -> Result<(Value, Value), ProbeFailure> {
    let budget = ProbeBudget::start();
    let mut session = budget
        .required(NodeSession::connect_probe(options, scheduled))
        .await?
        .map_err(|(stage, e)| match e {
            // A root worker sends its identity request before node.info.
            SshClientError::RemoteExit(127) => ProbeFailure::Missing,
            SshClientError::FingerprintMismatch { .. } => ProbeFailure::Identity,
            SshClientError::Key(_)
            | SshClientError::Authentication
            | SshClientError::PublicKeyRejected
            | SshClientError::Decryption => ProbeFailure::Credentials,
            _ => match stage {
                ConnectStage::HandshakeInterruptedTwice => ProbeFailure::HandshakeInterruptedTwice,
                _ if matches!(e, SshClientError::Timeout) => ProbeFailure::Timeout,
                ConnectStage::Connect => ProbeFailure::Connection,
                ConnectStage::Handshake => ProbeFailure::Handshake,
                ConnectStage::Login => ProbeFailure::LoginIncomplete,
                ConnectStage::NodeChannel => ProbeFailure::NodeChannel,
            },
        })?;
    let worker = matches!(role, "worker" | "trusted");
    let result = capabilities(&mut session, worker, budget).await;
    let _ = budget.optional(1, session.close()).await;
    let (mut node, link) = result?;
    // Preserve successful node.info even when a restricted account cannot open
    // another channel. Never promote a failed sandbox based on file presence.
    if worker
        && node.info.os == "linux"
        && (node.info.job_sandbox != 1 || (role == "worker" && node.info.agent_sandbox != 1))
    {
        node.worker_checks = budget.optional(5, session.worker_checks()).await.flatten();
    }
    Ok((json!(node), json!(link)))
}

// Admit only consistent integer totals. A timeout or incomplete response must
// never look like a successful cleanup or expose arbitrary fields from a node.
fn cache_sample(report: &Value) -> Option<BuildCacheSample> {
    let bytes = report["bytes"].as_i64()?;
    let idle = report["idle_bytes"].as_i64()?;
    (0..=bytes)
        .contains(&idle)
        .then_some(BuildCacheSample::Measured {
            bytes,
            idle_bytes: idle,
        })
}

async fn capabilities(
    session: &mut NodeSession,
    worker: bool,
    budget: ProbeBudget,
) -> Result<(NodeSnapshot, Option<relay::Link>), ProbeFailure> {
    let response = budget
        .required(session.request(RpcRequest {
            id: 1,
            method: "node.info".into(),
            params: json!({}),
        }))
        .await?
        .map_err(|e| match e {
            SshClientError::RemoteExit(127) => ProbeFailure::Missing,
            SshClientError::Timeout => ProbeFailure::Timeout,
            _ => ProbeFailure::Channel,
        })?;
    let info = response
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
    let mut snapshot = NodeSnapshot {
        build_cache: info
            .docker
            .then_some(BuildCacheSample::Unknown { unknown: true }),
        workspace_cleanup: None,
        worker_checks: None,
        info,
    };
    if session.diagnostic_only() {
        snapshot.info.agent_sandbox = 0;
        snapshot.info.job_sandbox = 0;
        snapshot.info.job_env_pipe = 0;
        return Ok((snapshot, None));
    }
    let node = &snapshot.info;
    if worker && node.workspace_gc == 1 {
        let request = session.request(RpcRequest {
            id: 2,
            method: "workspace.gc".into(),
            params: json!({}),
        });
        let report = budget
            .optional(8, request)
            .await
            .and_then(Result::ok)
            .filter(|r| r.error.is_none())
            .and_then(|r| r.result)
            .and_then(|r| {
                Some(WorkspaceCleanup::Report {
                    removed: r["removed"].as_u64()?,
                    errors: r["errors"].as_u64()?,
                    pressure: r["pressure"].as_bool()?,
                })
            });
        let Some(report) = report else {
            // A timed-out RPC may still have a reply pending on this channel.
            snapshot.workspace_cleanup = Some(WorkspaceCleanup::Failed { failed: true });
            return Ok((snapshot, None));
        };
        snapshot.workspace_cleanup = Some(report);
    }
    // A slow optional link sample must not invalidate a successful capability check.
    let link = budget
        .optional(5, relay::measure(session, None))
        .await
        .and_then(Result::ok);
    // This is the last request: a timed-out channel cannot be reused. Never
    // issue a full docker.df on a worker or make the optional read a ready gate.
    if node.docker && node.cache_probe == 1 && link.is_some() {
        let request = session.request(RpcRequest {
            id: 5002,
            method: "node.build_cache".into(),
            params: json!({}),
        });
        if let Some(report) = budget
            .optional(5, request)
            .await
            .and_then(Result::ok)
            .filter(|r| r.error.is_none())
            .and_then(|r| r.result)
            .and_then(|v| cache_sample(&v))
        {
            snapshot.build_cache = Some(report);
        }
    }
    Ok((snapshot, link))
}

#[test]
fn cache_probe_filters_untrusted_fields_and_invalid_sizes() {
    let expected = json!({"bytes":8,"idle_bytes":0});
    assert_eq!(
        json!(cache_sample(
            &json!({"bytes":8,"idle_bytes":0,"description":"private"})
        )),
        expected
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
) -> Result<ProbeReceipt, Response> {
    let server = store.server(&guard.0).await.map_err(store_error)?;
    if server.host_key_confirmed == 0
        || server.host_key_fingerprint.trim().is_empty()
        || server.status == "revoking"
    {
        return Err(api_error::response(
            StatusCode::CONFLICT,
            "probe_unconfirmed",
        ));
    }
    let options = if actor.is_some() {
        enrollment::options(store, &server).await
    } else {
        enrollment::managed_options(store, &server).await
    };
    let measured = match options {
        Ok(options) => measure(options, &server.role, actor.is_none()).await,
        Err(StoreError::InvalidMasterKey | StoreError::InvalidValue(_)) => {
            Err(ProbeFailure::Credentials)
        }
        Err(e) => return Err(store_error(e)),
    };
    let server = store
        .record_server_probe(
            &server,
            actor,
            measured.as_ref().map(|(n, l)| (n, l)).map_err(|e| *e),
        )
        .await
        .map_err(store_error)?;
    match measured {
        Ok((node, link)) => Ok(ProbeReceipt { server, node, link }),
        Err(e) => {
            let status = if matches!(e, ProbeFailure::Identity) {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_GATEWAY
            };
            Err(api_error::with(
                status,
                e.code(),
                json!({"status":server.status}),
            ))
        }
    }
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
                // A manual check may have completed between selection and admission.
                if !db.probe_still_due(&id, seconds).await.unwrap_or(false) {
                    return;
                }
                if run(&db, guard, None)
                    .await
                    .is_err_and(|r| r.status() == StatusCode::INTERNAL_SERVER_ERROR)
                {
                    tracing::warn!(server_id = %id, "Cannot record scheduled server check");
                }
            });
            if active.len() >= 4 {
                break;
            }
        }
    }
}
