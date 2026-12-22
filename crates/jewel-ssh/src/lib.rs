// SPDX-License-Identifier: GPL-3.0-or-later
//! SSH pool policy and typed command boundaries.
//!
//! Pinned russh sessions transport typed newline-delimited node requests.

use bytes::Bytes;
use jewel_node::{decode_line, encode_line, RpcRequest, RpcResponse};
use russh::{client, keys, Channel, ChannelMsg};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshServer {
    pub id: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub user: String,
    /// OpenSSH SHA256 fingerprint, normally `SHA256:<base64>`.
    pub host_key_fingerprint: String,
}

const fn default_port() -> u16 {
    22
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SshError {
    #[error("server id, host, and user are required")]
    InvalidServer,
    #[error("host-key fingerprint is required")]
    MissingFingerprint,
    #[error("host-key fingerprint mismatch: expected {expected}, got {actual}")]
    FingerprintMismatch { expected: String, actual: String },
    #[error("command must contain a program")]
    EmptyCommand,
    #[error("empty command argument")]
    EmptyArgument,
    #[error("path must be a safe relative path: {0}")]
    UnsafePath(String),
}

impl SshServer {
    pub fn validate(&self) -> Result<(), SshError> {
        if self.id.trim().is_empty() || self.host.trim().is_empty() || self.user.trim().is_empty() {
            return Err(SshError::InvalidServer);
        }
        if self.host_key_fingerprint.trim().is_empty() {
            return Err(SshError::MissingFingerprint);
        }
        Ok(())
    }

    pub fn confirm_host_key(&self, actual: &str) -> Result<(), SshError> {
        self.validate()?;
        let expected = normalize_fingerprint(&self.host_key_fingerprint);
        let actual = normalize_fingerprint(actual);
        if expected == actual {
            Ok(())
        } else {
            Err(SshError::FingerprintMismatch { expected, actual })
        }
    }
}

fn normalize_fingerprint(value: &str) -> String {
    let value = value.trim();
    match value.split_once(':') {
        Some((algorithm, digest)) if algorithm.eq_ignore_ascii_case("SHA256") => {
            format!("SHA256:{digest}")
        }
        _ => value.to_owned(),
    }
}

/// An argv command, never a shell command string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgvCommand {
    pub argv: Vec<String>,
}

impl ArgvCommand {
    pub fn new<I, S>(argv: I) -> Result<Self, SshError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let command = Self {
            argv: argv.into_iter().map(Into::into).collect(),
        };
        command.validate()?;
        Ok(command)
    }

    pub fn validate(&self) -> Result<(), SshError> {
        if self.argv.is_empty() {
            return Err(SshError::EmptyCommand);
        }
        if self.argv.iter().any(String::is_empty) {
            return Err(SshError::EmptyArgument);
        }
        if self.argv.iter().any(|arg| arg.contains('\0')) {
            return Err(SshError::EmptyArgument);
        }
        Ok(())
    }
}

pub fn validate_argv(argv: &[String]) -> Result<(), SshError> {
    ArgvCommand {
        argv: argv.to_vec(),
    }
    .validate()
}

/// Validate a path before passing it to a remote filesystem operation.
pub fn validate_safe_path(path: &str) -> Result<(), SshError> {
    if path.is_empty()
        || path.contains('\0')
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.as_bytes().get(1) == Some(&b':')
    {
        return Err(SshError::UnsafePath(path.into()));
    }
    for component in path.split(['/', '\\']) {
        if component.is_empty() || component == "." || component == ".." {
            return Err(SshError::UnsafePath(path.into()));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxBackend {
    None,
    Bubblewrap,
    Docker,
}

#[derive(Clone)]
pub struct SshConnectOptions {
    pub server: SshServer,
    root_worker: bool,
    credential: Credential,
    pub connect_timeout: Duration,
}

type LoadKey = Arc<dyn Fn() -> Result<keys::PrivateKey, SshClientError> + Send + Sync>;

#[derive(Clone)]
enum Credential {
    File(PathBuf),
    Managed(Vec<u8>, LoadKey),
    Password(String),
    Key(Arc<keys::PrivateKey>),
}

impl SshConnectOptions {
    pub fn for_worker(mut self) -> Self {
        self.root_worker = self.server.user == "root";
        self
    }

    pub fn with_default_timeout(server: SshServer, private_key_path: PathBuf) -> Self {
        Self {
            server,
            credential: Credential::File(private_key_path),
            root_worker: false,
            connect_timeout: Duration::from_secs(15),
        }
    }

    pub fn managed(server: SshServer, revision: Vec<u8>, load: LoadKey) -> Self {
        Self {
            server,
            credential: Credential::Managed(revision, load),
            root_worker: false,
            connect_timeout: Duration::from_secs(15),
        }
    }

    /// The encrypted key envelope selected for this handshake. Callers can
    /// compare it under a database write lock before disclosing a credential.
    pub fn managed_revision(&self) -> Option<&[u8]> {
        match &self.credential {
            Credential::Managed(revision, _) => Some(revision),
            _ => None,
        }
    }

    pub fn same_target(&self, other: &Self) -> bool {
        self.server == other.server
            && self.root_worker == other.root_worker
            && match (&self.credential, &other.credential) {
                (Credential::File(a), Credential::File(b)) => a == b,
                (Credential::Managed(a, _), Credential::Managed(b, _)) => a == b,
                _ => false,
            }
    }
}

#[derive(Debug, Error)]
pub enum SshClientError {
    #[error("invalid SSH server: {0}")]
    InvalidServer(#[from] SshError),
    #[error("could not load SSH private key: {0}")]
    Key(#[from] keys::Error),
    #[error("SSH connection failed: {0}")]
    Ssh(#[from] russh::Error),
    #[error("SSH connection timed out")]
    Timeout,
    #[error("SSH authentication failed")]
    Authentication,
    #[error("SSH server rejected the public key")]
    PublicKeyRejected,
    #[error("cannot decrypt SSH key")]
    Decryption,
    #[error("host-key fingerprint mismatch: expected {expected}, got {actual}")]
    FingerprintMismatch { expected: String, actual: String },
    #[error("node protocol failed: {0}")]
    Protocol(#[from] jewel_node::ProtocolError),
    #[error("remote node channel closed")]
    ChannelClosed,
    #[error("unexpected node response id")]
    ResponseMismatch,
    #[error("remote node exited with status {0}")]
    RemoteExit(u32),
}

struct ClientHandler {
    expected_fingerprint: String,
    observed_fingerprint: Arc<Mutex<Option<String>>>,
    forward: Forward,
}

// A session forwards to one local listener for a bounded time per channel.
#[derive(Clone, Copy)]
struct ForwardTarget {
    remote: u32,
    local: u16,
    lifetime: Duration,
}
type Forward = Arc<Mutex<Option<ForwardTarget>>>;

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let actual = server_public_key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        if let Ok(mut observed) = self.observed_fingerprint.lock() {
            *observed = Some(actual.clone());
        }
        Ok(normalize_fingerprint(&actual) == self.expected_fingerprint)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let forward = self.forward.lock().ok().and_then(|guard| *guard);
        if let Some(ForwardTarget {
            remote,
            local,
            lifetime,
        }) = forward
        {
            if connected_address == "127.0.0.1"
                && originator_address == "127.0.0.1"
                && connected_port == remote
            {
                reply.accept().await;
                tokio::spawn(async move {
                    if let Ok(mut stream) =
                        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, local)).await
                    {
                        let mut channel = channel.into_stream();
                        let _ = tokio::time::timeout(
                            lifetime,
                            tokio::io::copy_bidirectional(&mut channel, &mut stream),
                        )
                        .await;
                    }
                });
            }
        }
        Ok(())
    }
}

pub struct NodeSession {
    channel: Channel<client::Msg>,
    session: client::Handle<ClientHandler>,
    forward: Forward,
    diagnostic_only: bool,
}

/// Where a probe stopped, without any address, key or remote error text.
#[derive(Clone, Copy, Debug)]
pub enum ConnectStage {
    Connect,
    Handshake,
    /// Both scheduled connections reached TCP and lost the handshake before
    /// observing a key. Never set for login failures or host-key decisions.
    HandshakeInterruptedTwice,
    Login,
    NodeChannel,
}

impl NodeSession {
    pub async fn connect(options: SshConnectOptions) -> Result<Self, SshClientError> {
        Self::open(options, Transport::Short, &mut ConnectStage::Connect).await
    }

    /// Periodic checks may retry one lost handshake. The caller bounds the
    /// whole probe, including both attempts and the capability request.
    pub async fn connect_probe(
        options: SshConnectOptions,
        scheduled: bool,
    ) -> Result<Self, (ConnectStage, SshClientError)> {
        let mut stage = ConnectStage::Connect;
        Self::open(options, Transport::Probe { scheduled }, &mut stage)
            .await
            .map_err(|error| (stage, error))
    }

    /// A deployment can remain silent for longer than the handshake timeout.
    /// Keep the channel alive; the caller still bounds each RPC and the lease.
    pub async fn connect_deployment(options: SshConnectOptions) -> Result<Self, SshClientError> {
        tokio::time::timeout(
            options.connect_timeout,
            Self::open(options, Transport::Persistent, &mut ConnectStage::Connect),
        )
        .await
        .map_err(|_| SshClientError::Timeout)?
    }

    async fn open(
        options: SshConnectOptions,
        transport: Transport,
        stage: &mut ConnectStage,
    ) -> Result<Self, SshClientError> {
        let root_worker = options.root_worker;
        let probing = matches!(transport, Transport::Probe { .. });
        let (session, forward) = authenticate_at(options, transport, stage).await?;
        *stage = ConnectStage::NodeChannel;
        let channel = session.channel_open_session().await?;
        let command: &[u8] = if root_worker {
            b"~/.jewel/bin/jewel-node worker"
        } else {
            b"~/.jewel/bin/jewel-node"
        };
        channel.exec(true, command).await?;
        let mut node = Self {
            channel,
            session,
            forward,
            diagnostic_only: false,
        };
        if root_worker {
            // Old nodes silently ignore arguments. Require positive evidence on
            // every new channel, even if a previous probe passed before rollback.
            let reply = node
                .exchange(
                    RpcRequest {
                        id: 0,
                        method: "worker.identity".into(),
                        params: serde_json::json!({}),
                    },
                    Duration::from_secs(8),
                    None,
                    true,
                )
                .await?;
            node.diagnostic_only = match (reply.result, reply.error) {
                (Some(result), None) if result == serde_json::json!({"unprivileged":true}) => false,
                (Some(result), None) if result == serde_json::json!({"unprivileged":false}) => true,
                (None, Some(error)) if error.code == -32601 => true,
                _ => return Err(SshClientError::ResponseMismatch),
            };
            if node.diagnostic_only && !probing {
                return Err(SshClientError::ResponseMismatch);
            }
        }
        Ok(node)
    }

    pub fn diagnostic_only(&self) -> bool {
        self.diagnostic_only
    }
}

/// A dedicated SSH transport with no command or reverse-forward API. HTTP
/// requests share the authenticated transport but each gets its own channel.
pub struct LoopbackSession(client::Handle<ClientHandler>);

impl LoopbackSession {
    pub async fn connect(options: SshConnectOptions) -> Result<Self, SshClientError> {
        Ok(Self(authenticate(options, Transport::Persistent).await?.0))
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    pub async fn open(
        &self,
        port: u16,
    ) -> Result<
        impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        SshClientError,
    > {
        if port == 0 {
            return Err(SshClientError::InvalidServer(SshError::InvalidServer));
        }
        Ok(self
            .0
            .channel_open_direct_tcpip("127.0.0.1", port.into(), "127.0.0.1", 0)
            .await?
            .into_stream())
    }
}

// A forwarding-only OpenSSH peer can coalesce the last few bytes of a
// response (including channel EOF) until our delayed ACK arrives. On Linux
// request a prompt ACK when a burst runs dry, not on every bulk data read.
#[cfg(target_os = "linux")]
struct ForwardReader {
    reader: tokio::net::tcp::OwnedReadHalf,
    received: bool,
}

#[cfg(target_os = "linux")]
impl tokio::io::AsyncRead for ForwardReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let result = std::pin::Pin::new(&mut self.reader).poll_read(cx, buf);
        if result.is_ready() {
            self.received = true;
        } else if std::mem::take(&mut self.received) {
            // TCP_QUICKACK is transient and optional, including on Linux.
            let _ = self.reader.as_ref().set_quickack(true);
        }
        result
    }
}

async fn connect_transport(
    config: Arc<client::Config>,
    address: (&str, u16),
    handler: ClientHandler,
    stage: &mut ConnectStage,
) -> Result<client::Handle<ClientHandler>, russh::Error> {
    *stage = ConnectStage::Connect;
    let socket = tokio::net::TcpStream::connect(address).await?;
    *stage = ConnectStage::Handshake;
    if config.nodelay {
        let _ = socket.set_nodelay(true);
    }
    #[cfg(target_os = "linux")]
    if config.nodelay {
        let (reader, writer) = socket.into_split();
        let stream = tokio::io::join(
            ForwardReader {
                reader,
                received: false,
            },
            writer,
        );
        return client::connect_stream(config, stream, handler).await;
    }
    client::connect_stream(config, socket, handler).await
}

enum Transport {
    Short,
    Probe { scheduled: bool },
    Persistent,
    Installer,
}

fn transient_handshake(error: &russh::Error) -> bool {
    use std::io::ErrorKind;
    match error {
        russh::Error::Disconnect
        | russh::Error::HUP
        | russh::Error::ConnectionTimeout
        | russh::Error::InactivityTimeout => true,
        russh::Error::IO(e) => matches!(
            e.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::UnexpectedEof
                | ErrorKind::BrokenPipe
                | ErrorKind::TimedOut
        ),
        _ => false,
    }
}

async fn authenticate(
    options: SshConnectOptions,
    transport: Transport,
) -> Result<(client::Handle<ClientHandler>, Forward), SshClientError> {
    authenticate_at(options, transport, &mut ConnectStage::Connect).await
}

async fn authenticate_at(
    options: SshConnectOptions,
    transport: Transport,
    stage: &mut ConnectStage,
) -> Result<(client::Handle<ClientHandler>, Forward), SshClientError> {
    options.server.validate()?;
    let expected_fingerprint = normalize_fingerprint(&options.server.host_key_fingerprint);
    let forward = Arc::new(Mutex::new(None));
    let persistent = matches!(transport, Transport::Persistent | Transport::Installer);
    let mut preferred = russh::Preferred::DEFAULT;
    if matches!(transport, Transport::Installer) {
        // Only this connection carries the public executable. Negotiate
        // post-authentication compression without requiring a remote decoder.
        use russh::compression::{NONE, ZLIB_LEGACY};
        preferred.compression = std::borrow::Cow::Borrowed(&[ZLIB_LEGACY, NONE]);
    }
    let config = Arc::new(client::Config {
        preferred,
        inactivity_timeout: (!persistent).then_some(options.connect_timeout),
        keepalive_interval: persistent.then_some(Duration::from_secs(15)),
        // Multiple short HTTP exchanges share this SSH transport.
        nodelay: persistent,
        ..Default::default()
    });
    let address = (options.server.host.as_str(), options.server.port);
    let mut retry = matches!(transport, Transport::Probe { scheduled: true });
    let mut lost_handshake = false;
    let mut session = loop {
        let observed_fingerprint = Arc::new(Mutex::new(None));
        let handler = ClientHandler {
            forward: forward.clone(),
            expected_fingerprint: expected_fingerprint.clone(),
            observed_fingerprint: observed_fingerprint.clone(),
        };
        let result = tokio::time::timeout(
            options.connect_timeout,
            connect_transport(config.clone(), address, handler, stage),
        )
        .await;
        let (error, transient) = match result {
            Ok(Ok(session)) => break session,
            Ok(Err(error)) => {
                let transient = transient_handshake(&error);
                (SshClientError::Ssh(error), transient)
            }
            Err(_) => (SshClientError::Timeout, true),
        };
        // Never retry a host-key decision, authentication or remote command.
        let observed = observed_fingerprint
            .lock()
            .map_err(|_| SshClientError::Authentication)?
            .clone();
        if let Some(actual) = observed {
            if actual != expected_fingerprint {
                return Err(SshClientError::FingerprintMismatch {
                    expected: expected_fingerprint,
                    actual,
                });
            }
            return Err(error);
        }
        let interrupted = transient && matches!(*stage, ConnectStage::Handshake);
        if !retry || !transient {
            if lost_handshake && interrupted {
                *stage = ConnectStage::HandshakeInterruptedTwice;
            }
            return Err(error);
        }
        lost_handshake = interrupted;
        retry = false;
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    *stage = ConnectStage::Login;
    let user = options.server.user;
    match options.credential {
        Credential::Password(password) => {
            if !session
                .authenticate_password(user, password)
                .await?
                .success()
            {
                return Err(SshClientError::Authentication);
            }
        }
        other => {
            let key = match other {
                Credential::File(path) => Arc::new(keys::load_secret_key(path, None)?),
                Credential::Managed(_, load) => Arc::new(load()?),
                Credential::Key(key) => key,
                Credential::Password(_) => unreachable!(),
            };
            // Waiting for server-sig-algs can cost a second on older peers.
            // Managed Ed25519 keys never negotiate an RSA signature hash.
            let hash = if matches!(key.algorithm(), keys::Algorithm::Rsa { .. }) {
                session.best_supported_rsa_hash().await?.flatten()
            } else {
                None
            };
            let result = session
                .authenticate_publickey(user, keys::PrivateKeyWithHashAlg::new(key, hash))
                .await?;
            // An empty method list can mean the peer disconnected before
            // replying. Do not diagnose that as a rejected credential.
            if matches!(transport, Transport::Probe { .. })
                && matches!(&result, client::AuthResult::Failure { remaining_methods, partial_success: false } if remaining_methods.is_empty())
            {
                return Err(SshClientError::ChannelClosed);
            }
            check_public_key(result)?;
        }
    }
    Ok((session, forward))
}

fn check_public_key(result: client::AuthResult) -> Result<(), SshClientError> {
    // russh also reports Failure when the transport closes (empty methods).
    // Neither that nor acceptance of one factor proves a key was retired.
    match result {
        client::AuthResult::Success => Ok(()),
        client::AuthResult::Failure {
            partial_success: false,
            remaining_methods,
        } if remaining_methods.contains(&russh::MethodKind::PublicKey) => {
            Err(SshClientError::PublicKeyRejected)
        }
        _ => Err(SshClientError::Authentication),
    }
}

mod enrollment;
pub use enrollment::{host_identity, Enrollment, Login, NodeArch, NodeInstaller, WorkerChecks};

impl NodeSession {
    pub async fn forward_loopback(&mut self, local: u16) -> Result<u16, SshClientError> {
        self.forward_with_lifetime(local, Duration::from_secs(135))
            .await
    }

    pub async fn forward_git_chunks(&mut self, local: u16) -> Result<u16, SshClientError> {
        // A slow 512 KiB transfer can exceed the model gateway's timeout.
        self.forward_with_lifetime(local, Duration::from_secs(900))
            .await
    }

    async fn forward_with_lifetime(
        &mut self,
        local: u16,
        lifetime: Duration,
    ) -> Result<u16, SshClientError> {
        if local == 0
            || self
                .forward
                .lock()
                .map_err(|_| SshClientError::ChannelClosed)?
                .is_some()
        {
            return Err(SshClientError::ResponseMismatch);
        }
        let remote = tokio::time::timeout(
            Duration::from_secs(10),
            self.session.tcpip_forward("127.0.0.1", 0),
        )
        .await
        .map_err(|_| SshClientError::Timeout)??;
        if !(1..=65535).contains(&remote) {
            return Err(SshClientError::ResponseMismatch);
        }
        *self
            .forward
            .lock()
            .map_err(|_| SshClientError::ChannelClosed)? = Some(ForwardTarget {
            remote,
            local,
            lifetime,
        });
        Ok(remote as u16)
    }

    pub async fn request(
        &mut self,
        request: RpcRequest<Value>,
    ) -> Result<RpcResponse<Value>, SshClientError> {
        self.request_paced(request, Duration::from_secs(30), None)
            .await
    }

    /// Bound the entire exchange, including channel backpressure. After a timeout
    /// the caller must reconnect before retrying an idempotent operation.
    pub async fn request_paced(
        &mut self,
        request: RpcRequest<Value>,
        deadline: Duration,
        bytes_per_second: Option<std::num::NonZeroU32>,
    ) -> Result<RpcResponse<Value>, SshClientError> {
        self.exchange(request, deadline, bytes_per_second, false)
            .await
    }

    /// Require a single, unambiguous successful result object.
    pub async fn request_object(
        &mut self,
        request: RpcRequest<Value>,
        deadline: Duration,
    ) -> Result<Value, SshClientError> {
        self.exchange(request, deadline, None, true)
            .await?
            .result
            .ok_or(SshClientError::ResponseMismatch)
    }

    async fn exchange(
        &mut self,
        request: RpcRequest<Value>,
        deadline: Duration,
        bytes_per_second: Option<std::num::NonZeroU32>,
        strict: bool,
    ) -> Result<RpcResponse<Value>, SshClientError> {
        if self.diagnostic_only && !matches!(request.method.as_str(), "node.info" | "node.health") {
            return Err(SshClientError::ResponseMismatch);
        }
        let line = Bytes::from(encode_line(&request)?);
        let exchange = async {
            if let Some(rate) = bytes_per_second {
                let rate = rate.get() as usize;
                let step = (rate / 20).clamp(1, 32768);
                for start in (0..line.len()).step_by(step) {
                    let end = (start + step).min(line.len());
                    let elapsed = Duration::from_secs_f64((end - start) as f64 / rate as f64);
                    tokio::time::sleep(elapsed).await;
                    self.channel.data_bytes(line.slice(start..end)).await?;
                }
            } else {
                self.channel.data_bytes(line).await?;
            }
            let budgeted = request.method == "sandbox.open"
                && request.params.get("workspace_limit_bytes").is_some();
            let reply = self
                .read_response(strict || budgeted || request.method == "docker.stats")
                .await?;
            if reply.id != request.id {
                return Err(SshClientError::ResponseMismatch);
            }
            Ok(reply)
        };
        tokio::time::timeout(deadline, exchange)
            .await
            .map_err(|_| SshClientError::Timeout)?
    }

    async fn read_response(&mut self, strict: bool) -> Result<RpcResponse<Value>, SshClientError> {
        let mut buffer = Vec::new();
        loop {
            let message = self
                .channel
                .wait()
                .await
                .ok_or(SshClientError::ChannelClosed)?;
            match message {
                ChannelMsg::Data { data } => {
                    if buffer.len() + data.len() > 8 * 1024 * 1024 {
                        return Err(SshClientError::ResponseMismatch);
                    }
                    let previous = buffer.len();
                    buffer.extend_from_slice(data.as_ref());
                    if let Some(newline) = buffer[previous..]
                        .iter()
                        .position(|byte| *byte == b'\n')
                        .map(|i| previous + i)
                    {
                        if strict {
                            if newline + 1 != buffer.len() {
                                return Err(SshClientError::ResponseMismatch);
                            }
                            return object_reply(&buffer[..newline]);
                        }
                        let line = String::from_utf8_lossy(&buffer[..newline]);
                        return decode_line(&line).map_err(SshClientError::Protocol);
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    return Err(SshClientError::RemoteExit(exit_status));
                }
                // OpenSSH can send EOF before the process exit status. In
                // particular we need 127 to distinguish a new host from an
                // interrupted RPC. The enclosing request bounds this wait.
                ChannelMsg::Eof => continue,
                ChannelMsg::Close | ChannelMsg::Failure => {
                    return Err(SshClientError::ChannelClosed)
                }
                _ => {}
            }
        }
    }

    pub async fn stop_forwarding(&self) {
        let forward = self.forward.lock().ok().and_then(|mut guard| guard.take());
        if let Some(ForwardTarget { remote: port, .. }) = forward {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                self.session.cancel_tcpip_forward("127.0.0.1", port),
            )
            .await;
        }
    }

    pub async fn close(&self) -> Result<(), SshClientError> {
        self.stop_forwarding().await;
        self.channel.close().await.map_err(SshClientError::Ssh)
    }
}

// Capabilities, pull receipts and retained measurements must be unambiguous.
// Reject ambiguous fields before converting the object to serde_json::Value.
fn object_reply(bytes: &[u8]) -> Result<RpcResponse<Value>, SshClientError> {
    use serde::de::{MapAccess, Visitor};
    struct Fields;
    impl<'de> Visitor<'de> for Fields {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("node result object")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
            let mut fields = serde_json::Map::new();
            while let Some((key, value)) = map.next_entry()? {
                if fields.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate node result field"));
                }
            }
            Ok(Value::Object(fields))
        }
    }
    fn result<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
        d.deserialize_map(Fields)
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Success {
        id: u64,
        #[serde(deserialize_with = "result")]
        result: Value,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Failure {
        id: u64,
        error: jewel_node::RpcError,
    }
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(SshClientError::ResponseMismatch);
    }
    if let Ok(reply) = serde_json::from_slice::<Success>(bytes) {
        return Ok(RpcResponse {
            id: reply.id,
            result: Some(reply.result),
            error: None,
        });
    }
    // Keep a standalone storage error distinguishable from a bad receipt.
    // request_object still rejects every failure because it requires a result.
    let reply: Failure =
        serde_json::from_slice(bytes).map_err(|_| SshClientError::ResponseMismatch)?;
    Ok(RpcResponse {
        id: reply.id,
        result: None,
        error: Some(reply.error),
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SandboxCapabilities {
    pub bubblewrap: bool,
    pub docker: bool,
}

pub fn select_sandbox(
    preferred: Option<SandboxBackend>,
    caps: SandboxCapabilities,
) -> SandboxBackend {
    match preferred {
        Some(SandboxBackend::Bubblewrap) if caps.bubblewrap => SandboxBackend::Bubblewrap,
        Some(SandboxBackend::Docker) if caps.docker => SandboxBackend::Docker,
        Some(SandboxBackend::None) => SandboxBackend::None,
        _ if caps.bubblewrap => SandboxBackend::Bubblewrap,
        _ if caps.docker => SandboxBackend::Docker,
        _ => SandboxBackend::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_receipt_is_unambiguous_and_preserves_storage_failure() {
        for bad in [
            br#"{"id":0,"result":{"workspace_limit_bytes":1,"workspace_limit_\u0062ytes":2}}"#
                .as_slice(),
            br#"{"id":2,"result":{"cpu":0,"\u0063pu":1}}"#,
            br#"{"id":0,"result":{},"error":{"code":-32011,"message":"full"}}"#,
            br#"{"id":0,"result":{},"result":{}}"#,
            br#"{"id":0,"result":null}"#,
            br#"{"id":0,"error":null}"#,
        ] {
            assert!(object_reply(bad).is_err());
        }
        let error = object_reply(br#"{"id":0,"error":{"code":-32011,"message":"full"}}"#).unwrap();
        assert!(error.result.is_none());
        assert_eq!(error.error.unwrap().code, jewel_node::STORAGE_FULL);
        let ok = object_reply(br#"{"id":0,"result":{"workspace_limit_bytes":1048576}}"#).unwrap();
        assert_eq!(ok.result.unwrap()["workspace_limit_bytes"], 1048576);
    }
    #[test]
    fn retirement_requires_an_explicit_key_rejection() {
        use russh::MethodKind::{Password, PublicKey};
        let failure =
            |methods: &[russh::MethodKind], partial_success| client::AuthResult::Failure {
                remaining_methods: methods.into(),
                partial_success,
            };
        for result in [
            failure(&[], false),
            failure(&[Password], false),
            failure(&[PublicKey], true),
        ] {
            assert!(matches!(
                check_public_key(result),
                Err(SshClientError::Authentication)
            ));
        }
        assert!(matches!(
            check_public_key(failure(&[Password, PublicKey], false)),
            Err(SshClientError::PublicKeyRejected)
        ));
    }
    #[test]
    fn fingerprint_must_match() {
        let server = SshServer {
            id: "a".into(),
            host: "host".into(),
            port: 22,
            user: "u".into(),
            host_key_fingerprint: "SHA256:ABC".into(),
        };
        assert!(server.confirm_host_key(" sha256:ABC ").is_ok());
        assert!(server.confirm_host_key("SHA256:abc").is_err());
        assert!(server.confirm_host_key("SHA256:def").is_err());
    }
    #[test]
    fn paths_are_confined_to_relative_paths() {
        assert!(validate_safe_path("releases/app.tar").is_ok());
        assert!(validate_safe_path("../etc/passwd").is_err());
        assert!(validate_safe_path("C:\\temp").is_err());
    }
    #[test]
    fn argv_and_backend_are_deterministic() {
        assert!(ArgvCommand::new(["echo", "hello world"]).is_ok());
        assert!(ArgvCommand::new(["echo", ""]).is_err());
        assert_eq!(
            select_sandbox(
                None,
                SandboxCapabilities {
                    bubblewrap: true,
                    docker: true
                }
            ),
            SandboxBackend::Bubblewrap
        );
    }
}
