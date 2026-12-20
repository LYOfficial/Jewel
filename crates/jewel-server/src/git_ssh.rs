// SPDX-License-Identifier: GPL-3.0-or-later
//! Personal Git keys and the optional, Git-only SSH listener.
use super::*;
use anyhow::ensure;
use russh::{
    keys::{self, Algorithm, HashAlg, PublicKey},
    server::{self, Auth, Msg, Session, VerifiedPublicKey},
    Channel, ChannelId, MethodKind, MethodSet,
};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::ChildStdin,
    sync::Semaphore,
    time::{sleep_until, timeout_at, Instant},
};

// Stop feeding Git on pressure. Never kill it in response to a late sample:
// the client needs Git's own result if a ref update has already committed.
pub(super) async fn feed_push(
    mut reader: impl AsyncRead + Unpin,
    mut stdin: ChildStdin,
    repo: &FsPath,
) -> std::io::Result<()> {
    let mut buf = vec![0; 65536];
    let mut next_check = tokio::time::Instant::now();
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let now = tokio::time::Instant::now();
        if now >= next_check {
            if data_disk::push_budget(repo).is_none() {
                break;
            }
            next_check = now + Duration::from_millis(250);
        }
        if let Err(error) = stdin.write_all(&buf[..n]).await {
            if error.kind() == std::io::ErrorKind::BrokenPipe {
                break;
            }
            return Err(error);
        }
    }
    Ok(())
}

fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// List the current user's Git public key fingerprints.
#[utoipa::path(get, path = "/api/v1/git-keys", operation_id = "list_git_keys", tag = "Git credentials",
    responses((status = 200, body = openapi::Items<jewel_store::GitKey>)))]
pub async fn list(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let items = store.git_keys(session).await.map_err(store_error)?;
    Ok(private_json(openapi::Items { items }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddKey {
    #[schema(min_length = 1, max_length = 80)]
    title: String,
    /// One OpenSSH Ed25519 public key line.
    public_key: String,
}

/// Register a personal Git SSH public key.
#[utoipa::path(post, path = "/api/v1/git-keys", operation_id = "add_git_key", tag = "Git credentials", request_body = AddKey,
    responses((status = 201), (status = 400, description = "Invalid title or Ed25519 public key"),
        (status = 409, description = "Duplicate key or limit reached"), (status = 413, description = "Body exceeds 16 KiB"),
        (status = 422, description = "Invalid key request")))]
pub async fn add(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<AddKey>,
) -> Result<StatusCode, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let title = input.title.trim();
    let text = input.public_key.trim();
    let invalid = || {
        api_error::response(
            StatusCode::BAD_REQUEST,
            "请填写名称和一行 OpenSSH Ed25519 公钥",
        )
    };
    if title.is_empty()
        || title.chars().count() > 80
        || title.chars().any(char::is_control)
        || text.len() > 4096
        || text.contains(['\r', '\n'])
    {
        return Err(invalid());
    }
    let key = PublicKey::from_openssh(text).map_err(|_| invalid())?;
    if key.algorithm() != Algorithm::Ed25519 {
        return Err(invalid());
    }
    store
        .add_git_key(session, title, &fingerprint(&key))
        .await
        .map_err(|err| match err {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "公钥已登记或已达到 32 把上限")
            }
            _ => store_error(err),
        })?;
    Ok(StatusCode::CREATED)
}

/// Remove a personal Git SSH public key.
#[utoipa::path(post, path = "/api/v1/git-keys/{id}/remove", operation_id = "remove_git_key", tag = "Git credentials",
    responses((status = 204), (status = 404, description = "Unknown key for this account")))]
pub async fn remove(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    store
        .remove_git_key(session, &id)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn default_ref(repo: &FsPath) -> Result<String> {
    ensure!(default_branch::visible(repo));
    let head = std::fs::read_to_string(repo.join("HEAD"))?;
    // Only remove the line ending: Unicode whitespace can be part of a Git ref.
    let branch = head
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("ref: refs/heads/")
        .context("expected symbolic HEAD")?;
    jewel_git::validate_branch(branch)?;
    Ok(format!("refs/heads/{branch}"))
}

// Don't let an idle first push block unrelated repositories. The data root
// is exclusively locked by the server, so this reservation is process-local.
static SEEDING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
pub struct Seed(PathBuf);
impl Seed {
    pub(super) fn reserve(repo: &FsPath) -> Result<Self> {
        let path = repo.canonicalize()?;
        ensure!(
            SEEDING.lock().unwrap().insert(path.clone()),
            "repository initialization in progress"
        );
        Ok(Self(path))
    }
}

impl Drop for Seed {
    fn drop(&mut self) {
        SEEDING.lock().unwrap().remove(&self.0);
    }
}

// Share receive policy across SSH and Smart HTTP. Recheck at RPC time, not
// just when advertising. A freshly initialized branch can be seeded once.
pub async fn pack(
    repo: &FsPath,
    command: &str,
    receive: Option<(u64, Option<&pushes::Hook>)>,
) -> Result<(TokioCommand, Option<Seed>)> {
    let mut guard = None;
    let mut git = TokioCommand::new("git");
    git.args([
        "--no-replace-objects",
        "-c",
        "transfer.hideRefs=refs/jewel/",
        "-c",
        "transfer.hideRefs=refs/replace/",
        "-c",
        "receive.fsckObjects=true",
        "-c",
        "receive.autogc=false",
    ]);
    if command == "receive-pack" {
        if let Some((budget, grant)) = receive {
            ensure!(budget != 0);
            git.arg("-c").arg(format!("receive.maxInputSize={budget}"));
            pushes::Hook::attach(&mut git, repo, grant).await?;
        }
        let head = default_ref(repo)?;
        // A long-lived receive-pack may outlive a default branch switch.
        git.env("JEWEL_RECEIVE_HEAD", &head);
        if head != "refs/heads/main" {
            git.args(["-c", "receive.hideRefs=refs/heads/main"]);
        }
        let exists = || async {
            let output = TokioCommand::new("git")
                .arg("-C")
                .arg(repo)
                .args(["show-ref", "--verify", "--quiet", &head])
                .kill_on_drop(true)
                .status()
                .await?;
            ensure!(matches!(output.code(), Some(0 | 1)), "cannot read HEAD");
            Ok::<bool, anyhow::Error>(output.success())
        };
        if !exists().await? {
            let lock = Seed::reserve(repo)?;
            if !exists().await? {
                guard = Some(lock);
            }
        }
        if guard.is_none() {
            git.arg("-c").arg(format!("receive.hideRefs={head}"));
        }
    }
    git.arg(command).kill_on_drop(true);
    Ok((git, guard))
}

#[derive(Clone, Serialize, utoipa::ToSchema)]
pub struct Endpoint {
    port: u16,
    fingerprint: String,
}

pub async fn start(store: Store) -> Result<Option<Endpoint>> {
    let git = &config::get().git_ssh;
    let Some(bind) = &git.bind else {
        return Ok(None);
    };
    let path = git
        .host_key
        .as_ref()
        .context("set JEWEL_GIT_SSH_HOST_KEY for Git SSH")?;
    let host = keys::load_secret_key(path, None).context("load Git SSH host key")?;
    let listener = TokioListener::bind(bind).await.context("bind Git SSH")?;
    let endpoint = Endpoint {
        port: git.public_port.unwrap_or(listener.local_addr()?.port()),
        fingerprint: fingerprint(host.public_key()),
    };
    ensure!(endpoint.port != 0, "invalid Git SSH public port");
    let config = Arc::new(server::Config {
        keys: vec![host],
        methods: MethodSet::from([MethodKind::PublicKey].as_slice()),
        max_auth_attempts: 4,
        inactivity_timeout: Some(Duration::from_secs(90)),
        auth_rejection_time_initial: Some(Duration::ZERO),
        nodelay: true,
        ..Default::default()
    });
    tracing::info!(port=endpoint.port, fingerprint=%endpoint.fingerprint,"Git SSH ready");
    tokio::spawn(async move {
        let slots = Arc::new(Semaphore::new(64));
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let client = Client {
                store: store.clone(),
                identity: None,
                channel: None,
                cancel: None,
                v2: false,
            };
            let config = config.clone();
            tokio::spawn(async move {
                let _slot = slot;
                if let Ok(Ok((_handle, session))) = timeout(
                    Duration::from_secs(10),
                    server::start_stream(config, socket, client),
                )
                .await
                {
                    let _ = timeout(Duration::from_secs(660), session).await;
                }
            });
        }
    });
    Ok(Some(endpoint))
}

struct Client {
    store: Store,
    identity: Option<Identity>,
    channel: Option<Channel<Msg>>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    v2: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    user: String,
    username: String,
    registration: String,
    fingerprint: String,
}

impl Identity {
    async fn lookup(store: &Store, fingerprint: &str) -> Result<Self> {
        let (user, registration) = store
            .git_key_registration(fingerprint)
            .await?
            .context("unregistered Git key")?;
        let username = store.user(&user).await?.username;
        Ok(Self {
            user,
            username,
            registration,
            fingerprint: fingerprint.into(),
        })
    }

    async fn read_lease(&self, store: &Store, grant: &jewel_store::GitGrant) -> Result<Instant> {
        let deadline = Instant::now() + Duration::from_millis(250);
        timeout_at(deadline, async {
            ensure!(Self::lookup(store, &self.fingerprint).await? == *self);
            // Check the original registration and effective access in one snapshot.
            ensure!(grant.check(store, false).await?);
            Ok(deadline)
        })
        .await?
    }
}

// One lease for both directions, including idle negotiation and draining Git
// after client EOF. Pause the transfer during renewal; never extend the lease
// by the time spent waiting on the database or by the number of SSH packets.
async fn guarded_upload(
    store: &Store,
    identity: &Identity,
    grant: &jewel_store::GitGrant,
    mut deadline: Instant,
    transfer: impl std::future::Future<Output = Result<bool>>,
) -> Result<bool> {
    tokio::pin!(transfer);
    loop {
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => deadline = identity.read_lease(store, grant).await?,
            result = &mut transfer => return result,
        }
    }
}

fn parse(data: &[u8]) -> Option<(&'static str, &str, &str)> {
    let (cmd, path) = std::str::from_utf8(data).ok()?.split_once(' ')?;
    let cmd = match cmd {
        "git-upload-pack" => "upload-pack",
        "git-receive-pack" => "receive-pack",
        _ => return None,
    };
    let path = path
        .strip_prefix('\'')?
        .strip_suffix('\'')?
        .strip_suffix(".git")?;
    let (owner, name) = path.strip_prefix('/').unwrap_or(path).split_once('/')?;
    bare_repo_path(FsPath::new(""), owner, name).ok()?;
    Some((cmd, owner, name))
}

impl server::Handler for Client {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if user == "git" && key.algorithm == &Algorithm::Ed25519 {
            let fp = fingerprint(key.public_key);
            if let Ok(identity) = Identity::lookup(&self.store, &fp).await {
                self.identity = Some(identity);
                return Ok(Auth::Accept);
            }
        }
        Ok(Auth::reject())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.identity.is_some() && self.channel.is_none() && self.cancel.is_none() {
            self.channel = Some(channel);
            reply.accept().await;
        }
        Ok(())
    }

    async fn env_request(
        &mut self,
        id: ChannelId,
        name: &str,
        value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "GIT_PROTOCOL"
            && value == "version=2"
            && self.channel.as_ref().is_some_and(|c| c.id() == id)
        {
            self.v2 = true;
            session.channel_success(id)
        } else {
            session.channel_failure(id)
        }
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(id)
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some((cmd, owner, name)) = parse(data) else {
            return session.channel_failure(id);
        };
        let Some(identity) = &self.identity else {
            return session.channel_failure(id);
        };
        let user = &identity.user;
        let grant = jewel_store::GitGrant::ssh(&identity.registration, user, owner, name);
        let read_until = if cmd == "upload-pack" {
            let Ok(deadline) = identity.read_lease(&self.store, &grant).await else {
                return session.channel_failure(id);
            };
            Some(deadline)
        } else if grant.check(&self.store, true).await.unwrap_or(false) {
            None
        } else {
            return session.channel_failure(id);
        };
        let Ok(repo) = browse_repository_path(owner, name) else {
            return session.channel_failure(id);
        };
        let receive = if cmd == "receive-pack" {
            let Some(budget) = data_disk::push_budget(&repo) else {
                return session.channel_failure(id);
            };
            let Ok(hook) = pushes::Hook::load(&self.store, owner, name, user, "ssh").await else {
                return session.channel_failure(id);
            };
            Some((budget, hook))
        } else {
            None
        };
        let Some(channel) = self.channel.take().filter(|c| c.id() == id) else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;
        let v2 = self.v2;
        let identity = identity.clone();
        let store = self.store.clone();
        let (cancel, disconnected) = tokio::sync::oneshot::channel();
        self.cancel = Some(cancel);
        tokio::spawn(async move {
            let (mut rx, tx) = channel.split();
            // Dropping the client cancels the transfer, not the reaper. Keep
            // both the path and first-push reservation until Git has exited.
            let path = repo.clone();
            let mut running = None;
            let work = async {
                let policy = receive.as_ref().map(|(budget, hook)| (*budget, Some(hook)));
                let (mut process, guard) = pack(&repo, cmd, policy).await?;
                if cmd == "receive-pack" {
                    process.env("JEWEL_RECEIVE_TOKEN_PIN", serde_json::to_string(&grant)?);
                }
                if v2 {
                    process.env("GIT_PROTOCOL", "version=2");
                }
                process
                    .arg("--")
                    .arg(&*repo)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                let (child, group) = jewel_node::CommandGroup::spawn(&mut process)?;
                let (child, _, _) = running.insert((child, group, guard));
                let mut stdin = child.stdin.take().unwrap();
                let mut stdout = child.stdout.take().unwrap();
                let mut writer = tx.make_writer();
                let send = async move {
                    let mut reader = rx.make_reader();
                    if cmd == "upload-pack" {
                        tokio::io::copy(&mut reader, &mut stdin).await?;
                    } else {
                        feed_push(reader, stdin, &repo).await?;
                    }
                    Ok::<_, anyhow::Error>(())
                };
                let output = async {
                    tokio::io::copy(&mut stdout, &mut writer).await?;
                    writer.flush().await?;
                    child.wait().await
                };
                tokio::pin!(output);
                let status = tokio::select! {
                    done=&mut output => done?,
                    sent=send => {sent?;output.await?}
                };
                pushes::Hook::finished(receive.map(|(_, hook)| hook)).await;
                Ok::<_, anyhow::Error>(status.success())
            };
            let run = async {
                if let Some(deadline) = read_until {
                    guarded_upload(&store, &identity, &grant, deadline, work).await
                } else {
                    work.await
                }
            };
            let success = tokio::select! {
                biased;
                _ = disconnected => false,
                result = timeout(Duration::from_secs(600), run) => matches!(result, Ok(Ok(true))),
            };
            if let Some((mut child, group, _guard)) = running {
                drop(group);
                if child.id().is_some() {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                }
            }
            drop(path);
            let _ = tx.eof().await;
            let _ = tx.exit_status(u32::from(!success)).await;
            let _ = tx.close().await;
        });
        Ok(())
    }
}
