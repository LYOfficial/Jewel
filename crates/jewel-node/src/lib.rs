// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed node protocol and deployment planning primitives.
//!
//! The protocol stays typed and shell-free.  Process execution is exposed as
//! a bounded adapter so SSH and server lifecycle code can add their own RPC.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
pub use jewel_core::{HealthCheck, HealthProbe};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, watch, Mutex};

mod compose;
mod deployment_gate;
mod engine;
mod git_build;
mod job_artifacts;
mod listeners;
pub use listeners::{Inventory as ListenerInventory, PortAudit, PortPolicy};
#[cfg(any(target_os = "linux", test))]
mod registry_pull;
mod release_archives;
mod runtime;
mod sandbox;
mod storage;
mod workspace;
mod workspace_budget;
mod workspace_gc;

/// Synthetic exec status; a process exit code cannot be negative.
pub const WORKSPACE_LIMIT: i32 = -2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcRequest<T = serde_json::Value> {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: T,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcResponse<T = serde_json::Value> {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecSpawnRequest {
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ExecSpawnResponse {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecStartResponse {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecPollRequest {
    pub session_id: String,
    #[serde(default)]
    pub stdout_after: u64,
    #[serde(default)]
    pub stderr_after: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecPollResponse {
    pub session_id: String,
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_next: u64,
    pub stderr_next: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecCancelRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecCancelResponse {
    pub session_id: String,
    pub cancelled: bool,
    /// Older workers acknowledged only receipt of the cancellation request.
    #[serde(default)]
    pub stopped: bool,
}

struct ExecSession {
    cancel: Mutex<Option<oneshot::Sender<()>>>,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    status: watch::Receiver<Option<i32>>,
}

// Dropping a command future (timeout, cancellation, expired deployment lease)
// must stop shell descendants as well as the immediate process before rollback.
#[must_use = "keep the process group alive until the command finishes"]
pub struct CommandGroup(Option<u32>);

impl CommandGroup {
    pub fn spawn(
        command: &mut tokio::process::Command,
    ) -> Result<(tokio::process::Child, Self), CommandExecutionError> {
        #[cfg(unix)]
        command.process_group(0);
        let child = command.spawn().map_err(CommandExecutionError::Spawn)?;
        let group = Self(child.id());
        Ok((child, group))
    }

    fn stop(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(id) = self.0.take() {
            use nix::{
                errno::Errno,
                sys::signal::{killpg, Signal},
                unistd::Pid,
            };
            match killpg(Pid::from_raw(id as i32), Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

impl Drop for CommandGroup {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn exec_sessions() -> &'static Mutex<HashMap<String, Arc<ExecSession>>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<ExecSession>>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn validate_session_id(session_id: &str) -> Result<(), NodeRequestError> {
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err(NodeRequestError::InvalidParams(
            "invalid exec session_id".into(),
        ));
    }
    Ok(())
}

async fn drain_exec_output(
    mut pipe: impl tokio::io::AsyncRead + Unpin,
    output: Arc<Mutex<Vec<u8>>>,
) -> io::Result<()> {
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let size = match pipe.read(&mut buffer).await {
            Ok(0) => return Ok(()),
            Ok(size) => size,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        // Continue draining after the capture limit so writers cannot block.
        let mut output = output.lock().await;
        let remaining = LIMIT - output.len();
        output.extend_from_slice(&buffer[..size.min(remaining)]);
    }
}

async fn start_exec_session(
    request: ExecSpawnRequest,
) -> Result<ExecStartResponse, NodeRequestError> {
    validate_exec_request(&request)?;
    let mut command = tokio::process::Command::new(&request.argv[0]);
    command.args(&request.argv[1..]).envs(&request.env);
    if let Some(cwd) = request.cwd.as_deref() {
        command.current_dir(cwd);
    }
    spawn_session(command, None, request.timeout_ms.unwrap_or(30_000), None).await
}

async fn spawn_session(
    mut command: tokio::process::Command,
    task: Option<Vec<u8>>,
    timeout_ms: u64,
    workspace: Option<PathBuf>,
) -> Result<ExecStartResponse, NodeRequestError> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    if let Some(root) = &workspace {
        if !workspace_budget::headroom(root).await {
            return Err(NodeRequestError::StorageFull);
        }
    }
    command
        .stdin(if task.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let (mut child, mut group) = CommandGroup::spawn(&mut command)?;
    if let Some(input) = task {
        let mut pipe = child
            .stdin
            .take()
            .ok_or_else(|| NodeRequestError::InvalidParams("missing task pipe".into()))?;
        tokio::time::timeout_at(
            deadline.min(tokio::time::Instant::now() + Duration::from_secs(5)),
            pipe.write_all(&input),
        )
        .await
        .map_err(|_| CommandExecutionError::Timeout)?
        .map_err(CommandExecutionError::Spawn)?;
    }
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| NodeRequestError::InvalidParams("missing stdout pipe".into()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| NodeRequestError::InvalidParams("missing stderr pipe".into()))?;
    let (cancel_sender, mut cancel_receiver) = oneshot::channel();
    let stdout = Arc::new(Mutex::new(Vec::new()));
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let (finished, status) = watch::channel(None);
    let stdout_task = tokio::spawn(drain_exec_output(stdout_pipe, stdout.clone()));
    let stderr_task = tokio::spawn(drain_exec_output(stderr_pipe, stderr.clone()));
    tokio::spawn(async move {
        let (exited, interrupted) = tokio::select! {
            result = child.wait() => (Some(result), -1),
            _ = tokio::time::sleep_until(deadline) => (None, -1),
            _ = &mut cancel_receiver => (None, -1),
            _ = workspace_budget::watch(workspace.as_deref()) => (None, WORKSPACE_LIMIT),
        };
        // A closed watch without a final status means cleanup failed. Never
        // acknowledge a reusable workspace on that path, even after a panic.
        let signalled = group.stop();
        let mut code = match exited {
            Some(Ok(status)) => status.code().unwrap_or(-1),
            None if child.kill().await.is_ok() => interrupted,
            _ => return,
        };
        let drained = tokio::join!(stdout_task, stderr_task);
        if signalled.is_ok() && matches!(drained, (Ok(Ok(())), Ok(Ok(())))) {
            // Include fast commands and the last write before cancellation.
            if let Some(root) = &workspace {
                if code != WORKSPACE_LIMIT && !workspace_budget::within(root).await {
                    code = WORKSPACE_LIMIT;
                }
            }
            let _ = finished.send(Some(code));
        }
    });
    let session_id = format!("{}-{}", std::process::id(), next_session_id());
    exec_sessions().lock().await.insert(
        session_id.clone(),
        Arc::new(ExecSession {
            cancel: Mutex::new(Some(cancel_sender)),
            stdout,
            stderr,
            status,
        }),
    );
    Ok(ExecStartResponse { session_id })
}

fn next_session_id() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

// Poll offsets are byte offsets. Leave an incomplete final codepoint for the next
// poll so a split UTF-8 sequence cannot defeat the server's streaming redactor.
fn poll_text(bytes: &[u8], after: usize, finished: bool) -> (String, u64) {
    let mut end = bytes.len().min(after + 256 * 1024);
    if !finished || end < bytes.len() {
        let start = after.max(end.saturating_sub(3));
        for i in start..end {
            if bytes[i] >= 0xc2
                && std::str::from_utf8(&bytes[i..end]).is_err_and(|e| e.error_len().is_none())
            {
                end = i;
                break;
            }
        }
    }
    (
        String::from_utf8_lossy(&bytes[after..end]).into_owned(),
        end as u64,
    )
}

async fn poll_exec_session(request: ExecPollRequest) -> Result<ExecPollResponse, NodeRequestError> {
    validate_session_id(&request.session_id)?;
    let session = exec_sessions()
        .lock()
        .await
        .get(&request.session_id)
        .cloned()
        .ok_or_else(|| NodeRequestError::InvalidParams("unknown exec session".into()))?;
    let stdout = session.stdout.lock().await;
    let stderr = session.stderr.lock().await;
    let stdout_after = usize::try_from(request.stdout_after)
        .map_err(|_| NodeRequestError::InvalidParams("stdout_after is too large".into()))?
        .min(stdout.len());
    let stderr_after = usize::try_from(request.stderr_after)
        .map_err(|_| NodeRequestError::InvalidParams("stderr_after is too large".into()))?
        .min(stderr.len());
    // Observe closure before reading the final value: send may race this poll.
    let closed = session.status.has_changed().is_err();
    let status = *session.status.borrow();
    if closed && status.is_none() {
        exec_sessions().lock().await.remove(&request.session_id);
        return Err(NodeRequestError::InvalidParams(
            "exec cleanup failed".into(),
        ));
    }
    let (out, stdout_next) = poll_text(&stdout, stdout_after, status.is_some());
    let (err, stderr_next) = poll_text(&stderr, stderr_after, status.is_some());
    let drained = stdout_next == stdout.len() as u64 && stderr_next == stderr.len() as u64;
    let response = ExecPollResponse {
        session_id: request.session_id,
        status: status.filter(|_| drained),
        stdout: out,
        stderr: err,
        stdout_next,
        stderr_next,
    };
    drop(stdout);
    drop(stderr);
    if response.status.is_some() {
        exec_sessions().lock().await.remove(&response.session_id);
    }
    Ok(response)
}

async fn cancel_exec_session(
    request: ExecCancelRequest,
) -> Result<ExecCancelResponse, NodeRequestError> {
    validate_session_id(&request.session_id)?;
    let session = exec_sessions()
        .lock()
        .await
        .remove(&request.session_id)
        .ok_or_else(|| NodeRequestError::InvalidParams("unknown exec session".into()))?;
    let cancelled = session
        .cancel
        .lock()
        .await
        .take()
        .map(|sender| sender.send(()).is_ok())
        .unwrap_or(false);
    let mut status = session.status.clone();
    let code = *tokio::time::timeout(Duration::from_secs(5), status.wait_for(Option::is_some))
        .await
        .map_err(|_| CommandExecutionError::Timeout)?
        .map_err(|_| NodeRequestError::InvalidParams("exec cleanup failed".into()))?;
    if code == Some(WORKSPACE_LIMIT) {
        return Err(NodeRequestError::StorageFull);
    }
    Ok(ExecCancelResponse {
        session_id: request.session_id,
        cancelled,
        stopped: true,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ArtifactQuota {
    pub limit_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct NodeInfo {
    #[serde(default)]
    pub version: String,
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub parallelism: Option<usize>,
    pub memory_total_bytes: Option<u64>,
    pub disk_available_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_quota: Option<ArtifactQuota>,
    pub user_namespace: Option<bool>,
    pub systemd_user: Option<bool>,
    pub agent_runtime: Option<bool>,
    #[serde(default)]
    pub agent_sandbox: u8,
    #[serde(default)]
    pub planner_harness: u8,
    pub git: bool,
    #[serde(default)]
    pub git_build: u8,
    pub bubblewrap: bool,
    #[serde(default)]
    pub job_sandbox: u8,
    #[serde(default)]
    pub job_deadline: u8,
    #[serde(default)]
    pub job_env_pipe: u8,
    #[serde(default)]
    pub workspace_gc: u8,
    #[serde(default)]
    pub workspace_budget: u8,
    #[serde(default)]
    pub job_artifacts: u8,
    #[serde(default)]
    pub artifact_recovery: u8,
    #[serde(default)]
    pub archive_retention: u8,
    pub docker: bool,
    pub docker_rootless: Option<bool>,
    #[serde(default)]
    pub docker_rpc: u8,
    #[serde(default)]
    pub registry_pull: u8,
    #[serde(default)]
    pub image_retention: u8,
    #[serde(default)]
    pub docker_df: u8,
    #[serde(default)]
    pub cache_probe: u8,
    #[serde(default)]
    pub compose_preflight: u8,
    #[serde(default)]
    pub compose_digest: u8,
    #[serde(default)]
    pub deployment_policy: u8,
    #[serde(default)]
    pub manual_fence: u8,
    #[serde(default)]
    pub proxy_verify: u8,
    #[serde(default)]
    pub port_audit: u8,
    pub podman: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeHealth {
    pub status: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkProbeRequest {
    pub host: String,
    pub port: u16,
    #[serde(default = "default_link_probe_timeout_ms")]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkProbeResponse {
    pub host: String,
    pub port: u16,
    pub reachable: bool,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactHaveRequest {
    pub digests: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactHaveResponse {
    pub digests: Vec<String>,
}

pub const RELAY_CHUNK: usize = 512 * 1024;
pub const STORAGE_FULL: i32 = -32011;

#[derive(Deserialize)]
struct ArtifactPrepareRequest {
    digest: String,
    total_size: u64,
    chunks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactPutChunkRequest {
    pub digest: String,
    pub offset: u64,
    pub total_size: u64,
    pub data: String,
    #[serde(default)]
    pub encoding: Option<String>,
    #[serde(default)]
    pub complete: bool,
}

#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactPutChunkResponse {
    pub digest: String,
    pub received: u64,
    pub complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactGetChunkRequest {
    pub digest: String,
    pub offset: u64,
    #[serde(default = "default_artifact_chunk_size")]
    pub length: u64,
}

#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactGetChunkResponse {
    pub digest: String,
    pub offset: u64,
    pub total_size: u64,
    pub data: String,
    pub complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactRemoveRequest {
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactRemoveResponse {
    pub digest: String,
    pub removed: bool,
}

const fn default_artifact_chunk_size() -> u64 {
    4 * 1024 * 1024
}

const fn default_link_probe_timeout_ms() -> u64 {
    5_000
}

fn validate_link_probe_request(request: &LinkProbeRequest) -> Result<(), NodeRequestError> {
    if request.host.trim().is_empty() || request.host.contains('\0') {
        return Err(NodeRequestError::InvalidParams(
            "host must be non-empty and contain no NUL".into(),
        ));
    }
    if request.port == 0 {
        return Err(NodeRequestError::InvalidParams(
            "port must be non-zero".into(),
        ));
    }
    if request.timeout_ms == 0 || request.timeout_ms > 60_000 {
        return Err(NodeRequestError::InvalidParams(
            "timeout_ms must be between 1 and 60000".into(),
        ));
    }
    Ok(())
}

async fn link_probe(request: LinkProbeRequest) -> Result<LinkProbeResponse, NodeRequestError> {
    validate_link_probe_request(&request)?;
    let started = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_millis(request.timeout_ms),
        tokio::net::TcpStream::connect((request.host.as_str(), request.port)),
    )
    .await;
    match result {
        Ok(Ok(_stream)) => Ok(LinkProbeResponse {
            host: request.host,
            port: request.port,
            reachable: true,
            latency_ms: Some(started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64),
            error: None,
        }),
        Ok(Err(error)) => Ok(LinkProbeResponse {
            host: request.host,
            port: request.port,
            reachable: false,
            latency_ms: None,
            error: Some(error.to_string()),
        }),
        Err(_) => Ok(LinkProbeResponse {
            host: request.host,
            port: request.port,
            reachable: false,
            latency_ms: None,
            error: Some("link probe timed out".into()),
        }),
    }
}

#[derive(Debug, Error)]
pub enum NodeRequestError {
    #[error("invalid request parameters: {0}")]
    InvalidParams(String),
    #[error("unsupported node method: {0}")]
    UnsupportedMethod(String),
    #[error("command failed: {0}")]
    Command(#[from] CommandExecutionError),
    #[error("docker policy rejected request: {0}")]
    DockerPolicy(#[from] DockerPolicyError),
    #[error("deployment request failed: {0}")]
    Deployment(String),
    #[error("storage quota or disk reserve exceeded")]
    StorageFull,
}

pub fn validate_exec_request(request: &ExecSpawnRequest) -> Result<(), NodeRequestError> {
    if request.argv.is_empty() {
        return Err(NodeRequestError::InvalidParams(
            "argv must contain a program".into(),
        ));
    }
    if request
        .argv
        .iter()
        .any(|value| value.is_empty() || value.contains('\0'))
    {
        return Err(NodeRequestError::InvalidParams(
            "argv contains an empty or NUL argument".into(),
        ));
    }
    if request
        .env
        .iter()
        .any(|(key, value)| key.is_empty() || key.contains(['=', '\0']) || value.contains('\0'))
    {
        return Err(NodeRequestError::InvalidParams(
            "environment contains an invalid key or value".into(),
        ));
    }
    if let Some(cwd) = request.cwd.as_deref() {
        let path = Path::new(cwd);
        if !path.is_absolute() || cwd.contains('\0') {
            return Err(NodeRequestError::InvalidParams(
                "cwd must be an absolute path".into(),
            ));
        }
    }
    if request.timeout_ms.unwrap_or(30_000) == 0 || request.timeout_ms.unwrap_or(30_000) > 600_000 {
        return Err(NodeRequestError::InvalidParams(
            "timeout_ms must be between 1 and 600000".into(),
        ));
    }
    Ok(())
}

async fn run_argv(
    argv: &[String],
    cwd: Option<&str>,
    env: &BTreeMap<String, String>,
    timeout_after: Duration,
) -> Result<CommandOutput, CommandExecutionError> {
    let mut command = tokio::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .envs(env);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let (child, mut group) = CommandGroup::spawn(&mut command)?;
    let output = tokio::time::timeout(timeout_after, child.wait_with_output())
        .await
        .map_err(|_| CommandExecutionError::Timeout)?
        .map_err(CommandExecutionError::Spawn)?;
    if output.status.success() {
        // Successful deployment scripts may intentionally start a service.
        group.0 = None;
    }
    let stdout =
        String::from_utf8(output.stdout).map_err(|_| CommandExecutionError::InvalidUtf8)?;
    let stderr =
        String::from_utf8(output.stderr).map_err(|_| CommandExecutionError::InvalidUtf8)?;
    Ok(CommandOutput {
        status: output.status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

async fn run_health_check(check: &HealthCheck) -> Result<(), String> {
    match &check.probe {
        HealthProbe::Tcp { host, port } => tokio::net::TcpStream::connect((host.as_str(), *port))
            .await
            .map(|_| ())
            .map_err(|error| format!("TCP health check failed: {error}")),
        HealthProbe::Command { command } => {
            let output = run_argv(
                command,
                None,
                &BTreeMap::new(),
                Duration::from_millis(check.timeout_ms),
            )
            .await
            .map_err(|error| error.to_string())?;
            if output.status == 0 {
                Ok(())
            } else {
                Err(format!(
                    "health command exited with status {}",
                    output.status
                ))
            }
        }
        HealthProbe::Http {
            host,
            port,
            path,
            expected_status,
        } => {
            let mut stream = tokio::net::TcpStream::connect((host.as_str(), *port))
                .await
                .map_err(|error| format!("HTTP health check connection failed: {error}"))?;
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|error| format!("HTTP health check write failed: {error}"))?;
            let mut response = Vec::new();
            stream
                .take(8192)
                .read_to_end(&mut response)
                .await
                .map_err(|error| format!("HTTP health check read failed: {error}"))?;
            let status = response.split(|&b| b == b'\n').next().and_then(|line| {
                let line = std::str::from_utf8(line).ok()?.strip_suffix('\r')?;
                let mut fields = line.split(' ');
                if !matches!(fields.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
                    return None;
                }
                let code = fields.next()?;
                (code.len() == 3)
                    .then(|| code.parse::<u16>().ok())
                    .flatten()
            });
            if status == Some(*expected_status) {
                Ok(())
            } else {
                Err(format!(
                    "HTTP health check expected {expected_status}, got {status:?}"
                ))
            }
        }
    }
}

async fn run_health_check_with_retries(check: &HealthCheck) -> Result<(), String> {
    let mut last_error = String::from("health check failed");
    let mut streak = 0;
    for attempt in 1..=check.attempts {
        if attempt > 1 {
            tokio::time::sleep(Duration::from_millis(check.interval_ms)).await;
        }
        // Connection, write and response share one per-probe deadline.
        match tokio::time::timeout(
            Duration::from_millis(check.timeout_ms),
            run_health_check(check),
        )
        .await
        .unwrap_or_else(|_| Err("health check timed out".into()))
        {
            Ok(()) => {
                streak += 1;
                if streak == check.consecutive_successes {
                    return Ok(());
                }
            }
            Err(error) => {
                last_error = error;
                streak = 0;
            }
        }
        if streak + (check.attempts - attempt) < check.consecutive_successes {
            break;
        }
    }
    Err(last_error)
}

async fn probe_command(argv: &[&str]) -> bool {
    run_argv(
        &argv.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        None,
        &BTreeMap::new(),
        Duration::from_secs(2),
    )
    .await
    .is_ok_and(|result| result.status == 0)
}

fn disk_available(path: &Path) -> Option<u64> {
    disk_space(path).map(|(available, _)| available)
}

// Sample both counters on the same filesystem. Reserved blocks are not
// available to the SSH account, but still count towards total capacity.
fn disk_space(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let fs = nix::sys::statvfs::statvfs(path).ok()?;
        let bytes =
            |blocks| u64::try_from(u128::from(blocks) * u128::from(fs.fragment_size())).ok();
        Some((bytes(fs.blocks_available())?, bytes(fs.blocks())?))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn memory_total(meminfo: &str) -> Option<u64> {
    let mut fields = meminfo
        .lines()
        .find_map(|s| s.strip_prefix("MemTotal:"))?
        .split_whitespace();
    let kib = fields.next()?.parse::<u64>().ok()?;
    if fields.next()? != "kB" {
        return None;
    }
    kib.checked_mul(1024)
}

pub async fn node_info() -> NodeInfo {
    // A version string alone says nothing about kernel/container restrictions.
    let (
        docker_rootless,
        git,
        podman,
        bubblewrap,
        user_namespace,
        systemd_user,
        agent_runtime,
        agent_sandbox,
        sandbox,
        quota,
    ) = tokio::join!(
        engine::probe(),
        probe_command(&["git", "--version"]),
        probe_command(&["podman", "--version"]),
        probe_command(&[
            "bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--",
            "/usr/bin/true"
        ]),
        probe_command(&["unshare", "--user", "--map-root-user", "/usr/bin/true"]),
        probe_command(&["systemctl", "--user", "show", "--property=Version"]),
        runtime::Runtime::available(),
        runtime::Runtime::probe(),
        sandbox::probe(),
        tokio::task::spawn_blocking(|| storage::report(&node_state_root())),
    );
    let disk = disk_space(&node_state_root());
    NodeInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        hostname: std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".into()),
        parallelism: std::thread::available_parallelism().ok().map(usize::from),
        memory_total_bytes: std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| memory_total(&s)),
        disk_available_bytes: disk.map(|(available, _)| available),
        disk_total_bytes: disk.map(|(_, total)| total),
        artifact_quota: quota.ok(),
        user_namespace: Some(user_namespace),
        systemd_user: Some(systemd_user),
        agent_runtime: Some(agent_runtime),
        agent_sandbox: u8::from(agent_sandbox),
        planner_harness: 1,
        git,
        git_build: u8::from(git && cfg!(target_os = "linux")),
        bubblewrap,
        job_sandbox: u8::from(sandbox),
        job_deadline: 1,
        job_env_pipe: u8::from(sandbox),
        workspace_gc: u8::from(cfg!(target_os = "linux")),
        workspace_budget: u8::from(cfg!(target_os = "linux")),
        job_artifacts: 1,
        artifact_recovery: 1,
        archive_retention: u8::from(cfg!(all(target_os = "linux", target_pointer_width = "64"))),
        docker: docker_rootless.is_some(),
        docker_rootless,
        docker_rpc: 2,
        registry_pull: u8::from(cfg!(target_os = "linux")),
        image_retention: 1,
        docker_df: 1,
        cache_probe: u8::from(cfg!(unix)),
        compose_preflight: 1,
        compose_digest: u8::from(cfg!(target_os = "linux")),
        deployment_policy: 1,
        manual_fence: 1,
        proxy_verify: 1,
        port_audit: u8::from(cfg!(target_os = "linux")),
        podman,
    }
}

/// One stdio channel owns at most one attempt directory. No caller-supplied
/// absolute path is accepted for cleanup, even on EOF or a write failure.
#[derive(Default)]
pub struct NodeConnection {
    gate: Option<deployment_gate::Waiting>,
    workspace: Option<PathBuf>,
    workspace_lease: Option<workspace_gc::Lease>,
    sandbox: Option<sandbox::Attempt>,
    agent: Option<runtime::Channel>,
    handoff: workspace::Handoff,
}

impl NodeConnection {
    pub async fn shutdown(&mut self) {
        if let Some(waiting) = self.gate.take() {
            waiting.finish(false).await.ok();
        }
        if let Some(attempt) = &mut self.sandbox {
            attempt.stop().await;
        }
        if let Some(runtime::Channel {
            phase: runtime::Phase::Running { session, .. },
            ..
        }) = self.agent.take()
        {
            let _ = cancel_exec_session(ExecCancelRequest {
                session_id: session,
            })
            .await;
        }
    }

    // Only return regular text files named by completed edit/write calls. Do not
    // accept absolute paths, follow a link or walk the entire checkout.
    fn edited_files(&self, paths: &[serde_json::Value]) -> Option<BTreeMap<String, String>> {
        if paths.is_empty() || paths.len() > 16 {
            return None;
        }
        let repo = self.workspace.as_ref()?.join("repo");
        if repo.is_symlink() {
            return None;
        }
        let mut files = BTreeMap::new();
        for item in paths {
            let name = item.as_str()?;
            let mut file = repo.clone();
            for part in name.split('/') {
                if part.is_empty()
                    || part.ends_with(['.', ' '])
                    || part.contains(['\\', ':'])
                    || part.eq_ignore_ascii_case(".git")
                {
                    return None;
                }
                file.push(part);
                if file.is_symlink() {
                    return None;
                }
            }
            let info = file.symlink_metadata().ok()?;
            if !info.is_file() || info.len() > 128 * 1024 {
                return None;
            }
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&info) != 1 {
                return None;
            }
            files.insert(name.to_owned(), std::fs::read_to_string(file).ok()?);
        }
        Some(files)
    }

    fn open_workspace(
        &mut self,
        root: &Path,
        job_id: &str,
        attempt: u64,
    ) -> Result<PathBuf, String> {
        validate_session_id(job_id).map_err(|e| e.to_string())?;
        if self.workspace.is_some() || !(1..=10).contains(&attempt) || !root.is_absolute() {
            return Err("invalid or duplicate workspace".into());
        }
        let jobs = root.join("jobs");
        std::fs::create_dir_all(&jobs).map_err(|e| e.to_string())?;
        if jobs.is_symlink() {
            return Err("invalid workspace root".into());
        }
        workspace_gc::admit(root, &jobs)?;
        let path = jobs.join(format!("{job_id}-{attempt}-{}", next_session_id()));
        let mut dir = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.recursive(false)
            .create(&path)
            .map_err(|e| e.to_string())?;
        self.workspace_lease = workspace_gc::Lease::claim(root, &path).map_err(|e| {
            let _ = std::fs::remove_dir(&path);
            e.to_string()
        })?;
        self.workspace = Some(path.clone());
        Ok(path)
    }

    pub async fn dispatch(&mut self, request: RpcRequest) -> RpcResponse {
        use runtime::{Phase, Purpose};
        if self.gate.is_some() {
            return deployment_gate::respond(&mut self.gate, request).await;
        }
        if let Some(attempt) = &mut self.sandbox {
            return attempt.dispatch(request).await;
        }
        if let Some(agent) = &mut self.agent {
            if !agent.allows(&request.method, &request.params) {
                return invalid_params_response(request.id, "invalid agent operation".into());
            }
            match request.method.as_str() {
                "agent.checkout" | "agent.materialize" => {
                    let root = self.workspace.as_deref().expect("agent workspace");
                    let result = if request.method == "agent.checkout" {
                        agent.checkout(root, &request.params).await
                    } else {
                        agent.materialize(root).await
                    };
                    return if result.is_some() {
                        RpcResponse {
                            id: request.id,
                            result: Some(serde_json::json!(true)),
                            error: None,
                        }
                    } else {
                        invalid_params_response(request.id, "agent checkout failed".into())
                    };
                }
                "exec.poll" | "exec.cancel" => {
                    let Phase::Running { purpose, .. } = agent.phase else {
                        return invalid_params_response(request.id, "no active session".into());
                    };
                    let reply = dispatch_request(request).await;
                    if let Some(value) = &reply.result {
                        if value["stopped"] == true {
                            agent.phase = if purpose == Purpose::Single {
                                Phase::Handoff
                            } else {
                                Phase::Closed
                            };
                            self.handoff.stopped(&reply);
                        } else if value["status"].is_i64() {
                            // Failed groups can still have completed child patches in
                            // this final chunk. They may not export a publishable tree.
                            agent.phase = Phase::Finished {
                                purpose,
                                success: value["status"] == 0,
                            };
                        }
                    }
                    return reply;
                }
                _ => {}
            }
        }
        if matches!(
            request.method.as_str(),
            "workspace.attach" | "workspace.file" | "workspace.list"
        ) {
            return self.handoff.dispatch(self.workspace.as_deref(), request);
        }
        if request.method == "agent.child_diff" {
            let Some(repo) = self.workspace.as_ref().map(|path| path.join("repo")) else {
                return invalid_params_response(request.id, "workspace required".into());
            };
            let oid = request.params["patch_ref"].as_str().unwrap_or_default();
            if repo.is_symlink()
                || !repo.join(".git").is_dir()
                || repo.join(".git").is_symlink()
                || !matches!(oid.len(), 40 | 64)
                || !oid.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return invalid_params_response(request.id, "invalid child revision".into());
            }
            let result = tokio::time::timeout(Duration::from_secs(10), child_diff(&repo, oid))
                .await
                .ok()
                .flatten();
            return RpcResponse {
                id: request.id,
                result: Some(serde_json::json!(result)),
                error: None,
            };
        }
        if request.method == "agent.files" {
            return match request.params["paths"]
                .as_array()
                .and_then(|paths| self.edited_files(paths))
            {
                Some(files) => RpcResponse {
                    id: request.id,
                    result: Some(serde_json::json!(files)),
                    error: None,
                },
                None => invalid_params_response(request.id, "invalid edited file".into()),
            };
        }
        if request.method == "agent.run" || request.method == "bench.run" {
            let (Some(root), Some(agent)) = (&self.workspace, &mut self.agent) else {
                return invalid_params_response(request.id, "workspace required".into());
            };
            let bench = request.method == "bench.run";
            let repo = if bench {
                root.clone()
            } else {
                root.join("repo")
            };
            if !repo.is_dir() || repo.is_symlink() {
                return invalid_params_response(request.id, "missing checkout".into());
            }
            let mut task = request.params;
            let purpose = match (bench, task["mode"].as_str()) {
                (true, None) => Purpose::Evaluation,
                (false, Some("single")) => Purpose::Single,
                (false, Some("group")) => Purpose::Group,
                _ => return invalid_params_response(request.id, "invalid agent mode".into()),
            };
            if !task.is_object()
                || task.get("mock_responses").is_some()
                || task.get("model_url").is_some()
                || task["gateway_token"].as_str().is_none_or(str::is_empty)
            {
                return invalid_params_response(request.id, "invalid agent task".into());
            }
            task["model_url"] = serde_json::json!("jewel:gateway");
            task["workspace"] = serde_json::json!(if bench { "/work" } else { "/work/repo" });
            task["checkpoint_dir"] = serde_json::json!("/work/checkpoint");
            let input = task.to_string().into_bytes();
            if input.len() > 512 * 1024 {
                return invalid_params_response(request.id, "task too large".into());
            }
            let Ok(mut runtime) = runtime::Runtime::unpack() else {
                return invalid_params_response(request.id, "agent runtime unavailable".into());
            };
            if runtime.connect(agent.port).is_err() {
                return invalid_params_response(request.id, "agent gateway unavailable".into());
            }
            let Some(cmd) = runtime.command(root, &repo, bench) else {
                return invalid_params_response(request.id, "agent sandbox unavailable".into());
            };
            agent.phase = Phase::Closed;
            return match spawn_session(cmd, Some(input), 600_000, Some(root.clone())).await {
                Ok(session) => {
                    agent.phase = Phase::Running {
                        session: session.session_id.clone(),
                        purpose,
                        _runtime: runtime,
                    };
                    if purpose == Purpose::Single {
                        self.handoff.started(session.session_id.clone());
                    }
                    RpcResponse {
                        id: request.id,
                        result: Some(serde_json::json!(session)),
                        error: None,
                    }
                }
                Err(NodeRequestError::StorageFull) => storage_full_response(request.id),
                Err(_) => invalid_params_response(request.id, "agent launch failed".into()),
            };
        }
        if request.method == "agent.checkpoint" {
            let Some(root) = &self.workspace else {
                return invalid_params_response(request.id, "workspace required".into());
            };
            let directory = root.join("checkpoint");
            let mut files = BTreeMap::new();
            for name in [
                "transcript.ndjson",
                "tools.ndjson",
                "usage.json",
                "manifest.json",
                "plan.md",
            ] {
                let path = directory.join(name);
                if directory.is_symlink()
                    || !path
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
                {
                    return invalid_params_response(request.id, "invalid checkpoint file".into());
                }
                let Ok(content) = std::fs::read_to_string(path) else {
                    return invalid_params_response(request.id, "unreadable checkpoint".into());
                };
                files.insert(name, content);
            }
            return RpcResponse {
                id: request.id,
                result: Some(serde_json::json!(files)),
                error: None,
            };
        }
        if request.method == "deploy.proxy_plan" && self.workspace.is_none() {
            return deployment_gate::start(&mut self.gate, request).await;
        }
        let mut sandbox_deadline = None;
        let mut agent_port = None;
        if request.method == "sandbox.open" {
            let limit = jewel_core::MAX_WORKFLOW_MINUTES as u64 * 60_000;
            let budget = match request.params.get("budget_ms") {
                None => jewel_core::DEFAULT_JOB_MINUTES as u64 * 60_000,
                Some(value) => value.as_u64().unwrap_or_default(),
            };
            if !(1..=limit).contains(&budget) {
                return invalid_params_response(request.id, "invalid sandbox budget".into());
            }
            sandbox_deadline = Some(Instant::now() + Duration::from_millis(budget));
            if !sandbox::probe().await {
                return invalid_params_response(request.id, "job sandbox unavailable".into());
            }
        } else if request.method == "agent.open" {
            agent_port = request.params["gateway_port"]
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p > 0);
            if agent_port.is_none() || !runtime::Runtime::probe().await {
                return invalid_params_response(request.id, "agent sandbox unavailable".into());
            }
        } else {
            return dispatch_request(request).await;
        }
        let job = request.params["job_id"].as_str().unwrap_or_default();
        let attempt = request.params["attempt"].as_u64().unwrap_or_default();
        match self.open_workspace(&node_state_root(), job, attempt) {
            Ok(path) => {
                if let Some(deadline) = sandbox_deadline {
                    self.sandbox = Some(sandbox::Attempt::new(path.clone(), attempt, deadline));
                }
                if let Some(port) = agent_port {
                    self.agent = Some(runtime::Channel {
                        port,
                        phase: Phase::Fresh,
                    });
                }
                RpcResponse {
                    id: request.id,
                    result: Some(if sandbox_deadline.is_some() {
                        serde_json::json!({"path":path,"job_deadline":1,"job_env_pipe":1})
                    } else {
                        serde_json::json!({"agent_sandbox":1,"planner_harness":1})
                    }),
                    error: None,
                }
            }
            Err(error) if error == workspace_gc::DISK_ERROR => storage_full_response(request.id),
            Err(error) => invalid_params_response(request.id, error),
        }
    }
}

// The worker commits are local to this checkout and disappear with the SSH
// session. Read the commit and its parent list in the same invocation as the
// patch. Never return a truncated diff, stderr or binary blob contents.
pub const CHILD_DIFF_LIMIT: usize = 256 * 1024;
async fn child_diff(repo: &Path, oid: &str) -> Option<String> {
    let git = sandbox::command(
        repo.parent()?,
        &ExecSpawnRequest {
            argv: vec!["git".into()],
            cwd: Some(repo.to_str()?.into()),
            env: Default::default(),
            timeout_ms: None,
        },
    )
    .ok()?;
    read_child_diff(git, oid).await
}

async fn read_child_diff(mut git: tokio::process::Command, oid: &str) -> Option<String> {
    use std::process::Stdio;
    let mut child = git
        .args([
            "--no-replace-objects",
            "--no-pager",
            "-c",
            "diff.suppressBlankEmpty=false",
            "show",
            "--no-notes",
            "--no-show-signature",
            "--no-decorate",
            "--format=%H%x00%P",
            "--raw",
            "-z",
            "--patch",
            "--no-color",
            "--no-textconv",
            "--no-ext-diff",
            "--no-renames",
            "--submodule=short",
            "--unified=3",
            oid,
            "--",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take(CHILD_DIFF_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() > CHILD_DIFF_LIMIT || !child.wait().await.ok()?.success() {
        return None;
    }
    String::from_utf8(bytes).ok()
}

impl Drop for NodeConnection {
    fn drop(&mut self) {
        if let Some(path) = self.workspace.take() {
            if !path.parent().is_some_and(Path::is_symlink)
                && self.workspace_lease.as_ref().is_none_or(|l| l.owns(&path))
                && std::fs::remove_dir_all(path).is_ok()
            {
                if let Some(lease) = self.workspace_lease.take() {
                    lease.release();
                }
            }
        }
    }
}

pub async fn dispatch_request(
    request: RpcRequest<serde_json::Value>,
) -> RpcResponse<serde_json::Value> {
    let id = request.id;
    let result = match request.method.as_str() {
        "node.health" => serde_json::to_value(NodeHealth {
            status: "ok".into(),
            pid: std::process::id(),
        })
        .map_err(|error| NodeRequestError::InvalidParams(error.to_string())),
        "node.info" => serde_json::to_value(node_info().await)
            .map_err(|error| NodeRequestError::InvalidParams(error.to_string())),
        #[cfg(target_os = "linux")]
        "registry.pull" | "registry.status" => {
            registry_pull::dispatch(&request.method, request.params).await
        }
        "node.build_cache" if cfg!(unix) && request.params == serde_json::json!({}) => {
            engine::cache_probe()
                .await
                .ok_or_else(|| NodeRequestError::InvalidParams("build cache unavailable".into()))
        }
        "node.listeners"
            if cfg!(target_os = "linux") && request.params == serde_json::json!({}) =>
        {
            Ok(serde_json::json!(listeners::snapshot(false).await))
        }
        "workspace.gc" if cfg!(target_os = "linux") && request.params == serde_json::json!({}) => {
            tokio::task::spawn_blocking(|| workspace_gc::collect(&node_state_root()))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(|| NodeRequestError::InvalidParams("workspace cleanup failed".into()))
        }
        "node.relay_probe" => match request.params["sample"].as_str() {
            Some(sample) if sample.len() <= 32768 => Ok(serde_json::json!(sample.len())),
            _ => Err(NodeRequestError::InvalidParams(
                "invalid relay probe sample".into(),
            )),
        },
        "node.link_probe" => {
            let params: LinkProbeRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            link_probe(params).await.and_then(|result| {
                serde_json::to_value(result)
                    .map_err(|error| NodeRequestError::InvalidParams(error.to_string()))
            })
        }
        "artifact.have" => {
            let params: ArtifactHaveRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            artifact_have(params)
                .map_err(NodeRequestError::Deployment)
                .and_then(|result| {
                    serde_json::to_value(result)
                        .map_err(|error| NodeRequestError::Deployment(error.to_string()))
                })
        }
        "git.base" | "git.prepare" | "git.pull" | "git.archive" => {
            git_build::dispatch(&request.method, request.params).await
        }
        "job_artifact.put_chunk"
        | "job_artifact.upload"
        | "job_artifact.get_chunk"
        | "job_artifact.remove"
        | "job_artifact.abandon" => job_artifacts::dispatch(&request.method, request.params),
        "release_archive.remove" if cfg!(all(target_os = "linux", target_pointer_width = "64")) => {
            release_archives::dispatch(request.params)
        }
        "artifact.prepare" => {
            let receipt = match release_archives::transfer_receipt(&request.params) {
                Ok(receipt) => receipt,
                Err(error) => return invalid_params_response(id, error),
            };
            let params = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            artifact_prepare(params, receipt.as_deref()).and_then(|result| {
                serde_json::to_value(result)
                    .map_err(|error| NodeRequestError::Deployment(error.to_string()))
            })
        }
        "artifact.put_chunk" => {
            let receipt = match release_archives::transfer_receipt(&request.params) {
                Ok(receipt) => receipt,
                Err(error) => return invalid_params_response(id, error),
            };
            let params: ArtifactPutChunkRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            artifact_put_chunk(params, receipt.as_deref()).and_then(|result| {
                serde_json::to_value(result)
                    .map_err(|error| NodeRequestError::Deployment(error.to_string()))
            })
        }
        "artifact.get_chunk" => {
            let params: ArtifactGetChunkRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            artifact_get_chunk(params)
                .map_err(NodeRequestError::Deployment)
                .and_then(|result| {
                    serde_json::to_value(result)
                        .map_err(|error| NodeRequestError::Deployment(error.to_string()))
                })
        }
        "artifact.remove" => {
            let params: ArtifactRemoveRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            artifact_remove(params)
                .map_err(NodeRequestError::Deployment)
                .and_then(|result| {
                    serde_json::to_value(result)
                        .map_err(|error| NodeRequestError::Deployment(error.to_string()))
                })
        }
        "exec.spawn" => {
            let params: ExecSpawnRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => {
                    return RpcResponse {
                        id,
                        result: None,
                        error: Some(RpcError {
                            code: -32602,
                            message: error.to_string(),
                        }),
                    }
                }
            };
            if let Err(error) = validate_exec_request(&params) {
                Err(error)
            } else {
                let timeout_after = Duration::from_millis(params.timeout_ms.unwrap_or(30_000));
                run_argv(
                    &params.argv,
                    params.cwd.as_deref(),
                    &params.env,
                    timeout_after,
                )
                .await
                .and_then(|output| {
                    serde_json::to_value(ExecSpawnResponse {
                        status: output.status,
                        stdout: output.stdout,
                        stderr: output.stderr,
                    })
                    .map_err(|_| CommandExecutionError::InvalidUtf8)
                })
                .map_err(NodeRequestError::from)
            }
        }
        "exec.start" => {
            let params: ExecSpawnRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            start_exec_session(params).await.and_then(|result| {
                serde_json::to_value(result)
                    .map_err(|error| NodeRequestError::InvalidParams(error.to_string()))
            })
        }
        "exec.poll" => {
            let params: ExecPollRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            poll_exec_session(params).await.and_then(|result| {
                serde_json::to_value(result)
                    .map_err(|error| NodeRequestError::InvalidParams(error.to_string()))
            })
        }
        "exec.cancel" => {
            let params: ExecCancelRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            cancel_exec_session(params).await.and_then(|result| {
                serde_json::to_value(result)
                    .map_err(|error| NodeRequestError::InvalidParams(error.to_string()))
            })
        }
        method if docker_method_name(method).is_some() => {
            let docker_method = docker_method_name(method).expect("checked above");
            let params: DockerRpcParams = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => {
                    return RpcResponse {
                        id,
                        result: None,
                        error: Some(RpcError {
                            code: -32602,
                            message: error.to_string(),
                        }),
                    }
                }
            };
            match engine::execute(docker_method, params).await {
                Ok(value) => Ok(value),
                Err(error) => return docker_policy_error_response(id, error),
            }
        }
        "deploy.plan" => {
            let params: DeployPlanRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            deploy_plan(params)
                .await
                .map_err(NodeRequestError::Deployment)
        }
        "deploy.status" => {
            let params: DeployIdRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            deploy_status(&params.deployment_id)
                .map_err(NodeRequestError::Deployment)
                .and_then(|status| {
                    serde_json::to_value(status)
                        .map_err(|error| NodeRequestError::Deployment(error.to_string()))
                })
        }
        "deploy.reconcile" | "deploy.fence_manual" => {
            let params: DeployIdentity = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            reconcile_deployment(params, request.method == "deploy.reconcile")
                .map_err(NodeRequestError::Deployment)
                .and_then(|journal| {
                    serde_json::to_value(journal)
                        .map_err(|error| NodeRequestError::Deployment(error.to_string()))
                })
        }
        "deploy.cancel" => {
            let params: DeployIdRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            deploy_cancel(&params.deployment_id)
                .map_err(NodeRequestError::Deployment)
                .and_then(|status| {
                    serde_json::to_value(status)
                        .map_err(|error| NodeRequestError::Deployment(error.to_string()))
                })
        }
        "deploy.renew" => {
            let params: DeployRenewRequest = match serde_json::from_value(request.params) {
                Ok(params) => params,
                Err(error) => return invalid_params_response(id, error.to_string()),
            };
            deploy_renew(&params.deployment_id, params.lease_seconds)
                .map_err(NodeRequestError::Deployment)
                .and_then(|status| {
                    serde_json::to_value(status)
                        .map_err(|error| NodeRequestError::Deployment(error.to_string()))
                })
        }
        method => Err(NodeRequestError::UnsupportedMethod(method.into())),
    };
    match result {
        Ok(result) => RpcResponse {
            id,
            result: Some(result),
            error: None,
        },
        Err(error) => RpcResponse {
            id,
            result: None,
            error: Some(RpcError {
                code: match error {
                    NodeRequestError::UnsupportedMethod(_) => -32601,
                    NodeRequestError::StorageFull => STORAGE_FULL,
                    _ => -32000,
                },
                message: error.to_string(),
            }),
        },
    }
}

fn storage_full_response(id: u64) -> RpcResponse {
    RpcResponse {
        id,
        result: None,
        error: Some(RpcError {
            code: STORAGE_FULL,
            message: NodeRequestError::StorageFull.to_string(),
        }),
    }
}

fn invalid_params_response(id: u64, message: String) -> RpcResponse<serde_json::Value> {
    RpcResponse {
        id,
        result: None,
        error: Some(RpcError {
            code: -32602,
            message,
        }),
    }
}

fn docker_policy_error_response(
    id: u64,
    error: DockerPolicyError,
) -> RpcResponse<serde_json::Value> {
    RpcResponse {
        id,
        result: None,
        error: Some(RpcError {
            code: -32602,
            message: error.to_string(),
        }),
    }
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid JSON-RPC line: {0}")]
    Json(#[from] serde_json::Error),
    #[error("NDJSON line contains a newline")]
    Newline,
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

pub fn encode_line<T: Serialize>(value: &T) -> Result<String, ProtocolError> {
    let encoded = serde_json::to_string(value)?;
    if encoded.contains(['\r', '\n']) {
        return Err(ProtocolError::Newline);
    }
    Ok(format!("{encoded}\n"))
}

pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, ProtocolError> {
    Ok(serde_json::from_str(line.trim_end_matches(['\r', '\n']))?)
}

pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), ProtocolError> {
    writer.write_all(encode_line(value)?.as_bytes())?;
    writer.flush()?;
    Ok(())
}

pub fn read_messages<R: BufRead, T: DeserializeOwned>(
    reader: R,
) -> impl Iterator<Item = Result<T, ProtocolError>> {
    reader.lines().map(|line| match line {
        Ok(line) => decode_line(&line),
        Err(error) => Err(error.into()),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct DeployStep {
    pub id: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct DeploymentPlan {
    pub plan_id: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    pub steps: Vec<DeployStep>,
    #[serde(default)]
    pub rollback_steps: Vec<DeployStep>,
    #[serde(default)]
    pub health_check: Option<HealthCheck>,
    #[serde(default)]
    pub rollback_health_check: Option<HealthCheck>,
}

impl DeploymentPlan {
    pub fn requires_policy(&self) -> bool {
        self.timeout_seconds.is_some()
            || self
                .health_check
                .iter()
                .chain(&self.rollback_health_check)
                .any(HealthCheck::requires_stability_policy)
    }

    pub fn uses_compose(&self) -> bool {
        self.steps
            .iter()
            .chain(&self.rollback_steps)
            .any(compose::is_compose)
    }

    pub fn uses_digest(&self) -> bool {
        self.steps.iter().chain(&self.rollback_steps).any(|step| {
            compose::is_compose(step) && step.command.get(8).is_some_and(|s| s == "jewel-digest")
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeployPlanRequest {
    pub deployment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_policy: Option<PortPolicy>,
    pub plan: DeploymentPlan,
    #[serde(default = "default_lease_seconds")]
    pub lease_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeployIdRequest {
    pub deployment_id: String,
}

#[derive(Deserialize)]
struct DeployIdentity {
    deployment_id: String,
    plan_id: String,
    revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeployRenewRequest {
    pub deployment_id: String,
    #[serde(default = "default_lease_seconds")]
    pub lease_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "phase", content = "step", rename_all = "snake_case")]
pub enum PendingAction {
    Deploy(String),
    AuditPorts,
    Verify,
    VerifyProxy,
    Rollback(String),
    VerifyRollback,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct DeploymentJournal {
    pub deployment_id: String,
    pub plan_id: String,
    pub revision: String,
    pub state: String,
    pub next_step: usize,
    pub completed_steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_rollback_steps: Vec<String>,
    /// Written before dispatch, cleared with the receipt. This is an uncertainty
    /// boundary, not evidence that the command started or can safely be retried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_action: Option<PendingAction>,
    /// Only written together with a successful terminal receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_audit: Option<PortAudit>,
    // Both keys have always been emitted, including explicit nulls. A missing
    // key must not turn a damaged journal into a clean terminal receipt.
    #[serde(deserialize_with = "Option::deserialize")]
    #[cfg_attr(feature = "utoipa", schema(required = true))]
    pub last_error: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[cfg_attr(feature = "utoipa", schema(required = true))]
    pub lease_expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_phase: Option<String>,
}

impl DeploymentJournal {
    fn begin_action(&mut self, path: &Path, action: PendingAction) -> Result<(), String> {
        let _lock = journal_lock(path)?;
        // A renewal or cancellation may have arrived on another channel.
        *self = read_deployment_journal(&self.deployment_id)?;
        self.pending_action = Some(action);
        write_deployment_journal(path, self)
    }

    /// Older nodes used terminal states for lost executors and missing journals.
    /// Neither proves that the target is safe for another deployment.
    pub fn needs_inspection(&self) -> bool {
        self.state == "interrupted"
            || matches!(self.last_error.as_deref(),
            Some("deployment executor interrupted; verify target manually" |
                 "deployment journal missing; late execution blocked; verify target manually"))
    }
}

const fn default_lease_seconds() -> u64 {
    300
}

fn deployment_state_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("JEWEL_NODE_STATE_DIR") {
        return PathBuf::from(path).join("deploys");
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".jewel")
        .join("deploys")
}

fn node_state_root() -> PathBuf {
    deployment_state_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn artifact_path(digest: &str) -> Result<PathBuf, String> {
    artifact_file(digest, "")
}

fn artifact_file(digest: &str, prefix: &str) -> Result<PathBuf, String> {
    if digest.len() != 64
        || !digest
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err("artifact digest must be a 64-character hexadecimal SHA-256".into());
    }
    let dir = node_state_root().join("artifacts");
    let path = dir.join(format!("{prefix}{}", digest.to_ascii_lowercase()));
    if dir.is_symlink() || storage::validate(&path, &[""]).is_err() {
        return Err("invalid artifact storage".into());
    }
    Ok(path)
}

fn artifact_have(request: ArtifactHaveRequest) -> Result<ArtifactHaveResponse, String> {
    if request.digests.len() > 1024 {
        return Err("artifact.have accepts at most 1024 digests".into());
    }
    let mut digests = Vec::new();
    for digest in request.digests {
        let path = artifact_path(&digest)?;
        if path.is_file() {
            digests.push(digest.to_ascii_lowercase());
        }
    }
    Ok(ArtifactHaveResponse { digests })
}

fn file_digest(path: &Path) -> Result<String, String> {
    reader_digest(std::fs::File::open(path).map_err(|e| e.to_string())?)
}

fn reader_digest(mut file: impl std::io::Read) -> Result<String, String> {
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 32768];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(hex::encode(hash.finalize()));
        }
        hash.update(&buffer[..n]);
    }
}

// A file length alone cannot distinguish a verified prefix from a torn write.
// Repair only the temporary copy; replace the published file after full verification.
fn artifact_prepare(
    request: ArtifactPrepareRequest,
    receipt: Option<&str>,
) -> Result<ArtifactPutChunkResponse, NodeRequestError> {
    let path = artifact_path(&request.digest).map_err(NodeRequestError::Deployment)?;
    request.validate().map_err(NodeRequestError::Deployment)?;
    let _budget = storage::artifact(&path, request.total_size, true)?;
    prepare_at(path, request, Publication::Archive(receipt)).map_err(NodeRequestError::Deployment)
}

impl ArtifactPrepareRequest {
    fn validate(&self) -> Result<(), String> {
        if !(1..=64 * 1024 * 1024).contains(&self.total_size)
            || self.chunks.len() != self.total_size.div_ceil(RELAY_CHUNK as u64) as usize
            || self
                .chunks
                .iter()
                .any(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("invalid relay manifest".into());
        }
        Ok(())
    }
}

fn prepare_at(
    path: PathBuf,
    request: ArtifactPrepareRequest,
    publication: Publication<'_>,
) -> Result<ArtifactPutChunkResponse, String> {
    use std::io::Read;
    let digest = request.digest.to_ascii_lowercase();
    let total = request.total_size;
    let _lock = state_file_lock(&path)?;
    if path.is_file()
        && path.metadata().map_err(|e| e.to_string())?.len() == total
        && file_digest(&path)? == digest
    {
        if let Publication::Archive(receipt) = publication {
            release_archives::stamp(&path, receipt, false).map_err(|e| e.to_string())?;
        }
        return Ok(ArtifactPutChunkResponse {
            digest,
            received: total,
            complete: true,
        });
    }
    let part = path.with_extension("part");
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&part)
        .map_err(|e| e.to_string())?;
    let mut received = 0;
    let mut buffer = vec![0u8; RELAY_CHUNK];
    let mut hash = Sha256::new();
    for expected in request.chunks {
        let size = RELAY_CHUNK.min((total - received) as usize);
        let chunk = &mut buffer[..size];
        match file.read_exact(chunk) {
            Ok(()) if hex::encode(Sha256::digest(&*chunk)) == expected => (),
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.to_string()),
        }
        hash.update(chunk);
        received += size as u64;
    }
    file.set_len(received).map_err(|e| e.to_string())?;
    file.sync_data().map_err(|e| e.to_string())?;
    drop(file);
    if received == total {
        if hex::encode(hash.finalize()) != digest {
            return Err("inconsistent relay manifest".into());
        }
        if let Publication::Archive(receipt) = publication {
            release_archives::stamp(&part, receipt, true).map_err(|e| e.to_string())?;
        }
        std::fs::rename(part, &path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if matches!(publication, Publication::Archive(Some(_))) {
            std::fs::File::open(path.parent().unwrap())
                .and_then(|dir| dir.sync_all())
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(ArtifactPutChunkResponse {
        digest,
        received,
        complete: received == total,
    })
}

fn artifact_put_chunk(
    request: ArtifactPutChunkRequest,
    receipt: Option<&str>,
) -> Result<ArtifactPutChunkResponse, NodeRequestError> {
    if receipt.is_some() && (!request.complete || request.total_size > git_build::MAX) {
        return Err(NodeRequestError::InvalidParams(
            "invalid archive frame".into(),
        ));
    }
    let final_path = artifact_path(&request.digest).map_err(NodeRequestError::Deployment)?;
    let data = decode_chunk(&request).map_err(NodeRequestError::Deployment)?;
    let _budget = storage::artifact(&final_path, request.total_size, false)?;
    write_chunk(
        final_path,
        &request.digest,
        request.offset,
        request.total_size,
        request.complete,
        &data,
        Publication::Archive(receipt),
    )
    .map_err(NodeRequestError::Deployment)
}

impl ArtifactPutChunkRequest {
    /// Validate the same bounded decoded range at both sides of the relay.
    pub fn checked_end(&self) -> Result<u64, String> {
        decode_chunk(self).map(|data| self.offset + data.len() as u64)
    }
}

fn decode_chunk(request: &ArtifactPutChunkRequest) -> Result<Vec<u8>, String> {
    if request.total_size == 0 || request.total_size > 4 * 1024 * 1024 * 1024 {
        return Err("total_size must be between 1 and 4294967296".into());
    }
    if request.offset > request.total_size {
        return Err("artifact chunk offset exceeds total_size".into());
    }
    let encoded = BASE64
        .decode(request.data.as_bytes())
        .map_err(|error| format!("artifact chunk is not valid base64: {error}"))?;
    let data = match request.encoding.as_deref().unwrap_or("identity") {
        "identity" => encoded,
        "zstd" => zstd::bulk::decompress(&encoded, 4 * 1024 * 1024)
            .map_err(|error| format!("artifact zstd chunk could not be decoded: {error}"))?,
        encoding => return Err(format!("unsupported artifact encoding `{encoding}`")),
    };
    if data.is_empty() || data.len() > 4 * 1024 * 1024 {
        return Err("artifact chunk must contain between 1 and 4194304 decoded bytes".into());
    }
    let end = request
        .offset
        .checked_add(data.len() as u64)
        .ok_or_else(|| "artifact chunk size overflow".to_owned())?;
    if end > request.total_size {
        return Err("artifact chunk exceeds total_size".into());
    }
    Ok(data)
}

enum Publication<'a> {
    Job(&'a str),
    Archive(Option<&'a str>),
    Bundle,
}

fn write_chunk(
    final_path: PathBuf,
    digest: &str,
    offset: u64,
    total: u64,
    complete: bool,
    data: &[u8],
    publication: Publication<'_>,
) -> Result<ArtifactPutChunkResponse, String> {
    let mut lock = state_file_lock(&final_path)?;
    let part_path = final_path.with_extension("part");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&part_path)
        .map_err(|error| error.to_string())?;
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| error.to_string())?;
    std::io::Write::write_all(&mut file, data).map_err(|error| error.to_string())?;
    file.sync_data().map_err(|error| error.to_string())?;
    let received = file.metadata().map_err(|error| error.to_string())?.len();
    if complete {
        if received != total {
            return Err(format!(
                "artifact is incomplete: received {received} bytes, expected {}",
                total
            ));
        }
        drop(file);
        let actual = file_digest(&part_path)?;
        if actual != digest.to_ascii_lowercase() {
            return Err("artifact digest does not match content".into());
        }
    }
    // A crash after publishing must never leave the previous receipt valid.
    // Keep both locks through verification, fencing and the final rename.
    if let Publication::Job(receipt) = publication {
        lock.seek(SeekFrom::End(-32))
            .and_then(|_| lock.write_all(receipt.as_bytes()))
            .and_then(|_| lock.sync_data())
            .map_err(|error| error.to_string())?;
    }
    if complete {
        if let Publication::Archive(receipt) = publication {
            if final_path.is_file()
                && final_path.metadata().is_ok_and(|m| m.len() == total)
                && file_digest(&final_path)? == digest.to_ascii_lowercase()
            {
                // A delayed last frame must not overwrite a newly reused tar.
                release_archives::stamp(&final_path, receipt, false).map_err(|e| e.to_string())?;
                std::fs::remove_file(&part_path).map_err(|e| e.to_string())?;
                return Ok(ArtifactPutChunkResponse {
                    digest: digest.to_ascii_lowercase(),
                    received,
                    complete,
                });
            }
            release_archives::stamp(&part_path, receipt, true).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&part_path, &final_path).map_err(|error| error.to_string())?;
    }
    #[cfg(unix)]
    if matches!(publication, Publication::Job(_))
        || (complete && matches!(publication, Publication::Archive(Some(_))))
    {
        std::fs::File::open(final_path.parent().unwrap())
            .and_then(|dir| dir.sync_all())
            .map_err(|error| error.to_string())?;
    }
    Ok(ArtifactPutChunkResponse {
        digest: digest.to_ascii_lowercase(),
        received,
        complete,
    })
}

fn artifact_get_chunk(
    request: ArtifactGetChunkRequest,
) -> Result<ArtifactGetChunkResponse, String> {
    let path = artifact_path(&request.digest)?;
    read_chunk(path, request)
}

fn read_chunk(
    path: PathBuf,
    request: ArtifactGetChunkRequest,
) -> Result<ArtifactGetChunkResponse, String> {
    if request.length == 0 || request.length > 4 * 1024 * 1024 {
        return Err("artifact chunk length must be between 1 and 4194304".into());
    }
    let mut file = std::fs::File::open(&path).map_err(|error| error.to_string())?;
    let total_size = file.metadata().map_err(|error| error.to_string())?.len();
    if request.offset > total_size {
        return Err("artifact chunk offset exceeds artifact size".into());
    }
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(request.offset))
        .map_err(|error| error.to_string())?;
    let mut data = vec![0; request.length.min(total_size - request.offset) as usize];
    file.read_exact(&mut data)
        .map_err(|error| error.to_string())?;
    let complete = request.offset + data.len() as u64 == total_size;
    Ok(ArtifactGetChunkResponse {
        digest: request.digest.to_ascii_lowercase(),
        offset: request.offset,
        total_size,
        data: BASE64.encode(data),
        complete,
    })
}

fn artifact_remove(request: ArtifactRemoveRequest) -> Result<ArtifactRemoveResponse, String> {
    let path = artifact_path(&request.digest)?;
    let _budget = storage::artifact_lock(&path).map_err(|_| "invalid artifact storage")?;
    let part_path = path.with_extension("part");
    let removed = path.exists() || part_path.exists();
    // An idempotent remove should not create a digest lock on a miss.
    if removed {
        let _lock = state_file_lock(&path)?;
        for file in [&path, &part_path] {
            release_archives::allow_legacy_remove(file).map_err(|_| "archive receipt required")?;
        }
        for file in [&path, &part_path] {
            if file.exists() {
                std::fs::remove_file(file).map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(ArtifactRemoveResponse {
        digest: request.digest.to_ascii_lowercase(),
        removed,
    })
}

fn deployment_path(deployment_id: &str) -> Result<PathBuf, String> {
    if deployment_id.is_empty()
        || deployment_id.len() > 128
        || !deployment_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err("deployment_id is unsafe".into());
    }
    Ok(deployment_state_dir().join(format!("{deployment_id}.json")))
}

pub fn validate_deployment_plan(request: &DeployPlanRequest) -> Result<(), String> {
    deployment_path(&request.deployment_id)?;
    if request.plan.uses_digest() {
        validate_digest_plan(&request.plan)?;
        if request.port_policy.is_none() {
            return Err("Compose digest requires port audit".into());
        }
    }
    if let Some(policy) = &request.port_policy {
        if policy.declared.len() > 32 || policy.declared.contains(&0) {
            return Err("invalid deployment port policy".into());
        }
        if policy.block && request.plan.rollback_steps.is_empty() {
            return Err("blocking port audit requires rollback steps".into());
        }
    }
    if request.plan.plan_id.is_empty() || request.plan.revision.is_empty() {
        return Err("plan_id and revision are required".into());
    }
    if request.plan.steps.len() > 128 || request.plan.rollback_steps.len() > 128 {
        return Err("deployment plan contains too many steps".into());
    }
    if request.lease_seconds == 0 || request.lease_seconds > 86_400 {
        return Err("lease_seconds must be between 1 and 86400".into());
    }
    for step in request
        .plan
        .steps
        .iter()
        .chain(request.plan.rollback_steps.iter())
    {
        validate_deploy_step(step)?;
    }
    if request
        .plan
        .timeout_seconds
        .is_some_and(|s| !(1..=86400).contains(&s))
    {
        return Err("timeout_seconds must be between 1 and 86400".into());
    }
    for check in request
        .plan
        .health_check
        .iter()
        .chain(&request.plan.rollback_health_check)
    {
        check.validate()?;
    }
    Ok(())
}

// The marker is internal to the node, never a Docker subcommand. Pin the
// forward and rollback halves together before journaling any side effect.
fn validate_digest_plan(plan: &DeploymentPlan) -> Result<(), String> {
    use jewel_core::registry::digest_repository;
    const INVALID: &str = "invalid Compose digest plan";
    let ([forward], [rollback]) = (plan.steps.as_slice(), plan.rollback_steps.as_slice()) else {
        return Err(INVALID.into());
    };
    let [docker, compose, directory, dir, project, name, file, path, marker, service, image] =
        forward.command.as_slice()
    else {
        return Err(INVALID.into());
    };
    let identifier = |v: &str| {
        (1..=63).contains(&v.len())
            && v.bytes().enumerate().all(|(i, b)| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && matches!(b, b'_' | b'-'))
            })
    };
    let Some(old) = rollback.command.get(10) else {
        return Err(INVALID.into());
    };
    if forward.id != "switch"
        || rollback.id != "rollback"
        || docker != "docker"
        || compose != "compose"
        || directory != "--project-directory"
        || project != "--project-name"
        || file != "-f"
        || marker != "jewel-digest"
        || !identifier(name)
        || !identifier(service)
        || !dir.starts_with('/')
        || dir == "/"
        || !path.starts_with(&format!("{}/", dir.strip_suffix('/').unwrap_or(dir)))
        || path[1..].split('/').any(|s| matches!(s, "" | "." | ".."))
        || path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':'))
        || rollback.command.len() != 11
        || rollback.command[..10] != forward.command[..10]
        || plan.health_check.is_none()
        || plan.rollback_health_check.is_none()
        || forward.environment != rollback.environment
        || forward.environment.keys().any(|key| {
            !matches!(
                key.as_str(),
                "JEWEL_ARCHIVE_SHA256" | "JEWEL_REVISION" | "JEWEL_ROLLBACK_REVISION"
            )
        })
        || image == old
        || digest_repository(image).is_none()
        || digest_repository(image) != digest_repository(old)
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn validate_deploy_step(step: &DeployStep) -> Result<(), String> {
    if step.id.is_empty()
        || step.id.len() > 128
        || !step
            .id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err("deployment step id is unsafe".into());
    }
    validate_exec_request(&ExecSpawnRequest {
        argv: step.command.clone(),
        cwd: None,
        env: step.environment.clone(),
        timeout_ms: Some(600_000),
    })
    .map_err(|error| error.to_string())
}

fn now_epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn write_deployment_journal(path: &Path, journal: &DeploymentJournal) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "deployment journal has no parent".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    let encoded = serde_json::to_vec_pretty(journal).map_err(|error| error.to_string())?;
    let mut file = std::fs::File::create(&temporary).map_err(|e| e.to_string())?;
    file.write_all(&encoded)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(temporary, path).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    std::fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(())
}

// Independent SSH channels are separate processes. Hold the writer lock only
// across journal read/modify/rename, never while awaiting a deployment command.
fn journal_lock(path: &Path) -> Result<std::fs::File, String> {
    state_file_lock(path)
}

fn state_file_lock(path: &Path) -> Result<std::fs::File, String> {
    let parent = path.parent().ok_or("missing state directory")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}

fn execution_lock(path: &Path) -> Result<Option<std::fs::File>, String> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("owner"))
        .map_err(|e| e.to_string())?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.to_string()),
    }
}

fn read_deployment_journal(deployment_id: &str) -> Result<DeploymentJournal, String> {
    let path = deployment_path(deployment_id)?;
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let journal: DeploymentJournal =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if journal.deployment_id != deployment_id
        || journal.next_step != journal.completed_steps.len()
        || journal.next_step > 128
        || journal.completed_rollback_steps.len() > 128
        || (journal.state == "running") != journal.lease_expires_at.is_some()
    {
        return Err("inconsistent deployment journal".into());
    }
    Ok(journal)
}

fn lease_expired(journal: &DeploymentJournal) -> bool {
    journal
        .lease_expires_at
        .is_some_and(|expires| expires <= now_epoch_seconds())
}

fn interruption(
    journal: &DeploymentJournal,
    deadline: tokio::time::Instant,
) -> Option<&'static str> {
    if journal.state == "cancelling" {
        Some("deployment cancelled")
    } else if lease_expired(journal) {
        Some("deployment lease expired")
    } else if tokio::time::Instant::now() >= deadline {
        Some("deployment timed out")
    } else {
        None
    }
}

async fn guarded_action<T, F: std::future::Future<Output = Result<T, String>>>(
    id: &str,
    deadline: tokio::time::Instant,
    action: F,
) -> Result<T, String> {
    tokio::pin!(action);
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        let current = read_deployment_journal(id)?;
        if let Some(reason) = interruption(&current, deadline) {
            return Err(reason.to_owned());
        }
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => return Err("deployment timed out".into()),
            _ = tick.tick() => (),
            result = &mut action => return result,
        }
    }
}

async fn rollback(
    path: &Path,
    plan: &DeploymentPlan,
    projects: &compose::Projects<'_>,
    mut journal: DeploymentJournal,
    phase: &str,
    reason: String,
) -> Result<serde_json::Value, String> {
    journal.lease_expires_at = None;
    journal.last_error = Some(reason.clone());
    journal.failure_phase = Some(phase.into());
    journal.pending_action = None;
    let has_rollback = !plan.rollback_steps.is_empty() && projects.rollback_needed();
    journal.state = if has_rollback {
        "rolling_back"
    } else {
        "failed"
    }
    .into();
    {
        let _lock = journal_lock(path)?;
        write_deployment_journal(path, &journal)?;
    }
    if has_rollback {
        let result = async {
            for step in &plan.rollback_steps {
                journal.begin_action(path, PendingAction::Rollback(step.id.clone()))?;
                projects.run(step, Duration::from_secs(1800)).await?;
                let _lock = journal_lock(path)?;
                journal.pending_action = None;
                journal.completed_rollback_steps.push(step.id.clone());
                write_deployment_journal(path, &journal)?;
            }
            if let Some(check) = &plan.rollback_health_check {
                journal.begin_action(path, PendingAction::VerifyRollback)?;
                run_health_check_with_retries(check)
                    .await
                    .map_err(|error| format!("health: {error}"))?;
            }
            projects.verify(true).await?;
            Ok::<_, String>(())
        }
        .await;
        journal.pending_action = None;
        match result {
            Ok(()) => journal.state = "rolled_back".into(),
            Err(error) => {
                journal.state = "rollback_failed".into();
                journal.last_error = Some(format!("{reason}; rollback: {error}"));
            }
        }
        let _lock = journal_lock(path)?;
        write_deployment_journal(path, &journal)?;
    }
    serde_json::to_value(journal).map_err(|e| e.to_string())
}

async fn deploy_plan(request: DeployPlanRequest) -> Result<serde_json::Value, String> {
    execute_plan(request, None).await
}

async fn execute_plan(
    request: DeployPlanRequest,
    gate: Option<deployment_gate::Gate>,
) -> Result<serde_json::Value, String> {
    validate_deployment_plan(&request)?;
    let path = deployment_path(&request.deployment_id)?;
    let lock = journal_lock(&path)?;
    if path.try_exists().map_err(|e| e.to_string())? {
        let existing = read_deployment_journal(&request.deployment_id)?;
        if existing.deployment_id != request.deployment_id
            || existing.plan_id != request.plan.plan_id
            || existing.revision != request.plan.revision
        {
            return Err("deployment_id already belongs to another plan".into());
        }
        return serde_json::to_value(existing).map_err(|error| error.to_string());
    }
    let _owner = execution_lock(&path)?.ok_or("deployment already in progress")?;
    // One monotonic budget for preflight, all forward steps and verification.
    // Renewal extends ownership only. Rollback retains its own step limits.
    let budget = Duration::from_secs(request.plan.timeout_seconds.unwrap_or(1800));
    let deadline = tokio::time::Instant::now() + budget;
    let mut journal = DeploymentJournal {
        deployment_id: request.deployment_id.clone(),
        plan_id: request.plan.plan_id.clone(),
        revision: request.plan.revision.clone(),
        state: "running".into(),
        next_step: 0,
        completed_steps: Vec::new(),
        completed_rollback_steps: Vec::new(),
        pending_action: None,
        proxy_verified: None,
        port_audit: None,
        last_error: None,
        failure_phase: None,
        lease_expires_at: Some(now_epoch_seconds().saturating_add(request.lease_seconds)),
    };
    write_deployment_journal(&path, &journal)?;
    drop(lock);
    // Validate all projects before any mutation, including hooks or image pulls.
    // A rejected preflight must not execute rollback commands either.
    let mut projects = compose::Projects::default();
    let compose = request.plan.uses_compose();
    let preflight = async {
        if compose {
            projects.prepare(&request.plan).await?;
        }
        let Some(policy) = &request.port_policy else {
            return Ok(None);
        };
        let before = listeners::snapshot(compose).await;
        if policy.block && !before.complete {
            return Err("port audit unavailable".into());
        }
        Ok(Some((policy, before)))
    };
    let baseline = match guarded_action(&request.deployment_id, deadline, preflight).await {
        Ok(baseline) => baseline,
        Err(reason) => {
            let _lock = journal_lock(&path)?;
            if reason == "port audit unavailable" {
                journal.port_audit = Some(PortAudit {
                    block: true,
                    complete: false,
                    port_exposed: Vec::new(),
                });
            }
            journal.state = "failed".into();
            journal.failure_phase = Some("preflight".into());
            journal.lease_expires_at = None;
            journal.last_error = Some(reason);
            write_deployment_journal(&path, &journal)?;
            return serde_json::to_value(journal).map_err(|e| e.to_string());
        }
    };
    for (index, step) in request.plan.steps.iter().enumerate() {
        journal.begin_action(&path, PendingAction::Deploy(step.id.clone()))?;
        let result =
            guarded_action(&request.deployment_id, deadline, projects.run(step, budget)).await;
        if let Err(reason) = result {
            return rollback(&path, &request.plan, &projects, journal, "deploy", reason).await;
        }
        let _lock = journal_lock(&path)?;
        journal = read_deployment_journal(&request.deployment_id)?;
        journal.completed_steps.push(step.id.clone());
        journal.pending_action = None;
        journal.next_step = index + 1;
        write_deployment_journal(&path, &journal)?;
    }
    if let Some(check) = &request.plan.health_check {
        journal.begin_action(&path, PendingAction::Verify)?;
        if let Err(reason) = guarded_action(
            &request.deployment_id,
            deadline,
            run_health_check_with_retries(check),
        )
        .await
        {
            return rollback(&path, &request.plan, &projects, journal, "verify", reason).await;
        }
    }
    if let Some((policy, before)) = baseline {
        journal.begin_action(&path, PendingAction::AuditPorts)?;
        let after = match guarded_action(&request.deployment_id, deadline, async {
            Ok(listeners::snapshot(compose || before.engine).await)
        })
        .await
        {
            Ok(after) => after,
            Err(reason) => {
                return rollback(&path, &request.plan, &projects, journal, "verify", reason).await
            }
        };
        let audit = policy.compare(before, after);
        let blocked = policy.block && !audit.clear();
        let reason = if audit.complete {
            "port_exposed"
        } else {
            "port audit unavailable"
        };
        {
            let _lock = journal_lock(&path)?;
            journal = read_deployment_journal(&request.deployment_id)?;
            journal.port_audit = Some(audit);
            write_deployment_journal(&path, &journal)?;
        }
        if blocked {
            return rollback(
                &path,
                &request.plan,
                &projects,
                journal,
                "verify",
                reason.into(),
            )
            .await;
        }
    }
    let proxy_verified = gate.is_some();
    if let Some(gate) = gate {
        journal.begin_action(&path, PendingAction::VerifyProxy)?;
        if let Err(reason) =
            guarded_action(&request.deployment_id, deadline, gate.verify(&journal)).await
        {
            return rollback(&path, &request.plan, &projects, journal, "verify", reason).await;
        }
    }
    if request.plan.uses_digest() {
        if let Err(reason) =
            guarded_action(&request.deployment_id, deadline, projects.verify(false)).await
        {
            return rollback(&path, &request.plan, &projects, journal, "verify", reason).await;
        }
    }
    let lock = journal_lock(&path)?;
    journal = read_deployment_journal(&request.deployment_id)?;
    if let Some(reason) = interruption(&journal, deadline) {
        drop(lock);
        return rollback(
            &path,
            &request.plan,
            &projects,
            journal,
            "verify",
            reason.into(),
        )
        .await;
    }
    journal.state = "succeeded".into();
    journal.proxy_verified = proxy_verified.then_some(true);
    journal.pending_action = None;
    journal.lease_expires_at = None;
    write_deployment_journal(&path, &journal)?;
    serde_json::to_value(journal).map_err(|error| error.to_string())
}

// The controller committed `executing` before sending the plan. A reconnect
// can arrive before that plan, or after a crash that prevented its delivery.
// Fence the missing ID under the same lock used by deploy_plan: even a delayed
// first RPC must not switch a target that has already been released to the queue.
fn reconcile_deployment(
    identity: DeployIdentity,
    managed: bool,
) -> Result<DeploymentJournal, String> {
    let path = deployment_path(&identity.deployment_id)?;
    if (identity.plan_id == format!("release-{}", identity.deployment_id)) != managed
        || identity.plan_id.trim().is_empty()
        || identity.revision.is_empty()
    {
        return Err("invalid deployment identity".into());
    }
    let _lock = journal_lock(&path)?;
    if path.try_exists().map_err(|e| e.to_string())? {
        let existing = read_deployment_journal(&identity.deployment_id)?;
        if existing.deployment_id != identity.deployment_id
            || existing.plan_id != identity.plan_id
            || existing.revision != identity.revision
        {
            return Err("deployment journal identity mismatch".into());
        }
        // A manual inspection is allowed to clear the controller's hold.
        // Check ownership even if the journal already claims interruption.
        if !managed && existing.needs_inspection() && execution_lock(&path)?.is_none() {
            return Err("deployment owner still active".into());
        }
        return status_locked(&path, existing);
    }
    let _owner = execution_lock(&path)?.ok_or("deployment owner still active")?;
    let journal = DeploymentJournal {
        deployment_id: identity.deployment_id,
        plan_id: identity.plan_id,
        revision: identity.revision,
        state: "interrupted".into(),
        next_step: 0,
        completed_steps: Vec::new(),
        completed_rollback_steps: Vec::new(),
        pending_action: None,
        proxy_verified: None,
        port_audit: None,
        last_error: Some(
            "deployment journal missing; late execution blocked; verify target manually".into(),
        ),
        failure_phase: Some("deploy".into()),
        lease_expires_at: None,
    };
    write_deployment_journal(&path, &journal)?;
    Ok(journal)
}

fn deploy_status(deployment_id: &str) -> Result<DeploymentJournal, String> {
    let path = deployment_path(deployment_id)?;
    if !path.exists() {
        return Err("deployment journal not found".into());
    }
    let _lock = journal_lock(&path)?;
    status_locked(&path, read_deployment_journal(deployment_id)?)
}

// Keep the journal lock across the identity check and the ownership decision.
fn status_locked(path: &Path, mut journal: DeploymentJournal) -> Result<DeploymentJournal, String> {
    if matches!(
        journal.state.as_str(),
        "running" | "cancelling" | "rolling_back"
    ) && execution_lock(path)?.is_some()
    {
        journal.state = if journal.plan_id == format!("release-{}", journal.deployment_id) {
            "interrupted"
        } else if lease_expired(&journal) {
            "lease_expired"
        } else {
            "failed"
        }
        .into();
        journal.last_error = Some("deployment executor interrupted; verify target manually".into());
        journal.lease_expires_at = None;
        write_deployment_journal(path, &journal)?;
    }
    Ok(journal)
}

fn deploy_cancel(deployment_id: &str) -> Result<DeploymentJournal, String> {
    let path = deployment_path(deployment_id)?;
    let _lock = journal_lock(&path)?;
    let mut journal = read_deployment_journal(deployment_id)?;
    if journal.state == "running" {
        journal.state = if execution_lock(&path)?.is_none() {
            "cancelling"
        } else if journal.plan_id == format!("release-{deployment_id}") {
            "interrupted"
        } else {
            journal.last_error =
                Some("deployment executor interrupted; verify target manually".into());
            "cancelled"
        }
        .into();
        journal.lease_expires_at = None;
        write_deployment_journal(&path, &journal)?;
    }
    Ok(journal)
}

fn deploy_renew(deployment_id: &str, lease_seconds: u64) -> Result<DeploymentJournal, String> {
    if lease_seconds == 0 || lease_seconds > 86_400 {
        return Err("lease_seconds must be between 1 and 86400".into());
    }
    let path = deployment_path(deployment_id)?;
    let _lock = journal_lock(&path)?;
    let mut journal = read_deployment_journal(deployment_id)?;
    if journal.state == "running" && !lease_expired(&journal) && execution_lock(&path)?.is_none() {
        journal.lease_expires_at = Some(now_epoch_seconds().saturating_add(lease_seconds));
        write_deployment_journal(&path, &journal)?;
    }
    Ok(journal)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanAction {
    Apply,
    AlreadyApplied,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DockerMethod {
    Info,
    Ps,
    Inspect,
    Logs,
    Stats,
    Start,
    Stop,
    Restart,
    Kill,
    Remove,
    ImagesList,
    ImagesPull,
    ImagesTag,
    ImagesRemove,
    ImagesPrune,
    Exec,
    VolumesList,
    VolumesInspect,
    VolumesUsage,
    VolumesRemove,
    NetworksList,
    DiskUsage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerCommand {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Error)]
pub enum CommandExecutionError {
    #[error("node command could not start: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("node command timed out")]
    Timeout,
    #[error("node command output was not UTF-8")]
    InvalidUtf8,
}

pub async fn execute_command(
    command: DockerCommand,
    timeout_after: Duration,
) -> Result<CommandOutput, CommandExecutionError> {
    let output = tokio::time::timeout(
        timeout_after,
        tokio::process::Command::new(&command.program)
            .args(&command.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| CommandExecutionError::Timeout)?
    .map_err(CommandExecutionError::Spawn)?;
    let stdout =
        String::from_utf8(output.stdout).map_err(|_| CommandExecutionError::InvalidUtf8)?;
    let stderr =
        String::from_utf8(output.stderr).map_err(|_| CommandExecutionError::InvalidUtf8)?;
    Ok(CommandOutput {
        status: output.status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComposeMethod {
    List,
    Ps,
    Up,
    Down,
    Pull,
    Logs,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ComposePolicyError {
    #[error("compose project directory must be absolute")]
    RelativeProjectDirectory,
    #[error("compose project directory escapes its managed root")]
    ProjectDirectoryEscape,
    #[error("compose project name is unsafe")]
    UnsafeProjectName,
}

pub fn compose_command(
    project_root: &Path,
    project_dir: &Path,
    project_name: &str,
    method: ComposeMethod,
) -> Result<DockerCommand, ComposePolicyError> {
    if !project_root.is_absolute() || !project_dir.is_absolute() {
        return Err(ComposePolicyError::RelativeProjectDirectory);
    }
    let root = project_root
        .canonicalize()
        .map_err(|_| ComposePolicyError::ProjectDirectoryEscape)?;
    let directory = project_dir
        .canonicalize()
        .map_err(|_| ComposePolicyError::ProjectDirectoryEscape)?;
    if !directory.starts_with(&root) {
        return Err(ComposePolicyError::ProjectDirectoryEscape);
    }
    if project_name.is_empty()
        || project_name.len() > 64
        || !project_name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err(ComposePolicyError::UnsafeProjectName);
    }
    let action = match method {
        ComposeMethod::List => "config",
        ComposeMethod::Ps => "ps",
        ComposeMethod::Up => "up",
        ComposeMethod::Down => "down",
        ComposeMethod::Pull => "pull",
        ComposeMethod::Logs => "logs",
    };
    let mut args = vec![
        "compose".into(),
        "--project-directory".into(),
        directory.to_string_lossy().into_owned(),
        "--project-name".into(),
        project_name.into(),
        action.into(),
    ];
    if method == ComposeMethod::Up {
        args.extend(["--detach".into()]);
    }
    if method == ComposeMethod::Down {
        args.push("--remove-orphans".into());
    }
    Ok(DockerCommand {
        program: "docker".into(),
        args,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct DockerRpcParams {
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub tail: Option<u16>,
    #[serde(default)]
    pub since: Option<u64>,
    #[serde(default)]
    pub keep: Option<u16>,
    #[serde(default)]
    pub pins: Vec<String>,
    #[serde(default)]
    pub confirmation: Option<String>,
}

fn docker_method_name(method: &str) -> Option<DockerMethod> {
    Some(match method {
        "docker.info" => DockerMethod::Info,
        "docker.ps" => DockerMethod::Ps,
        "docker.inspect" => DockerMethod::Inspect,
        "docker.logs" => DockerMethod::Logs,
        "docker.stats" => DockerMethod::Stats,
        "docker.start" => DockerMethod::Start,
        "docker.stop" => DockerMethod::Stop,
        "docker.restart" => DockerMethod::Restart,
        "docker.kill" => DockerMethod::Kill,
        "docker.rm" => DockerMethod::Remove,
        "docker.images.ls" => DockerMethod::ImagesList,
        "docker.images.pull" => DockerMethod::ImagesPull,
        "docker.images.tag" => DockerMethod::ImagesTag,
        "docker.images.rm" => DockerMethod::ImagesRemove,
        "docker.images.prune" => DockerMethod::ImagesPrune,
        "docker.exec" => DockerMethod::Exec,
        "docker.volumes.ls" => DockerMethod::VolumesList,
        "docker.volumes.inspect" => DockerMethod::VolumesInspect,
        "docker.volumes.usage" => DockerMethod::VolumesUsage,
        "docker.volumes.rm" => DockerMethod::VolumesRemove,
        "docker.networks.ls" => DockerMethod::NetworksList,
        "docker.df" => DockerMethod::DiskUsage,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerPermission {
    Read,
    Operate,
    Manage,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DockerPolicyError {
    #[error("Docker Engine unavailable or request failed")]
    Engine,
    #[error("Docker operation is not enabled")]
    Disabled,
    #[error("image inventory changed; preview again")]
    StalePreview,
    #[error("docker resource name is required")]
    MissingResource,
    #[error("docker resource name is unsafe")]
    UnsafeResource,
    #[error("destructive operation requires an explicitly managed resource")]
    UnmanagedResource,
    #[error("destructive operation requires administrator confirmation")]
    ConfirmationRequired,
}

pub fn redact_log(value: &str, secrets: &[&str]) -> String {
    let mut result = value.to_owned();
    for secret in secrets.iter().copied().filter(|secret| !secret.is_empty()) {
        result = result.replace(secret, "[REDACTED]");
    }
    result
}

pub fn validate_loopback_port(host: &str, port: u16) -> bool {
    port != 0 && matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// The caller persists the returned revision after successful application.
/// Replaying the same plan is therefore a no-op, making retries safe.
pub fn plan_action(plan: &DeploymentPlan, applied_revision: Option<&str>) -> PlanAction {
    if applied_revision == Some(plan.revision.as_str()) {
        PlanAction::AlreadyApplied
    } else {
        PlanAction::Apply
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeCapacity {
    pub running_jobs: u32,
    pub max_jobs: u32,
    pub healthy: bool,
}

/// Choose the least-loaded healthy node, with node id as a stable tie-breaker.
pub fn select_node<'a, I>(nodes: I) -> Option<&'a str>
where
    I: IntoIterator<Item = (&'a str, NodeCapacity)>,
{
    nodes
        .into_iter()
        .filter(|(_, c)| c.healthy && c.running_jobs < c.max_jobs)
        .min_by_key(|(id, c)| (c.running_jobs, *id))
        .map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_block_cannot_switch_without_a_restore_action() {
        let mut request: DeployPlanRequest = serde_json::from_value(serde_json::json!({
            "deployment_id":"audit", "port_policy":{"block":true,"declared":[8080]},
            "plan":{"plan_id":"release-audit","revision":"v1","steps":[{"id":"switch","command":["true"]}]}
        })).unwrap();
        assert_eq!(
            validate_deployment_plan(&request).unwrap_err(),
            "blocking port audit requires rollback steps"
        );
        request.port_policy.as_mut().unwrap().block = false;
        validate_deployment_plan(&request).unwrap();
    }

    #[test]
    fn older_node_does_not_imply_new_capabilities_or_resource_values() {
        let node: NodeInfo = serde_json::from_value(serde_json::json!({
            "os":"linux", "arch":"aarch64", "hostname":"worker", "git":true,
            "docker":true, "podman":false, "bubblewrap":false
        }))
        .unwrap();
        assert_eq!((node.docker_rpc, node.compose_preflight), (0, 0));
        assert_eq!(node.registry_pull, 0);
        assert_eq!(node.compose_digest, 0);
        assert_eq!(node.image_retention, 0);
        assert_eq!(node.docker_df, 0);
        assert_eq!(node.cache_probe, 0);
        assert_eq!(node.deployment_policy, 0);
        assert_eq!(node.manual_fence, 0);
        assert_eq!(node.proxy_verify, 0);
        assert_eq!(node.port_audit, 0);
        assert_eq!(node.agent_runtime, None);
        assert_eq!(node.agent_sandbox, 0);
        assert_eq!(node.job_env_pipe, 0);
        assert_eq!(node.workspace_gc, 0);
        assert_eq!(node.workspace_budget, 0);
        assert_eq!(node.job_artifacts, 0);
        assert_eq!(node.artifact_recovery, 0);
        assert_eq!(node.artifact_quota, None);
        assert_eq!(node.disk_total_bytes, None);
        assert_eq!(node.git_build, 0);
        assert_eq!(
            (
                node.memory_total_bytes,
                node.disk_available_bytes,
                node.user_namespace
            ),
            (None, None, None)
        );
        assert_eq!(
            memory_total("MemFree:  64 kB\nMemTotal:  2048 kB\n"),
            Some(2097152)
        );
        assert_eq!(memory_total("MemTotal: 18446744073709551615 kB"), None);
        assert_eq!(memory_total("MemTotal: 2048 MB"), None);
    }
    use std::sync::Mutex;

    static DEPLOYMENT_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn deployment_test_state_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "jewel-node-deploy-{name}-{}-{}",
            std::process::id(),
            now_epoch_seconds()
        ))
    }

    fn command_that_exits(status: i32) -> Vec<String> {
        if cfg!(windows) {
            vec!["cmd".into(), "/C".into(), format!("exit {status}")]
        } else {
            vec!["sh".into(), "-c".into(), format!("exit {status}")]
        }
    }
    #[test]
    fn ndjson_round_trip_is_one_line() {
        let request = RpcRequest {
            id: 7,
            method: "node.info".into(),
            params: serde_json::json!({"verbose": true}),
        };
        let line = encode_line(&request).unwrap();
        assert_eq!(line.matches('\n').count(), 1);
        assert_eq!(decode_line::<RpcRequest>(&line).unwrap(), request);
    }
    #[test]
    fn plan_retries_are_idempotent() {
        let plan = DeploymentPlan {
            plan_id: "p".into(),
            timeout_seconds: None,
            revision: "r1".into(),
            steps: vec![],
            rollback_steps: vec![],
            health_check: None,
            rollback_health_check: None,
        };
        assert_eq!(plan_action(&plan, None), PlanAction::Apply);
        assert_eq!(plan_action(&plan, Some("r1")), PlanAction::AlreadyApplied);
    }

    #[tokio::test]
    async fn deployment_health_requires_an_unbroken_streak() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let check: HealthCheck = serde_json::from_value(serde_json::json!({
            "kind":"http", "host":"127.0.0.1", "port":listener.local_addr().unwrap().port(),
            "path":"/ready", "attempts":6, "consecutive_successes":2
        }))
        .unwrap();
        let server = tokio::spawn(async move {
            for status in [
                "HTTP/1.1 200",
                "HTTP/1.1 503",
                "HTTP/1.0 200",
                "invalid 200",
                "HTTP/1.1 200",
                "HTTP/1.1 200",
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                while !data.ends_with(b"\r\n\r\n") {
                    assert!(stream.read_buf(&mut data).await.unwrap() > 0);
                }
                assert!(data.starts_with(b"GET /ready "));
                stream
                    .write_all(format!("{status} Check\r\nContent-Length: 0\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        run_health_check_with_retries(&check).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(start_paused = true)]
    async fn deployment_renewal_does_not_reset_shared_deadline() {
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let dir = deployment_test_state_dir("deadline");
        std::env::set_var("JEWEL_NODE_STATE_DIR", &dir);
        let id = "deadline";
        let path = deployment_path(id).unwrap();
        let lock = journal_lock(&path).unwrap();
        let owner = execution_lock(&path).unwrap().unwrap();
        let journal: DeploymentJournal = serde_json::from_value(serde_json::json!({
            "deployment_id": id, "plan_id": "release-deadline", "revision": "r1",
            "state": "running", "next_step": 0, "completed_steps": [],
            "lease_expires_at": now_epoch_seconds() + 30, "last_error": null
        }))
        .unwrap();
        write_deployment_journal(&path, &journal).unwrap();
        drop(lock);
        let start = tokio::time::Instant::now();
        let deadline = start + Duration::from_secs(1);
        let step = || async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            Ok(())
        };
        guarded_action(id, deadline, step()).await.unwrap();
        assert!(deploy_renew(id, 600).unwrap().lease_expires_at > journal.lease_expires_at);
        assert_eq!(
            guarded_action(id, deadline, step()).await.unwrap_err(),
            "deployment timed out"
        );
        assert_eq!(start.elapsed(), Duration::from_secs(1));
        drop(owner);
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn scheduler_is_healthy_and_stable() {
        let nodes = [
            (
                "z",
                NodeCapacity {
                    running_jobs: 1,
                    max_jobs: 2,
                    healthy: true,
                },
            ),
            (
                "a",
                NodeCapacity {
                    running_jobs: 1,
                    max_jobs: 2,
                    healthy: true,
                },
            ),
            (
                "bad",
                NodeCapacity {
                    running_jobs: 0,
                    max_jobs: 2,
                    healthy: false,
                },
            ),
        ];
        assert_eq!(select_node(nodes), Some("a"));
    }

    #[test]
    fn logs_redact_registered_secrets() {
        assert_eq!(redact_log("token=abc", &["abc"]), "token=[REDACTED]");
        assert!(!validate_loopback_port("0.0.0.0", 8080));
        assert!(validate_loopback_port("127.0.0.1", 8080));
    }

    #[test]
    fn docker_rpc_methods_map_to_typed_operations() {
        assert_eq!(docker_method_name("docker.ps"), Some(DockerMethod::Ps));
        assert_eq!(
            docker_method_name("docker.images.prune"),
            Some(DockerMethod::ImagesPrune)
        );
        assert_eq!(docker_method_name("docker.shell"), None);
    }

    #[test]
    fn docker_rpc_params_are_safe_by_default() {
        let params: DockerRpcParams = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(params, DockerRpcParams::default());
    }

    #[test]
    fn compose_commands_are_confined_to_managed_project_root() {
        let root = std::env::temp_dir().join(format!("jewel-compose-{}", std::process::id()));
        std::fs::create_dir_all(root.join("project")).unwrap();
        let command =
            compose_command(&root, &root.join("project"), "jewel-api", ComposeMethod::Up).unwrap();
        assert_eq!(command.program, "docker");
        assert!(command
            .args
            .windows(2)
            .any(|pair| pair[0] == "up" && pair[1] == "--detach"));
        assert_eq!(
            compose_command(
                &root,
                &std::env::temp_dir(),
                "jewel-api",
                ComposeMethod::Down,
            ),
            Err(ComposePolicyError::ProjectDirectoryEscape)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn command_runner_never_falls_back_to_a_shell() {
        let result = execute_command(
            DockerCommand {
                program: "jewel-command-that-does-not-exist".into(),
                args: vec!["echo should not run through a shell".into()],
            },
            Duration::from_secs(1),
        )
        .await;
        assert!(matches!(result, Err(CommandExecutionError::Spawn(_))));
    }

    #[tokio::test]
    async fn link_probe_reports_reachable_endpoint_and_rejects_invalid_input() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let response = dispatch_request(RpcRequest {
            id: 9,
            method: "node.link_probe".into(),
            params: serde_json::json!({
                "host": "127.0.0.1",
                "port": port,
                "timeout_ms": 1000
            }),
        })
        .await;
        let result: LinkProbeResponse = serde_json::from_value(response.result.unwrap()).unwrap();
        assert!(result.reachable);
        assert!(result.latency_ms.is_some());
        assert_eq!(result.error, None);

        let invalid = dispatch_request(RpcRequest {
            id: 10,
            method: "node.link_probe".into(),
            params: serde_json::json!({"host": "127.0.0.1", "port": 0}),
        })
        .await;
        assert_eq!(invalid.error.unwrap().code, -32000);
        drop(listener);
    }

    #[test]
    fn agent_collects_only_requested_regular_files() {
        let root = std::env::temp_dir().join(format!("jewel-collect-{}", next_session_id()));
        let mut connection = NodeConnection::default();
        let workspace = connection.open_workspace(&root, "run", 1).unwrap();
        let repo = workspace.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/ok"), "edited").unwrap();
        std::fs::write(repo.join("large"), vec![0; 128 * 1024 + 1]).unwrap();
        std::fs::write(workspace.join("outside"), "private").unwrap();
        let collect = |name: &str| connection.edited_files(&[serde_json::json!(name)]);
        let files = collect("src/ok").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files["src/ok"], "edited");
        for name in ["../outside", "/src/ok", "src", "large", "src/../src/ok"] {
            assert!(collect(name).is_none());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&workspace, repo.join("link")).unwrap();
            std::fs::hard_link(workspace.join("outside"), repo.join("alias")).unwrap();
            assert!(collect("link/outside").is_none());
            assert!(collect("alias").is_none());
        }
        drop(connection);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn child_diff_reads_the_requested_commit_and_never_truncates() {
        let root = tempfile::tempdir().unwrap();
        let mut node = NodeConnection::default();
        let request = |oid: &str| RpcRequest {
            id: 1,
            method: "agent.child_diff".into(),
            params: serde_json::json!({"patch_ref":oid}),
        };
        assert!(node
            .dispatch(request(&"a".repeat(40)))
            .await
            .error
            .is_some());
        let repo = node
            .open_workspace(root.path(), "job", 1)
            .unwrap()
            .join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .current_dir(&repo)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.org",
                    "-c",
                    "commit.gpgSign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{:?}", result.stderr);
            String::from_utf8(result.stdout).unwrap().trim().to_owned()
        };
        git(&["init"]);
        git(&["commit", "--allow-empty", "-m", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        std::fs::write(repo.join("file"), "first\n").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-m", "first"]);
        let first = git(&["rev-parse", "HEAD"]);
        std::fs::write(repo.join("file"), "more\n".repeat(CHILD_DIFF_LIMIT / 4)).unwrap();
        git(&["commit", "-am", "second"]);
        let second = git(&["rev-parse", "HEAD"]);
        assert!(node.dispatch(request("HEAD")).await.error.is_some());
        let command = || {
            let mut git = tokio::process::Command::new("git");
            git.current_dir(&repo);
            git
        };
        let patch = read_child_diff(command(), &first).await.unwrap();
        assert!(patch.starts_with(&format!("{first}\0{base}\0\n:")) && patch.ends_with("+first\n"));
        assert!(read_child_diff(command(), &second).await.is_none());
    }

    #[test]
    fn attempt_workspaces_are_private_to_the_channel_and_cleaned_on_drop() {
        let root = std::env::temp_dir().join(format!("jewel-worker-{}", next_session_id()));
        let mut a = NodeConnection::default();
        let mut b = NodeConnection::default();
        assert!(a.open_workspace(&root, "../job", 1).is_err());
        let first = a.open_workspace(&root, "job", 1).unwrap();
        assert!(a.open_workspace(&root, "job", 2).is_err());
        let second = b.open_workspace(&root, "job", 2).unwrap();
        std::fs::write(first.join("old"), "old").unwrap();
        assert!(!second.join("old").exists());
        drop(a);
        assert!(!first.exists() && second.is_dir());
        drop(b);
        assert!(!second.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn polling_preserves_multibyte_output_across_writes_and_pages() {
        let text = format!("{}🔒字", "x".repeat(256 * 1024 - 2));
        let bytes = text.as_bytes();
        for n in 1..4 {
            assert_eq!(
                poll_text(&"🔒".as_bytes()[..n], 0, false),
                (String::new(), 0)
            );
        }
        let (first, offset) = poll_text(bytes, 0, true);
        let (second, end) = poll_text(bytes, offset as usize, true);
        assert_eq!(first + &second, text);
        assert_eq!(end, bytes.len() as u64);
    }

    #[tokio::test]
    async fn exec_session_streams_output_and_can_be_cancelled() {
        #[cfg(windows)]
        let argv = vec![
            "powershell.exe".to_owned(),
            "-NoProfile".to_owned(),
            "-Command".to_owned(),
            "[Console]::Write('first'); Start-Sleep 20; [Console]::Write('second')".to_owned(),
        ];
        #[cfg(not(windows))]
        let argv = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "printf first; sleep 5; printf second".to_owned(),
        ];
        let started = dispatch_request(RpcRequest {
            id: 20,
            method: "exec.start".into(),
            params: serde_json::json!({
                "argv": argv,
                "timeout_ms": 30_000
            }),
        })
        .await;
        let start: ExecStartResponse = serde_json::from_value(started.result.unwrap()).unwrap();
        // Process startup and the stdout reader race the first poll on busy hosts.
        let poll = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let polled = dispatch_request(RpcRequest {
                    id: 21,
                    method: "exec.poll".into(),
                    params: serde_json::json!({"session_id": start.session_id, "stdout_after": 0}),
                })
                .await;
                let poll: ExecPollResponse =
                    serde_json::from_value(polled.result.unwrap()).unwrap();
                assert!(
                    poll.status.is_none(),
                    "process exited before cancellation: {poll:?}"
                );
                if poll.stdout.starts_with("first") {
                    assert!(!poll.stdout.contains("second"));
                    break poll;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("first output must stream before the process exits");
        let session = exec_sessions().lock().await[&poll.session_id].clone();
        let cancelled = dispatch_request(RpcRequest {
            id: 22,
            method: "exec.cancel".into(),
            params: serde_json::json!({"session_id": poll.session_id}),
        })
        .await;
        let cancelled: ExecCancelResponse =
            serde_json::from_value(cancelled.result.unwrap()).unwrap();
        assert!(cancelled.cancelled);
        assert!(cancelled.stopped);
        assert_eq!(*session.status.borrow(), Some(-1));
        assert!(!exec_sessions().lock().await.contains_key(&poll.session_id));
        let legacy: ExecCancelResponse = serde_json::from_value(serde_json::json!({
            "session_id": poll.session_id, "cancelled": true
        }))
        .unwrap();
        assert!(!legacy.stopped);
    }

    #[tokio::test]
    async fn cancellation_requires_a_final_status_even_if_the_signal_was_delivered() {
        for complete in [false, true] {
            let session_id = format!("drain-{}", next_session_id());
            let (cancel, requested) = oneshot::channel();
            let (done, status) = watch::channel(None);
            exec_sessions().lock().await.insert(
                session_id.clone(),
                Arc::new(ExecSession {
                    cancel: tokio::sync::Mutex::new(Some(cancel)),
                    stdout: Default::default(),
                    stderr: Default::default(),
                    status,
                }),
            );
            let pending = tokio::spawn(cancel_exec_session(ExecCancelRequest { session_id }));
            requested.await.unwrap();
            assert!(!pending.is_finished());
            if complete {
                done.send(Some(-1)).unwrap();
            }
            drop(done);
            assert_eq!(pending.await.unwrap().is_ok_and(|r| r.stopped), complete);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_times_out_without_a_stop_receipt_and_cannot_be_replayed() {
        let session_id = format!("timeout-{}", next_session_id());
        let (cancel, requested) = oneshot::channel();
        let (done, status) = watch::channel(None);
        exec_sessions().lock().await.insert(
            session_id.clone(),
            Arc::new(ExecSession {
                cancel: tokio::sync::Mutex::new(Some(cancel)),
                stdout: Default::default(),
                stderr: Default::default(),
                status,
            }),
        );
        let request = ExecCancelRequest { session_id };
        let start = tokio::time::Instant::now();
        let result = cancel_exec_session(request.clone()).await;
        requested.await.unwrap();
        assert!(matches!(
            result,
            Err(NodeRequestError::Command(CommandExecutionError::Timeout))
        ));
        assert_eq!(start.elapsed(), Duration::from_secs(5));
        assert!(done.send(Some(-1)).is_err());
        assert!(cancel_exec_session(request).await.is_err());
    }

    #[tokio::test]
    async fn broken_output_reader_is_not_eof() {
        struct Broken;
        impl tokio::io::AsyncRead for Broken {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<io::Result<()>> {
                std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
            }
        }
        let output = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let pipe = (&b"partial"[..]).chain(Broken);
        let error = drain_exec_output(pipe, output.clone()).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(*output.lock().await, b"partial");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_closes_descendant_pipes_on_cancellation_and_normal_exit() {
        for cancel in [true, false] {
            // The background sleep inherits both descriptors. Killing only the
            // direct child would keep the readers open well past the deadline.
            let end = if cancel { "wait" } else { "exit 7" };
            let started = start_exec_session(ExecSpawnRequest {
                argv: vec![
                    "sh".into(),
                    "-c".into(),
                    format!("sleep 20 & printf out; printf err >&2; {end}"),
                ],
                env: Default::default(),
                cwd: None,
                timeout_ms: Some(30_000),
            })
            .await
            .unwrap();
            let session = exec_sessions().lock().await[&started.session_id].clone();
            let mut status = session.status.clone();
            tokio::time::timeout(Duration::from_secs(5), async {
                if cancel {
                    while session.stderr.lock().await.is_empty() {
                        tokio::task::yield_now().await;
                    }
                } else {
                    status.wait_for(Option::is_some).await.unwrap();
                }
            })
            .await
            .unwrap();
            let response = cancel_exec_session(ExecCancelRequest {
                session_id: started.session_id,
            })
            .await
            .unwrap();
            assert!(response.stopped);
            assert_eq!(response.cancelled, cancel);
            assert_eq!(*status.borrow(), Some(if cancel { -1 } else { 7 }));
            assert_eq!(*session.stdout.lock().await, b"out");
            assert_eq!(*session.stderr.lock().await, b"err");
        }
    }

    #[test]
    fn relay_rechecks_partial_and_published_bytes_before_reuse() {
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let root = deployment_test_state_dir("resume");
        std::env::set_var("JEWEL_NODE_STATE_DIR", &root);
        let content = vec![42u8; RELAY_CHUNK * 2 + 13];
        let digest = hex::encode(Sha256::digest(&content));
        let path = artifact_path(&digest).unwrap();
        let part = path.with_extension("part");
        let prepare = || {
            artifact_prepare(
                ArtifactPrepareRequest {
                    digest: digest.clone(),
                    total_size: content.len() as u64,
                    chunks: content
                        .chunks(RELAY_CHUNK)
                        .map(|c| hex::encode(Sha256::digest(c)))
                        .collect(),
                },
                None,
            )
            .unwrap()
        };
        assert_eq!(prepare().received, 0);
        let mut damaged = content.clone();
        damaged[RELAY_CHUNK + 1] ^= 1;
        std::fs::write(&path, &damaged).unwrap();
        std::fs::write(&part, &damaged).unwrap();
        let resume = prepare();
        assert!(!resume.complete);
        assert_eq!(resume.received, RELAY_CHUNK as u64);
        assert_eq!(part.metadata().unwrap().len(), resume.received);
        std::fs::write(&part, &content[..content.len() - 1]).unwrap();
        let offset = prepare().received;
        assert_eq!(offset, 2 * RELAY_CHUNK as u64);
        let ack = artifact_put_chunk(
            ArtifactPutChunkRequest {
                digest: digest.clone(),
                offset,
                total_size: content.len() as u64,
                data: BASE64.encode(zstd::bulk::compress(&content[offset as usize..], 1).unwrap()),
                encoding: Some("zstd".into()),
                complete: true,
            },
            None,
        )
        .unwrap();
        assert!(ack.complete);
        assert_eq!(prepare(), ack);
        assert!(!part.exists());
        std::fs::rename(&path, &part).unwrap();
        assert_eq!(prepare(), ack);
        assert_eq!(std::fs::read(&path).unwrap(), content);
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn job_artifact_cleanup_is_fenced_by_receipt_and_archive_namespace() {
        use serde_json::json;
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("JEWEL_NODE_STATE_DIR", tmp.path());
        let data = b"identical deployment archive";
        let digest = hex::encode(Sha256::digest(data));
        let archive = artifact_path(&digest).unwrap();
        let job = archive.with_file_name(format!("job-{digest}"));
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        std::fs::write(&archive, data).unwrap();
        let put = |receipt: &str| {
            job_artifacts::dispatch(
                "job_artifact.put_chunk",
                json!({
                    "digest":digest,"offset":0,"total_size":data.len(),"data":BASE64.encode(data),
                    "complete":true,"receipt":receipt.repeat(32)
                }),
            )
        };
        let remove = |receipt: &str| {
            job_artifacts::dispatch(
                "job_artifact.remove",
                json!({"digest":digest,"receipt":receipt.repeat(32)}),
            )
        };
        assert!(put("g").is_err());
        assert_eq!(put("a").unwrap()["transfer"]["complete"], true);
        assert_eq!(put("b").unwrap()["receipt"], "b".repeat(32));
        assert!(remove("a").is_err());
        assert_eq!(std::fs::read(&job).unwrap(), data);
        std::fs::write(&job, b"replaced").unwrap();
        assert!(remove("b").is_err());
        assert_eq!(std::fs::read(&job).unwrap(), b"replaced");
        std::fs::write(&job, data).unwrap();
        assert_eq!(remove("b").unwrap()["removed"], true);
        assert_eq!(remove("b").unwrap()["removed"], false);
        assert!(!job.exists() && !job.with_extension("lock").exists());
        assert_eq!(std::fs::read(&archive).unwrap(), data);
        std::fs::write(&job, b"unmarked").unwrap();
        assert!(remove("b").is_err() && put("c").is_err());
        assert_eq!(std::fs::read(&job).unwrap(), b"unmarked");
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn artifact_chunks_resume_verify_and_report_existing_digest() {
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let state_dir = deployment_test_state_dir("artifacts");
        std::env::set_var("JEWEL_NODE_STATE_DIR", &state_dir);
        let content = b"hello artifact relay";
        let digest = hex::encode(Sha256::digest(content));
        let first = dispatch_request(RpcRequest {
            id: 11,
            method: "artifact.put_chunk".into(),
            params: serde_json::json!({
                "digest": digest.clone(),
                "offset": 0,
                "total_size": content.len(),
                "data": BASE64.encode(&content[..6]),
                "complete": false
            }),
        })
        .await;
        assert!(first.error.is_none());
        let second = dispatch_request(RpcRequest {
            id: 12,
            method: "artifact.put_chunk".into(),
            params: serde_json::json!({
                "digest": digest.clone(),
                "offset": 6,
                "total_size": content.len(),
                "data": BASE64.encode(&content[6..]),
                "complete": true
            }),
        })
        .await;
        let result: ArtifactPutChunkResponse =
            serde_json::from_value(second.result.unwrap()).unwrap();
        assert_eq!(result.received, content.len() as u64);
        assert!(result.complete);
        let have = dispatch_request(RpcRequest {
            id: 13,
            method: "artifact.have".into(),
            params: serde_json::json!({"digests": [digest]}),
        })
        .await;
        let result: ArtifactHaveResponse = serde_json::from_value(have.result.unwrap()).unwrap();
        assert_eq!(result.digests, vec![digest.clone()]);
        let chunk = dispatch_request(RpcRequest {
            id: 14,
            method: "artifact.get_chunk".into(),
            params: serde_json::json!({
                "digest": digest,
                "offset": 0,
                "length": content.len()
            }),
        })
        .await;
        let chunk: ArtifactGetChunkResponse =
            serde_json::from_value(chunk.result.unwrap()).unwrap();
        assert_eq!(BASE64.decode(chunk.data).unwrap(), content);
        assert!(chunk.complete);
        let removed = dispatch_request(RpcRequest {
            id: 15,
            method: "artifact.remove".into(),
            params: serde_json::json!({"digest": digest}),
        })
        .await;
        let removed: ArtifactRemoveResponse =
            serde_json::from_value(removed.result.unwrap()).unwrap();
        assert!(removed.removed);
        let have_after_remove = dispatch_request(RpcRequest {
            id: 16,
            method: "artifact.have".into(),
            params: serde_json::json!({"digests": [removed.digest]}),
        })
        .await;
        let have_after_remove: ArtifactHaveResponse =
            serde_json::from_value(have_after_remove.result.unwrap()).unwrap();
        assert!(have_after_remove.digests.is_empty());
        let missing = "e".repeat(64);
        let absent = artifact_remove(ArtifactRemoveRequest {
            digest: missing.clone(),
        })
        .unwrap();
        assert!(!absent.removed);
        assert!(!artifact_path(&missing)
            .unwrap()
            .with_extension("lock")
            .exists());
        let _ = std::fs::remove_dir_all(state_dir);
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn proxy_gate_is_channel_bound_and_recovery_never_replays_a_switch() {
        use serde_json::json;
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        std::env::set_var("JEWEL_NODE_STATE_DIR", state_dir.path());
        for id in [
            "pass",
            "fail",
            "disconnect",
            "cancel",
            "expire",
            "timeout",
            "local",
        ] {
            let mut channel = NodeConnection::default();
            let plan = RpcRequest {
                id: 1,
                method: "deploy.proxy_plan".into(),
                params: json!({"deployment_id":id,"plan":{
                    "plan_id":format!("release-{id}"),"revision":"r1",
                    "timeout_seconds":if id == "timeout" { 10 } else { 30 },
                    "steps":[{"id":"switch","command":command_that_exits(0)}],
                    "rollback_steps":[{"id":"restore","command":command_that_exits(0)}],
                    "health_check":{"kind":"command","command":command_that_exits(i32::from(id == "local")),"attempts":1},
                    "rollback_health_check":{"kind":"command","command":command_that_exits(0)}
                }}),
            };
            let started = channel.dispatch(plan.clone()).await.result.unwrap();
            if id == "local" {
                assert_eq!(started["state"], "rolled_back");
                assert!(channel.gate.is_none());
                continue;
            }
            assert_eq!(
                started["pending_action"]["phase"], "verify_proxy",
                "{id}: {started}"
            );
            assert!(started.get("proxy_verified").is_none());
            let result = RpcRequest {
                id: 2,
                method: "deploy.proxy_result".into(),
                params: json!({"deployment_id":id,"plan_id":format!("release-{id}"),"revision":"r1","passed":id != "fail"}),
            };
            let mut other = NodeConnection::default();
            assert!(other.dispatch(result.clone()).await.error.is_some());
            let mut wrong = result.clone();
            wrong.params["revision"] = json!("stale");
            assert!(channel.dispatch(wrong).await.error.is_some());
            assert_eq!(deploy_status(id).unwrap().state, "running");
            match id {
                "cancel" => {
                    deploy_cancel(id).unwrap();
                }
                "timeout" => {
                    // Advance only after the real child processes have finished.
                    // Expire the plan before the proxy's own 20-second timeout.
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(11)).await;
                    tokio::time::resume();
                }
                "expire" => {
                    let path = deployment_path(id).unwrap();
                    let _lock = journal_lock(&path).unwrap();
                    let mut journal = read_deployment_journal(id).unwrap();
                    journal.lease_expires_at = Some(1);
                    write_deployment_journal(&path, &journal).unwrap();
                }
                _ => {}
            }
            if id == "disconnect" {
                channel.shutdown().await;
            } else {
                assert!(channel.dispatch(result.clone()).await.error.is_none());
            }
            let journal = deploy_status(id).unwrap();
            assert_eq!(journal.completed_steps, ["switch"]);
            assert_eq!(journal.proxy_verified, (id == "pass").then_some(true));
            assert!(journal.pending_action.is_none());
            if id == "pass" {
                assert_eq!(journal.state, "succeeded");
                assert!(journal.completed_rollback_steps.is_empty());
            } else {
                assert_eq!(journal.state, "rolled_back");
                assert_eq!(journal.completed_rollback_steps, ["restore"]);
                assert_eq!(journal.failure_phase.as_deref(), Some("verify"));
                if id == "timeout" {
                    assert_eq!(journal.last_error.as_deref(), Some("deployment timed out"));
                }
            }
            assert!(channel.dispatch(result).await.error.is_some());
            assert_eq!(other.dispatch(plan).await.result.unwrap(), json!(journal));
        }
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn deployment_journal_is_idempotent_and_rejects_revision_reuse() {
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let state_dir = deployment_test_state_dir("idempotent");
        std::env::set_var("JEWEL_NODE_STATE_DIR", &state_dir);
        let request = DeployPlanRequest {
            port_policy: None,
            deployment_id: "deploy-idempotent".into(),
            plan: DeploymentPlan {
                plan_id: "plan-1".into(),
                timeout_seconds: None,
                revision: "revision-1".into(),
                steps: vec![DeployStep {
                    id: "prepare".into(),
                    command: command_that_exits(0),
                    environment: BTreeMap::new(),
                }],
                rollback_steps: vec![],
                health_check: None,
                rollback_health_check: None,
            },
            lease_seconds: 60,
        };
        let first: DeploymentJournal =
            serde_json::from_value(deploy_plan(request.clone()).await.unwrap()).unwrap();
        let second: DeploymentJournal =
            serde_json::from_value(deploy_plan(request).await.unwrap()).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.state, "succeeded");
        assert_eq!(first.completed_steps, vec!["prepare"]);

        let mut conflicting = first.clone();
        conflicting.revision = "revision-2".into();
        let conflict = deploy_plan(DeployPlanRequest {
            port_policy: None,
            deployment_id: conflicting.deployment_id,
            plan: DeploymentPlan {
                plan_id: conflicting.plan_id,
                timeout_seconds: None,
                revision: conflicting.revision,
                steps: Vec::new(),
                rollback_steps: vec![],
                health_check: None,
                rollback_health_check: None,
            },
            lease_seconds: 60,
        })
        .await;
        assert!(conflict
            .unwrap_err()
            .contains("already belongs to another plan"));
        assert!(deployment_path("unsafe/id").is_err());
        let _ = std::fs::remove_dir_all(state_dir);
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn deployment_reconciliation_fences_an_undelivered_plan() {
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let dir = deployment_test_state_dir("fenced");
        std::env::set_var("JEWEL_NODE_STATE_DIR", &dir);
        let id = "delayed";
        assert!(deploy_status(id).is_err());
        let fenced = reconcile_deployment(
            DeployIdentity {
                deployment_id: id.into(),
                plan_id: "release-delayed".into(),
                revision: "r1".into(),
            },
            true,
        )
        .unwrap();
        let response = deploy_plan(DeployPlanRequest {
            port_policy: None,
            deployment_id: id.into(),
            lease_seconds: 60,
            plan: DeploymentPlan {
                plan_id: fenced.plan_id.clone(),
                timeout_seconds: None,
                revision: fenced.revision.clone(),
                steps: vec![DeployStep {
                    id: "switch".into(),
                    command: command_that_exits(0),
                    environment: BTreeMap::new(),
                }],
                rollback_steps: vec![],
                health_check: None,
                rollback_health_check: None,
            },
        })
        .await
        .unwrap();
        assert_eq!(response["state"], "interrupted");
        assert!(fenced.needs_inspection());
        assert_eq!(deploy_status(id).unwrap(), fenced);
        let mut legacy = response;
        legacy["state"] = "failed".into();
        let old: DeploymentJournal = serde_json::from_value(legacy).unwrap();
        assert!(old.needs_inspection());
        assert!(old.pending_action.is_none());
        let mut orphan = DeploymentJournal {
            state: "running".into(),
            lease_expires_at: Some(now_epoch_seconds() + 30),
            last_error: None,
            ..old
        };
        let path = deployment_path(id).unwrap();
        write_deployment_journal(&path, &orphan).unwrap();
        orphan
            .begin_action(&path, PendingAction::Deploy("switch".into()))
            .unwrap();
        assert_eq!(deploy_renew(id, 600).unwrap(), orphan);
        let held = deploy_status(id).unwrap();
        assert!(held.needs_inspection());
        assert_eq!(held.pending_action, orphan.pending_action);
        assert_eq!(deploy_cancel(id).unwrap(), held);
        assert_eq!(deploy_status(id).unwrap(), held);
        let manual = || DeployIdentity {
            deployment_id: "late".into(),
            plan_id: "custom".into(),
            revision: "r1".into(),
        };
        assert!(reconcile_deployment(manual(), true).is_err());
        let blocked = reconcile_deployment(manual(), false).unwrap();
        assert!(blocked.needs_inspection());
        {
            let _owner = execution_lock(&deployment_path("late").unwrap())
                .unwrap()
                .unwrap();
            assert!(reconcile_deployment(manual(), false).is_err());
        }
        let delayed = deploy_plan(DeployPlanRequest {
            deployment_id: "late".into(),
            port_policy: None,
            lease_seconds: 60,
            plan: DeploymentPlan {
                plan_id: "custom".into(),
                revision: "r1".into(),
                steps: vec![DeployStep {
                    id: "switch".into(),
                    command: command_that_exits(0),
                    environment: BTreeMap::new(),
                }],
                timeout_seconds: None,
                rollback_steps: vec![],
                health_check: None,
                rollback_health_check: None,
            },
        })
        .await
        .unwrap();
        assert_eq!(delayed, serde_json::to_value(blocked).unwrap());
        let path = deployment_path("late").unwrap();
        for field in [
            "last_error",
            "lease_expires_at",
            "next_step",
            "deployment_id",
        ] {
            let mut damaged = delayed.clone();
            match field {
                "next_step" => damaged[field] = 1.into(),
                "deployment_id" => damaged[field] = "different".into(),
                _ => {
                    damaged.as_object_mut().unwrap().remove(field);
                }
            }
            let bytes = serde_json::to_vec(&damaged).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            assert!(reconcile_deployment(manual(), false).is_err());
            assert!(deploy_cancel("late").is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn deployment_journal_records_failures_and_supports_cancel_and_renew() {
        let _guard = DEPLOYMENT_TEST_LOCK.lock().unwrap();
        let state_dir = deployment_test_state_dir("lifecycle");
        std::env::set_var("JEWEL_NODE_STATE_DIR", &state_dir);
        let failed: DeploymentJournal = serde_json::from_value(
            deploy_plan(DeployPlanRequest {
                port_policy: None,
                deployment_id: "deploy-failed".into(),
                plan: DeploymentPlan {
                    plan_id: "plan-failed".into(),
                    timeout_seconds: None,
                    revision: "revision-failed".into(),
                    steps: vec![DeployStep {
                        id: "build".into(),
                        command: command_that_exits(7),
                        environment: BTreeMap::new(),
                    }],
                    rollback_steps: vec![],
                    health_check: None,
                    rollback_health_check: None,
                },
                lease_seconds: 60,
            })
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(failed.state, "failed");
        assert_eq!(failed.next_step, 0);
        assert!(failed.last_error.is_some());

        let spawn_failed: DeploymentJournal = serde_json::from_value(
            deploy_plan(DeployPlanRequest {
                port_policy: None,
                deployment_id: "deploy-spawn-failed".into(),
                plan: DeploymentPlan {
                    plan_id: "plan-spawn-failed".into(),
                    timeout_seconds: None,
                    revision: "revision-spawn-failed".into(),
                    steps: vec![DeployStep {
                        id: "start".into(),
                        command: vec!["jewel-command-that-does-not-exist".into()],
                        environment: BTreeMap::new(),
                    }],
                    rollback_steps: vec![],
                    health_check: None,
                    rollback_health_check: None,
                },
                lease_seconds: 60,
            })
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(spawn_failed.state, "failed");
        assert!(spawn_failed
            .last_error
            .is_some_and(|error| error.contains("could not start")));

        let cancelled_path = deployment_path("deploy-cancelled").unwrap();
        write_deployment_journal(
            &cancelled_path,
            &DeploymentJournal {
                deployment_id: "deploy-cancelled".into(),
                proxy_verified: None,
                port_audit: None,
                plan_id: "plan-cancelled".into(),
                failure_phase: None,
                revision: "revision-cancelled".into(),
                state: "running".into(),
                next_step: 0,
                completed_steps: Vec::new(),
                completed_rollback_steps: Vec::new(),
                pending_action: None,
                last_error: None,
                lease_expires_at: Some(now_epoch_seconds().saturating_add(1)),
            },
        )
        .unwrap();
        let cancelled = deploy_cancel("deploy-cancelled").unwrap();
        assert_eq!(cancelled.state, "cancelled");
        assert!(cancelled.needs_inspection());
        assert!(cancelled.lease_expires_at.is_none());

        let expired_path = deployment_path("deploy-expired").unwrap();
        write_deployment_journal(
            &expired_path,
            &DeploymentJournal {
                deployment_id: "deploy-expired".into(),
                proxy_verified: None,
                port_audit: None,
                plan_id: "plan-expired".into(),
                failure_phase: None,
                revision: "revision-expired".into(),
                state: "running".into(),
                next_step: 1,
                completed_steps: vec!["prepare".into()],
                completed_rollback_steps: Vec::new(),
                pending_action: None,
                last_error: None,
                lease_expires_at: Some(now_epoch_seconds().saturating_sub(1)),
            },
        )
        .unwrap();
        assert!(lease_expired(&deploy_renew("deploy-expired", 120).unwrap()));
        let expired = deploy_status("deploy-expired").unwrap();
        assert_eq!(expired.state, "lease_expired");
        assert!(expired.last_error.is_some());
        let renew_path = deployment_path("deploy-renew").unwrap();
        // Leases use whole Unix seconds. A one-second fixture may expire
        // between the journal write and the read even on a fast filesystem.
        let initial_expiry = now_epoch_seconds() + 30;
        write_deployment_journal(
            &renew_path,
            &DeploymentJournal {
                deployment_id: "deploy-renew".into(),
                proxy_verified: None,
                port_audit: None,
                plan_id: "plan-renew".into(),
                failure_phase: None,
                revision: "revision-renew".into(),
                state: "running".into(),
                next_step: 1,
                completed_steps: vec!["prepare".into()],
                completed_rollback_steps: Vec::new(),
                pending_action: None,
                last_error: None,
                lease_expires_at: Some(initial_expiry),
            },
        )
        .unwrap();
        let _owner = execution_lock(&renew_path).unwrap().unwrap();
        let renewed = deploy_renew("deploy-renew", 120).unwrap();
        assert_eq!(renewed.state, "running");
        assert!(renewed.lease_expires_at.is_some_and(|t| t > initial_expiry));
        assert_eq!(
            read_deployment_journal("deploy-renew")
                .unwrap()
                .lease_expires_at,
            renewed.lease_expires_at
        );

        let health = deploy_plan(DeployPlanRequest {
            port_policy: None,
            deployment_id: "deploy-health-rollback".into(),
            plan: DeploymentPlan {
                plan_id: "plan-health-rollback".into(),
                timeout_seconds: None,
                revision: "revision-health-rollback".into(),
                steps: vec![DeployStep {
                    id: "switch".into(),
                    command: command_that_exits(0),
                    environment: BTreeMap::new(),
                }],
                rollback_steps: vec![DeployStep {
                    id: "rollback".into(),
                    command: command_that_exits(0),
                    environment: BTreeMap::new(),
                }],
                health_check: Some(HealthCheck {
                    probe: HealthProbe::Command {
                        command: command_that_exits(9),
                    },
                    attempts: 3,
                    interval_ms: 100,
                    consecutive_successes: 1,
                    timeout_ms: 100,
                }),
                rollback_health_check: None,
            },
            lease_seconds: 60,
        })
        .await
        .unwrap();
        let health: DeploymentJournal = serde_json::from_value(health).unwrap();
        assert_eq!(health.state, "rolled_back");
        assert_eq!(health.completed_rollback_steps, ["rollback"]);
        assert_eq!(health.failure_phase.as_deref(), Some("verify"));
        assert!(health.last_error.is_some());

        let _ = std::fs::remove_dir_all(state_dir);
        std::env::remove_var("JEWEL_NODE_STATE_DIR");
    }
}
