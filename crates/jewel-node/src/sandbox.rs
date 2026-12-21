// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline workflow commands. The SSH channel owns the bind source; an RPC
//! caller may select a subdirectory, never a different host directory.
use super::{
    dispatch_request, invalid_params_response, spawn_session, validate_exec_request,
    workspace_budget, ExecSpawnRequest, NodeRequestError, RpcRequest, RpcResponse,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::process::Command;

pub(super) struct Limits {
    deadline: Instant,
    workspace_limit_bytes: Option<u64>,
}

impl Limits {
    pub(super) fn parse(params: &Value) -> Result<Self, &'static str> {
        let limit = jewel_core::MAX_WORKFLOW_MINUTES as u64 * 60_000;
        let budget = match params.get("budget_ms") {
            None => jewel_core::DEFAULT_JOB_MINUTES as u64 * 60_000,
            Some(value) => value.as_u64().unwrap_or_default(),
        };
        if !(1..=limit).contains(&budget) {
            return Err("invalid sandbox budget");
        }
        let workspace_limit_bytes = params
            .get("workspace_limit_bytes")
            .map(|value| {
                value
                    .as_u64()
                    .filter(|bytes| {
                        (workspace_budget::MIN_BYTES..=workspace_budget::MAX_BYTES).contains(bytes)
                    })
                    .ok_or("invalid workspace_limit_bytes")
            })
            .transpose()?;
        Ok(Self {
            deadline: Instant::now() + Duration::from_millis(budget),
            workspace_limit_bytes,
        })
    }
}

pub(super) struct Attempt {
    root: PathBuf,
    number: u64,
    limits: Limits,
    fresh: bool,
    session: Option<String>,
    exhausted: bool,
}

impl Attempt {
    pub(super) fn new(root: PathBuf, number: u64, limits: Limits) -> Self {
        Self {
            root,
            number,
            limits,
            fresh: true,
            session: None,
            exhausted: false,
        }
    }

    pub(super) fn open_result(&self) -> Value {
        let mut result = json!({"path":self.root,"job_deadline":1,"job_env_pipe":1});
        if let Some(bytes) = self.limits.workspace_limit_bytes {
            result["workspace_limit_bytes"] = json!(bytes);
        }
        result
    }

    fn workspace(&self) -> (PathBuf, u64) {
        let bytes = self
            .limits
            .workspace_limit_bytes
            .unwrap_or(workspace_budget::MAX_BYTES);
        (self.root.clone(), bytes)
    }

    pub(super) async fn dispatch(&mut self, request: RpcRequest) -> RpcResponse {
        let id = request.id;
        let invalid = || invalid_params_response(id, "invalid sandbox operation".into());
        if self.exhausted {
            return super::storage_full_response(id);
        }
        if let Some(session) = &self.session {
            if !matches!(request.method.as_str(), "exec.poll" | "exec.cancel")
                || request.params["session_id"].as_str() != Some(session)
            {
                return invalid();
            }
            let response = dispatch_request(request).await;
            self.exhausted = response
                .result
                .as_ref()
                .is_some_and(|r| r["status"] == super::WORKSPACE_LIMIT)
                || response
                    .error
                    .as_ref()
                    .is_some_and(|e| e.code == super::STORAGE_FULL);
            if response
                .result
                .as_ref()
                .is_some_and(|r| r["status"].is_i64() || r["stopped"] == true)
            {
                self.session = None;
            }
            return response;
        }
        let (command, stdin, timeout) = match request.method.as_str() {
            "sandbox.checkout" if self.fresh => {
                self.fresh = false;
                let Some(git) = serde_json::from_value::<Checkout>(request.params)
                    .ok()
                    .and_then(|input| input.command(&self.root))
                else {
                    return invalid();
                };
                (git, None, 600_000)
            }
            "sandbox.start" => {
                self.fresh = false;
                let Ok(mut input) = serde_json::from_value::<ExecSpawnRequest>(request.params)
                else {
                    return invalid();
                };
                input
                    .env
                    .insert("JEWEL_JOB_ATTEMPT".into(), self.number.to_string());
                let Ok((cmd, data)) = job_command(&self.root, &input) else {
                    return invalid();
                };
                (cmd, Some(data), input.timeout_ms.unwrap_or(30_000))
            }
            _ => return invalid(),
        };
        self.launch(id, command, stdin, timeout).await
    }

    async fn launch(
        &mut self,
        id: u64,
        command: Command,
        stdin: Option<Vec<u8>>,
        timeout: u64,
    ) -> RpcResponse {
        // A lost SSH channel must not let the active process outlive the
        // remaining budget. Checkout and every step share both limits.
        let remaining = self
            .limits
            .deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if remaining == 0 {
            return invalid_params_response(id, "job timeout".into());
        }
        match spawn_session(
            command,
            stdin,
            timeout.min(remaining),
            Some(self.workspace()),
        )
        .await
        {
            Ok(session) => {
                self.session = Some(session.session_id.clone());
                RpcResponse {
                    id,
                    result: Some(serde_json::json!(session)),
                    error: None,
                }
            }
            Err(NodeRequestError::StorageFull) => {
                self.exhausted = true;
                super::storage_full_response(id)
            }
            Err(_) => invalid_params_response(id, "sandbox launch failed".into()),
        }
    }

    pub(super) async fn stop(&mut self) {
        if let Some(session_id) = self.session.take() {
            let _ = super::cancel_exec_session(super::ExecCancelRequest { session_id }).await;
        }
    }
}

// Exactly one network operation, before any workflow process. The node builds
// the command and resolves the destination in a freshly created directory.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkout {
    url: String,
    token: String,
    reference: String,
    path: String,
    merge: bool,
}

impl Checkout {
    fn command(self, root: &Path) -> Option<Command> {
        self.clone_command(root, false)
    }

    fn clone_command(self, root: &Path, no_tags: bool) -> Option<Command> {
        let url = reqwest::Url::parse(&self.url).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || self.token.is_empty()
            || self.token.contains(['\r', '\n', '\0'])
            || self.path.contains(['\\', ':', '\0'])
            || self.path.split('/').any(|s| matches!(s, "" | "." | ".."))
            || !root.is_dir()
            || root.is_symlink()
            || root.read_dir().ok()?.next().is_some()
        {
            return None;
        }
        let dest = root.join(self.path);
        std::fs::create_dir_all(dest.parent()?).ok()?;
        let mut git = Command::new("/usr/bin/git");
        git.env_clear()
            .current_dir(root)
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", format!("http.{}.extraHeader", self.url))
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.token),
            )
            .args([
                "-c",
                "http.followRedirects=false",
                "clone",
                "--template=",
                "--no-checkout",
            ]);
        if !self.merge {
            git.arg("--single-branch");
        }
        if no_tags {
            git.arg("--no-tags");
        }
        if !self.reference.is_empty() {
            git.arg(format!("--branch={}", self.reference));
        }
        git.arg("--").arg(self.url).arg(dest);
        Some(git)
    }
}

pub(super) fn agent_clone(root: &Path, port: u16, branch: &str, token: &str) -> Option<Command> {
    if branch.is_empty() || branch.starts_with('-') || branch.chars().any(char::is_control) {
        return None;
    }
    Checkout {
        url: format!("http://127.0.0.1:{port}/repo.git"),
        token: token.into(),
        reference: branch.into(),
        path: "repo".into(),
        merge: false,
    }
    .clone_command(root, true)
}

pub(super) fn command(
    root: &Path,
    request: &ExecSpawnRequest,
) -> Result<Command, NodeRequestError> {
    isolated(root, request, None)
}

pub(super) fn isolated(
    root: &Path,
    request: &ExecSpawnRequest,
    runtime: Option<&Path>,
) -> Result<Command, NodeRequestError> {
    if !request.env.is_empty() {
        return Err(NodeRequestError::InvalidParams(
            "unexpected runtime environment".into(),
        ));
    }
    isolated_command(root, request, runtime, false)
}

// Bubblewrap consumes --args from the pipe before exec. No shell parsing,
// environment file or secret-bearing argv, even for the wrapper processes.
// Runtime and Git helpers keep their original stdin (including agent tasks).
fn job_command(
    root: &Path,
    request: &ExecSpawnRequest,
) -> Result<(Command, Vec<u8>), NodeRequestError> {
    let cmd = isolated_command(root, request, None, true)?;
    let mut data = Vec::new();
    for (key, value) in &request.env {
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(NodeRequestError::InvalidParams(
                "invalid sandbox variable".into(),
            ));
        }
        for field in ["--setenv", key, value] {
            data.extend_from_slice(field.as_bytes());
            data.push(0);
        }
    }
    Ok((cmd, data))
}

fn isolated_command(
    root: &Path,
    request: &ExecSpawnRequest,
    runtime: Option<&Path>,
    piped_env: bool,
) -> Result<Command, NodeRequestError> {
    validate_exec_request(request)?;
    let invalid = || NodeRequestError::InvalidParams("invalid sandbox workspace".into());
    let cwd = Path::new(request.cwd.as_deref().ok_or_else(invalid)?);
    let relative = cwd.strip_prefix(root).map_err(|_| invalid())?;
    if !root.is_absolute()
        || root.is_symlink()
        || !root.is_dir()
        || relative
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(invalid());
    }
    // Only bwrap resolves the inner cwd, after switching roots. No workflow
    // variable (including loader options) is inherited by a host process.
    let mut cmd = Command::new("/usr/bin/prlimit");
    cmd.env_clear().current_dir("/").args([
        "--nproc=256:256",
        "--as=2147483648:2147483648",
        "--fsize=268435456:268435456",
        "--core=0:0",
        "--nofile=1024:1024",
        "--",
    ]);
    if piped_env {
        // --args closes the descriptor it consumes. Preserve the job's normal
        // EOF on stdin instead of leaving fd 0 closed (e.g. Python stdin=None).
        cmd.args(["/bin/sh", "-c", r#"exec "$@" 3<&0 </dev/null"#, "sh"]);
    }
    cmd.args([
        "/usr/bin/bwrap",
        "--unshare-user",
        "--uid",
        "65534",
        "--gid",
        "65534",
        "--unshare-pid",
        "--unshare-net",
        "--unshare-ipc",
        "--unshare-uts",
        "--cap-drop",
        "ALL",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
    ]);
    for directory in [
        "/usr/bin",
        "/usr/lib",
        "/usr/lib64",
        "/bin",
        "/lib",
        "/lib64",
    ] {
        cmd.args(["--ro-bind-try", directory, directory]);
    }
    if let Some(path) = runtime {
        cmd.arg("--ro-bind").arg(path).arg("/runtime");
    }
    // Bubblewrap exports the literal --chdir as PWD. Joining an empty suffix
    // would produce /work/ instead of the canonical workspace root.
    let mut inner = Path::new("/work").to_path_buf();
    if !relative.as_os_str().is_empty() {
        inner.push(relative);
    }
    cmd.args([
        "--dev", "/dev", "--size", "67108864", "--tmpfs", "/tmp", "--bind",
    ])
    .arg(root)
    .args(["/work", "--chdir"])
    .arg(inner)
    .args([
        "--remount-ro",
        "/",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "LANG",
        "C.UTF-8",
    ]);
    if piped_env {
        cmd.args(["--args", "3"]);
    }
    if request.argv[0].contains('=') {
        return Err(NodeRequestError::InvalidParams(
            "invalid sandbox program".into(),
        ));
    }
    cmd.arg("--").args(&request.argv);
    Ok(cmd)
}

pub(super) async fn probe() -> bool {
    #[cfg(target_os = "linux")]
    if nix::unistd::geteuid().is_root() || nix::unistd::getuid().is_root() {
        return false;
    }
    if !cfg!(target_os = "linux") {
        return false;
    }
    let Ok(root) = tempfile::tempdir_in(super::node_state_root()) else {
        return false;
    };
    let request = ExecSpawnRequest {
        argv: vec!["/bin/sh".into(), "-ec".into(),
            r#"test "$JEWEL_ENV_PROBE" = '--probe value' && test "$(id -u)" = 65534 && test "$PWD" = /work && test ! -e /home && test ! -e /proc && test ! -e /run && test ! -w / && echo ok > probe"#.into()],
        cwd: Some(root.path().to_string_lossy().into_owned()),
        env: [("JEWEL_ENV_PROBE".into(), "--probe value".into())].into(),
        timeout_ms: Some(2000),
    };
    let Ok((mut cmd, data)) = job_command(root.path(), &request) else {
        return false;
    };
    let output = async {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt;
        let mut child = cmd
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut pipe = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("missing probe pipe"))?;
        pipe.write_all(&data).await?;
        drop(pipe);
        child.wait().await
    };
    tokio::time::timeout(Duration::from_secs(2), output)
        .await
        .is_ok_and(|r| r.is_ok_and(|o| o.success()))
        && std::fs::read(root.path().join("probe")).is_ok_and(|v| v == b"ok\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_workspace_limits_are_rejected_before_opening_the_sandbox() {
        let mut node = crate::NodeConnection::default();
        for value in [
            json!(null),
            json!(false),
            json!(""),
            json!("1048576"),
            json!([]),
            json!({}),
            json!(-1),
            json!(0),
            json!(1_048_575),
            json!(2_147_483_649_u64),
            json!(u64::MAX),
            json!(1_048_576.0),
            json!(1_048_576.5),
        ] {
            let response = node
                .dispatch(RpcRequest {
                    id: 1,
                    method: "sandbox.open".into(),
                    params: json!({"job_id":"job", "attempt":1, "workspace_limit_bytes":value}),
                })
                .await;
            assert_eq!(
                response,
                invalid_params_response(1, "invalid workspace_limit_bytes".into()),
                "{value}"
            );
            assert!(
                node.workspace.is_none()
                    && node.workspace_lease.is_none()
                    && node.sandbox.is_none()
            );
        }
    }

    #[test]
    fn workspace_limit_is_bound_to_the_attempt_and_only_echoed_when_requested() {
        let root = PathBuf::from("attempt");
        let legacy = Attempt::new(root.clone(), 1, Limits::parse(&json!({})).unwrap());
        let original = json!({"path":root,"job_deadline":1,"job_env_pipe":1});
        assert_eq!(legacy.open_result(), original);
        for bytes in [1_048_576, 1_048_577, 2_147_483_648_u64] {
            let params = json!({"budget_ms":60_000, "workspace_limit_bytes":bytes});
            let attempt = Attempt::new(root.clone(), 2, Limits::parse(&params).unwrap());
            let mut expected = original.clone();
            expected["workspace_limit_bytes"] = json!(bytes);
            assert_eq!(attempt.open_result(), expected);
            assert_eq!(attempt.workspace(), (root.clone(), bytes));
        }
        assert_eq!(legacy.workspace(), (root, 2_147_483_648_u64));
        assert!(Limits::parse(&json!({"budget_ms":0,"workspace_limit_bytes":1_048_576})).is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn workspace_limit_stops_running_and_fast_steps_and_blocks_reuse() {
        for running in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let limits = Limits::parse(&json!({"workspace_limit_bytes":1_048_577})).unwrap();
            let mut attempt = Attempt::new(tmp.path().to_owned(), 1, limits);
            // Keep the checkout just below the limit. The next step adds two bytes.
            std::fs::File::create(tmp.path().join("checkout"))
                .unwrap()
                .set_len(1_048_576)
                .unwrap();
            let mut cmd = Command::new("sh");
            cmd.current_dir(tmp.path()).args([
                "-c",
                if running {
                    "printf ok; printf xx > step; exec sleep 20"
                } else {
                    "printf ok; printf xx > step"
                },
            ]);
            let started = attempt.launch(1, cmd, None, 30_000).await.result.unwrap();
            let id = started["session_id"].as_str().unwrap();
            let mut status = crate::exec_sessions().lock().await[id].status.clone();
            tokio::time::timeout(Duration::from_secs(5), status.wait_for(Option::is_some))
                .await
                .unwrap()
                .unwrap();
            let result = attempt
                .dispatch(RpcRequest {
                    id: 2,
                    method: "exec.poll".into(),
                    params: started,
                })
                .await
                .result
                .unwrap();
            assert_eq!(result["status"], crate::WORKSPACE_LIMIT);
            assert_eq!(result["stdout"], "ok");
            let next = attempt
                .dispatch(RpcRequest {
                    id: 3,
                    method: "sandbox.start".into(),
                    params: json!({}),
                })
                .await;
            assert_eq!(next, crate::storage_full_response(3));
        }
    }

    #[tokio::test]
    async fn sandbox_channel_refuses_host_commands_and_late_checkout() {
        let root = tempfile::tempdir().unwrap();
        let mut attempt = Attempt::new(
            root.path().to_owned(),
            1,
            Limits::parse(&json!({"budget_ms":60_000})).unwrap(),
        );
        for method in [
            "exec.start",
            "exec.spawn",
            "workspace.open",
            "agent.start",
            "sandbox.start",
            "sandbox.checkout",
        ] {
            let result = attempt
                .dispatch(RpcRequest {
                    id: 1,
                    method: method.into(),
                    params: serde_json::json!({"argv":["true"]}),
                })
                .await;
            assert!(result.error.is_some());
        }
        assert!(!attempt.fresh);
        assert!(attempt.session.is_none());
        let checkout = |path: &str| Checkout {
            url: "https://example.org/git/org/repo.git".into(),
            reference: "main".into(),
            token: "test".into(),
            path: path.into(),
            merge: false,
        };
        for path in ["/other", "../other", "a/../b", "a\\b", "a//b", "."] {
            assert!(checkout(path).command(root.path()).is_none());
        }
        let git = checkout("nested/repo").command(root.path()).unwrap();
        assert!(git.as_std().get_args().any(|a| a == "--no-checkout"));
        assert!(checkout("repo").command(root.path()).is_none());
    }

    #[test]
    fn only_the_attempt_is_bound_and_workflow_env_is_inside_the_sandbox() {
        let root = tempfile::tempdir().unwrap();
        let mut request = ExecSpawnRequest {
            argv: vec!["sh".into(), "-c".into(), "echo hello".into()],
            cwd: None,
            env: [("LD_LIBRARY_PATH".into(), "fixture".into())].into(),
            timeout_ms: None,
        };
        for cwd in [
            root.path().join("../other"),
            root.path().parent().unwrap().join("other"),
        ] {
            request.cwd = Some(cwd.to_string_lossy().into_owned());
            assert!(job_command(root.path(), &request).is_err());
        }
        request.cwd = Some(root.path().join("repo").to_string_lossy().into_owned());
        assert!(command(root.path(), &request).is_err());
        let (cmd, data) = job_command(root.path(), &request).unwrap();
        let arguments = cmd
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy())
            .collect::<Vec<_>>();
        assert!(arguments.ends_with(&[
            "--args".into(),
            "3".into(),
            "--".into(),
            "sh".into(),
            "-c".into(),
            "echo hello".into()
        ]));
        assert_eq!(cmd.as_std().get_envs().count(), 0);
        assert!(!arguments.iter().any(|a| a.contains("fixture")));
        assert_eq!(data, b"--setenv\0LD_LIBRARY_PATH\0fixture\0");
        request.env.insert("X".into(), "bad\0--bind".into());
        assert!(job_command(root.path(), &request).is_err());
        assert_eq!(arguments.iter().filter(|a| *a == "--bind").count(), 1);
    }
}
