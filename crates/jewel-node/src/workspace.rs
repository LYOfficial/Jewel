// SPDX-License-Identifier: GPL-3.0-or-later
//! Reuse only the original single-agent stdio channel after confirmed shutdown.
use super::*;
use serde_json::{json, Value};

#[derive(Default)]
pub(super) enum Handoff {
    #[default]
    Idle,
    Running(String),
    Stopped(String),
    Attached(String),
}

impl Handoff {
    pub(super) fn idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub(super) fn started(&mut self, session: String) {
        *self = Self::Running(session);
    }

    pub(super) fn stopped(&mut self, reply: &RpcResponse) {
        if let (Self::Running(session), Some(result)) = (&*self, &reply.result) {
            if result["stopped"] == true && result["session_id"] == *session {
                *self = Self::Stopped(session.clone());
            }
        }
    }

    pub(super) fn dispatch(&mut self, root: Option<&Path>, request: RpcRequest) -> RpcResponse {
        let id = request.id;
        let result = root.and_then(|root| self.handle(root, &request.method, request.params));
        match result {
            Some(value) => RpcResponse {
                id,
                result: Some(value),
                error: None,
            },
            None => invalid_params_response(id, "workspace unavailable".into()),
        }
    }

    fn handle(&mut self, root: &Path, method: &str, input: Value) -> Option<Value> {
        let lease = input["takeover_id"].as_str()?;
        match self {
            Self::Stopped(session)
                if method == "workspace.attach"
                    && cfg!(target_os = "linux")
                    && input["session_id"] == *session
                    && validate_session_id(lease).is_ok() =>
            {
                *self = Self::Attached(lease.into());
                Some(json!({"takeover_id":lease}))
            }
            Self::Attached(active) if method == "workspace.file" && active == lease => {
                file(root, &input).or_else(|| Some(json!({"error":"unavailable"})))
            }
            _ => None,
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn file(_: &Path, _: &Value) -> Option<Value> {
    None
}

// Pin every directory before descending. Use the same parent descriptor for
// opening the original and for the same-directory atomic replacement. A path
// swap cannot redirect the temporary write through a symlink or hard link.
#[cfg(target_os = "linux")]
fn file(root: &Path, input: &Value) -> Option<Value> {
    use nix::libc::{O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
    use std::{
        fs::{File, OpenOptions, Permissions},
        io::Read,
        os::unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            io::AsRawFd,
        },
    };
    const LIMIT: usize = 128 * 1024;
    let path = input["path"].as_str()?;
    if path.len() > 1024
        || path.split('/').any(|part| {
            part.is_empty()
                || part.ends_with(['.', ' '])
                || part.contains(['\\', ':', '\0', '\r', '\n'])
                || part.eq_ignore_ascii_case(".git")
        })
    {
        return None;
    }
    let dir = |p: &Path| {
        OpenOptions::new()
            .read(true)
            .custom_flags(O_DIRECTORY | O_NOFOLLOW)
            .open(p)
            .ok()
    };
    let pinned = |f: &File| PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()));
    let mut parent = dir(root)?;
    let mut parts = std::iter::once("repo").chain(path.split('/')).peekable();
    let name = loop {
        let part = parts.next()?;
        if parts.peek().is_none() {
            break part;
        }
        parent = dir(&pinned(&parent).join(part))?;
    };
    let dest = pinned(&parent).join(name);
    let original = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&dest)
        .ok()?;
    let meta = original.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > LIMIT as u64 {
        return None;
    }
    let mut content = String::new();
    original
        .take(LIMIT as u64 + 1)
        .read_to_string(&mut content)
        .ok()?;
    if content.len() > LIMIT || content.contains('\0') {
        return None;
    }
    let digest = |s: &str| hex::encode(Sha256::digest(s.as_bytes()));
    if let Some(update) = input.get("content") {
        let text = update.as_str()?;
        if text.len() > LIMIT || text.contains('\0') {
            return None;
        }
        if input["expected_sha256"] != digest(&content) {
            return Some(json!({"error":"changed"}));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(pinned(&parent)).ok()?;
        tmp.write_all(text.as_bytes()).ok()?;
        tmp.as_file()
            .set_permissions(Permissions::from_mode(meta.mode() & 0o777))
            .ok()?;
        tmp.as_file().sync_all().ok()?;
        let current = dest.symlink_metadata().ok()?;
        if (meta.dev(), meta.ino(), 1) != (current.dev(), current.ino(), current.nlink()) {
            return None;
        }
        tmp.persist(&dest).ok()?;
        content = text.to_owned();
    }
    Some(json!({"path":path,"sha256":digest(&content),"content":content}))
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn attached_checkout_is_single_owner_and_writes_require_the_read_digest() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let path = repo.join("src/样例");
    std::fs::write(&path, "before\r\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = Handoff::default();
    state.started("session".into());
    let attach = json!({"takeover_id":"lease","session_id":"session"});
    for (id, stopped) in [("other", true), ("session", false), ("session", true)] {
        assert!(state
            .handle(root, "workspace.attach", attach.clone())
            .is_none());
        state.stopped(&RpcResponse {
            id: 1,
            result: Some(json!({"session_id":id,"stopped":stopped})),
            error: None,
        });
    }
    state
        .handle(root, "workspace.attach", attach.clone())
        .unwrap();
    assert!(state.handle(root, "workspace.attach", attach).is_none());
    let mut read = json!({"takeover_id":"other","path":"src/样例"});
    assert!(state.handle(root, "workspace.file", read.clone()).is_none());
    read["takeover_id"] = json!("lease");
    let result = state.handle(root, "workspace.file", read.clone()).unwrap();
    assert_eq!(result["content"], "before\r\n");
    read["expected_sha256"] = result["sha256"].clone();
    read["content"] = json!("after\n");
    assert_eq!(file(root, &read).unwrap()["content"], "after\n");
    assert_eq!(file(root, &read).unwrap()["error"], "changed");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o755);
    std::fs::write(root.join("outside"), "private").unwrap();
    symlink(root, repo.join("up")).unwrap();
    symlink(root.join("outside"), repo.join("link")).unwrap();
    std::fs::hard_link(root.join("outside"), repo.join("alias")).unwrap();
    for name in [
        "../outside",
        ".git/config",
        "up/outside",
        "alias",
        "link",
        "src",
        "/outside",
    ] {
        assert!(file(root, &json!({"path":name})).is_none());
    }
}
