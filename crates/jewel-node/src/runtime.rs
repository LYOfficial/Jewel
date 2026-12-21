// SPDX-License-Identifier: GPL-3.0-or-later
//! A private copy per SSH channel, outside the repository and its import path.
use super::{sandbox, ExecSpawnRequest};
use std::{fs, io, path::Path, time::Duration};
use tempfile::TempDir;
use tokio::{process::Command, task::JoinHandle};

const FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/agent.rs"));
const BOOT: &str = "import sys, runpy; sys.path.insert(0, sys.argv.pop(1)); runpy.run_module(sys.argv.pop(1), run_name='__main__')";
const CHECK: &str = "import sys; sys.path.insert(0, sys.argv.pop(1)); import jewel_agent.bench, jewel_agent.group; sys.exit(sys.version_info < (3, 11))";

const PROBE: &str = r#"
import os, sys, socket, subprocess
sys.path.insert(0, '/runtime')
import jewel_agent.bench, jewel_agent.group
assert sys.version_info >= (3, 11) and os.getuid() == 65534 and os.getcwd() == '/work'
assert not any(os.path.exists(p) for p in ('/home','/proc','/run'))
assert not os.access('/runtime', os.W_OK) and not os.access('/', os.W_OK)
assert 'JEWEL_FIXTURE_MARKER' not in os.environ
subprocess.run(['git','--version'], check=True)
with socket.socket(socket.AF_UNIX) as s:
    s.settimeout(2)
    s.connect('/runtime/gateway.sock')
    s.sendall(b'probe')
    assert s.recv(2, socket.MSG_WAITALL) == b'ok'
with open('probe','wb') as f: f.write(b'ok')
"#;

pub(super) struct Runtime {
    dir: TempDir,
    relay: Option<JoinHandle<()>>,
}

pub(super) struct Channel {
    pub port: u16,
    pub phase: Phase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Single,
    Group,
    Evaluation,
}

pub(super) enum Phase {
    Fresh,
    Cloned(String),
    Ready,
    Running {
        session: String,
        purpose: Purpose,
        _runtime: Runtime,
    },
    Finished {
        purpose: Purpose,
        success: bool,
    },
    Handoff,
    Closed,
}

impl Channel {
    pub fn allows(&self, method: &str, params: &serde_json::Value) -> bool {
        match (&self.phase, method) {
            (Phase::Fresh, "agent.checkout" | "bench.run")
            | (Phase::Cloned(_), "agent.materialize")
            | (Phase::Ready, "agent.run")
            | (
                Phase::Running {
                    purpose: Purpose::Group,
                    ..
                }
                | Phase::Finished {
                    purpose: Purpose::Group,
                    ..
                },
                "agent.child_diff",
            )
            | (
                Phase::Finished {
                    purpose: Purpose::Single | Purpose::Group,
                    success: true,
                },
                "agent.checkpoint" | "agent.files",
            )
            | (Phase::Handoff, "workspace.attach" | "workspace.file" | "workspace.list") => true,
            (Phase::Running { session, .. }, "exec.poll" | "exec.cancel") => {
                params["session_id"].as_str() == Some(session)
            }
            _ => false,
        }
    }

    pub async fn checkout(&mut self, root: &Path, params: &serde_json::Value) -> Option<()> {
        self.phase = Phase::Closed;
        let base = params["base"].as_str()?;
        if !matches!(base.len(), 40 | 64) || !base.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut git = sandbox::agent_clone(
            root,
            self.port,
            params["branch"].as_str()?,
            params["token"].as_str()?,
        )?;
        if !success(&mut git, root).await {
            return None;
        }
        self.phase = Phase::Cloned(base.into());
        Some(())
    }

    pub async fn materialize(&mut self, root: &Path) -> Option<()> {
        let Phase::Cloned(base) = std::mem::replace(&mut self.phase, Phase::Closed) else {
            return None;
        };
        let mut git = sandbox::command(
            root,
            &super::ExecSpawnRequest {
                argv: vec![
                    "/bin/sh".into(),
                    "-ec".into(),
                    r#"test "$(git rev-parse HEAD)" = "$1" && exec git checkout --detach "$1""#
                        .into(),
                    "sh".into(),
                    base,
                ],
                cwd: Some(root.join("repo").to_str()?.into()),
                env: Default::default(),
                timeout_ms: None,
            },
        )
        .ok()?;
        if !success(&mut git, root).await {
            return None;
        }
        self.phase = Phase::Ready;
        Some(())
    }
}

async fn success(cmd: &mut Command, root: &Path) -> bool {
    use std::process::Stdio;
    if !super::workspace_budget::headroom(root).await {
        return false;
    }
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok((mut child, mut group)) = super::CommandGroup::spawn(cmd) else {
        return false;
    };
    let success = tokio::select! {
        result = child.wait() => result.is_ok_and(|status| status.success()),
        _ = tokio::time::sleep(Duration::from_secs(25)) => false,
        _ = super::workspace_budget::watch(Some(root)) => false,
    };
    let stopped = group.stop().is_ok();
    if !success {
        let _ = child.kill().await;
        return false;
    }
    stopped && super::workspace_budget::within(root).await
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(task) = self.relay.take() {
            task.abort();
        }
    }
}

impl Runtime {
    pub fn unpack() -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.prefix("jewel-runtime-").tempdir()?;
        if !dir.path().is_absolute() || dir.path().to_str().is_none() {
            return Err(io::Error::other("invalid runtime directory"));
        }
        let package = dir.path().join("jewel_agent");
        fs::create_dir_all(package.join("harness/profiles"))?;
        for (name, bytes) in FILES {
            fs::write(package.join(name), bytes)?;
        }
        Ok(Self { dir, relay: None })
    }

    // Ignore user site packages, PYTHONPATH and the working directory. Both
    // entry points need only the standard library and the pinned sources.
    fn python<'a>(script: &'a str, path: &'a str) -> [&'a str; 7] {
        ["python3", "-I", "-S", "-B", "-c", script, path]
    }

    pub fn command(&self, root: &Path, cwd: &Path, bench: bool) -> Option<Command> {
        let args: &[&str] = if bench {
            &["jewel_agent.bench"]
        } else {
            &["jewel_agent.cli", "run", "--task-file", "-"]
        };
        let argv = Self::python(BOOT, "/runtime")
            .into_iter()
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        self.isolated(root, cwd, argv)
    }

    fn isolated(&self, root: &Path, cwd: &Path, argv: Vec<String>) -> Option<Command> {
        let exec = ExecSpawnRequest {
            argv,
            cwd: Some(cwd.to_str()?.into()),
            env: Default::default(),
            timeout_ms: Some(600_000),
        };
        sandbox::isolated(root, &exec, Some(self.dir.path())).ok()
    }

    // The SSH forward is selected once by the controller. Neither the repository
    // nor an HTTP header can change the address. Dropping the JoinSet closes all
    // outstanding streams, including both role requests during group execution.
    #[cfg(target_os = "linux")]
    pub fn connect(&mut self, port: u16) -> io::Result<()> {
        use tokio::net::{TcpStream, UnixListener};
        let listener = UnixListener::bind(self.dir.path().join("gateway.sock"))?;
        self.relay = Some(tokio::spawn(async move {
            let mut streams = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = streams.join_next(), if !streams.is_empty() => {},
                    incoming = listener.accept(), if streams.len()<4 => {
                        let Ok((mut local, _)) = incoming else { break };
                        streams.spawn(async move {
                            let _ = tokio::time::timeout(Duration::from_secs(125), async {
                                let mut remote = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await?;
                                tokio::io::copy_bidirectional(&mut local, &mut remote).await
                            }).await;
                        });
                    }
                }
            }
        }));
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    pub fn connect(&mut self, _: u16) -> io::Result<()> {
        Err(io::Error::other("agent isolation unavailable"))
    }

    pub async fn probe() -> bool {
        #[cfg(target_os = "linux")]
        if nix::unistd::geteuid().is_root() || nix::unistd::getuid().is_root() {
            return false;
        }
        tokio::time::timeout(Duration::from_secs(4), Self::check())
            .await
            .is_ok_and(|r| r.is_some())
    }

    async fn check() -> Option<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let root = tempfile::tempdir_in(super::node_state_root()).ok()?;
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .ok()?;
        let mut runtime = Self::unpack().ok()?;
        runtime.connect(listener.local_addr().ok()?.port()).ok()?;
        let mut cmd = runtime.isolated(
            root.path(),
            root.path(),
            ["python3", "-I", "-S", "-B", "-c", PROBE]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        )?;
        let echo = async {
            let (mut socket, _) = listener.accept().await.ok()?;
            let mut buf = [0; 5];
            socket.read_exact(&mut buf).await.ok()?;
            if &buf != b"probe" {
                return None;
            }
            socket.write_all(b"ok").await.ok()
        };
        let run = async {
            let out = cmd.kill_on_drop(true).output().await.ok()?;
            (out.status.success() && fs::read(root.path().join("probe")).ok()? == b"ok")
                .then_some(())
        };
        tokio::try_join!(async { echo.await.ok_or(()) }, async {
            run.await.ok_or(())
        })
        .ok()?;
        Some(())
    }

    pub async fn available() -> bool {
        let Ok(runtime) = Self::unpack() else {
            return false;
        };
        super::probe_command(&Self::python(
            CHECK,
            runtime.dir.path().to_str().expect("validated runtime path"),
        ))
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn only_successful_coding_sessions_can_export_edits() {
        let temp = tempfile::tempdir().unwrap();
        let mut node = super::super::NodeConnection::default();
        let root = node.open_workspace(temp.path(), "session", 1).unwrap();
        fs::create_dir(root.join("repo")).unwrap();
        fs::write(root.join("repo/result"), "edited").unwrap();
        let request = || super::super::RpcRequest {
            id: 1,
            method: "agent.files".into(),
            params: json!({"paths":["result"]}),
        };
        for purpose in [Purpose::Single, Purpose::Group, Purpose::Evaluation] {
            for success in [true, false] {
                node.agent = Some(Channel {
                    port: 1,
                    phase: Phase::Finished { purpose, success },
                });
                let result = node.dispatch(request()).await;
                if success && purpose != Purpose::Evaluation {
                    assert_eq!(result.result, Some(json!({"result":"edited"})));
                } else {
                    assert!(result.error.is_some());
                }
            }
        }
    }
}
