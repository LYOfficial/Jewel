// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use sha2::{Digest, Sha256};

const DEADLINE: Duration = Duration::from_secs(15);
const INSTALL: &[u8] = include_bytes!("install-node.sh");
const INSPECTION_LIMIT: usize = 128;
const CHECKED_DIGEST_LIMIT: usize = 176;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeArch {
    X86_64,
    Aarch64,
}

impl NodeArch {
    fn from_uname(output: &[u8]) -> Result<Self, SshClientError> {
        match output {
            b"Linux\nx86_64\n" | b"Linux\namd64\n" => Ok(Self::X86_64),
            b"Linux\naarch64\n" | b"Linux\narm64\n" => Ok(Self::Aarch64),
            _ => Err(SshClientError::RemoteExit(74)),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
}

/// Keep the authenticated transport from the platform check through installation.
pub struct NodeInstaller {
    session: client::Handle<ClientHandler>,
    arch: NodeArch,
}

async fn inspect(
    session: &client::Handle<ClientHandler>,
    command: &'static [u8],
) -> Result<Vec<u8>, SshClientError> {
    inspect_bounded::<INSPECTION_LIMIT>(session, command).await
}

async fn inspect_bounded<const LIMIT: usize>(
    session: &client::Handle<ClientHandler>,
    command: &'static [u8],
) -> Result<Vec<u8>, SshClientError> {
    let mut channel = session.channel_open_session().await?;
    channel.exec(true, command).await?;
    channel.eof().await?;
    let mut reply = BoundedInspection::<LIMIT>::default();
    while let Some(message) = channel.wait().await {
        if reply.accept(message)? {
            return Ok(reply.output);
        }
    }
    Err(SshClientError::ChannelClosed)
}

type Inspection = BoundedInspection<INSPECTION_LIMIT>;

// SSH exit-status reports process termination, not the end of stdout. OpenSSH
// may still have pipe data to forward after reaping a short-lived command.
#[derive(Default)]
struct BoundedInspection<const LIMIT: usize> {
    output: Vec<u8>,
    exited: bool,
    eof: bool,
}

impl<const LIMIT: usize> BoundedInspection<LIMIT> {
    fn accept(&mut self, message: ChannelMsg) -> Result<bool, SshClientError> {
        match message {
            ChannelMsg::Data { data } => {
                if self.eof || data.len() > LIMIT - self.output.len() {
                    return Err(SshClientError::ResponseMismatch);
                }
                self.output.extend_from_slice(&data);
            }
            ChannelMsg::ExitStatus { exit_status: 0 } => self.exited = true,
            ChannelMsg::ExitStatus { exit_status } => {
                return Err(SshClientError::RemoteExit(exit_status))
            }
            ChannelMsg::Eof => self.eof = true,
            ChannelMsg::Close if self.exited => self.eof = true,
            ChannelMsg::Failure | ChannelMsg::Close => return Err(SshClientError::ChannelClosed),
            _ => {}
        }
        Ok(self.exited && self.eof)
    }
}

/// Advisory checks for installed workers, including older nodes. Keep the SSH
/// reply a fixed alphabet: never persist shell output, package lists or UIDs.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct WorkerChecks {
    root: bool,
    bwrap: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(nullable = false))]
    bwrap_size: Option<bool>,
    prlimit: bool,
    git: bool,
    python: PythonCheck,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(nullable = false))]
    release: Option<WorkerRelease>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
enum WorkerRelease {
    #[serde(rename = "ubuntu_22_04")]
    Ubuntu2204,
    #[serde(rename = "ubuntu_24_04")]
    Ubuntu2404,
    #[serde(rename = "debian_12")]
    Debian12,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
enum PythonCheck {
    Unavailable,
    Outdated,
    Failed,
    Ready,
}

impl WorkerChecks {
    fn parse(reply: &[u8]) -> Option<Self> {
        let [root, bwrap, prlimit, git, python, ref release @ .., b'\n'] = *reply else {
            return None;
        };
        let flag = |byte| match byte {
            b'0' => Some(false),
            b'1' => Some(true),
            _ => None,
        };
        // 1 means executable but the option check was unavailable.
        let bwrap_size = match bwrap {
            b'0' | b'1' => None,
            b'2' => Some(false),
            b'3' => Some(true),
            _ => return None,
        };
        Some(Self {
            root: flag(root)?,
            bwrap: bwrap != b'0',
            bwrap_size,
            prlimit: flag(prlimit)?,
            git: flag(git)?,
            python: match python {
                b'0' => PythonCheck::Unavailable,
                b'1' => PythonCheck::Outdated,
                b'2' => PythonCheck::Failed,
                b'3' => PythonCheck::Ready,
                _ => return None,
            },
            release: match release {
                [] | [b'0'] => None, // Original five flags or unverified release.
                [b'1'] => Some(WorkerRelease::Ubuntu2204),
                [b'2'] => Some(WorkerRelease::Ubuntu2404),
                [b'3'] => Some(WorkerRelease::Debian12),
                _ => return None,
            },
        })
    }
}

impl NodeSession {
    /// Run on a separate channel over the same pinned connection. Check the
    /// system paths used by the sandbox, independent of the login shell PATH.
    pub async fn worker_checks(&self) -> Option<WorkerChecks> {
        const CHECK: &[u8] = include_bytes!("worker-checks.sh");
        WorkerChecks::parse(&inspect(&self.session, CHECK).await.ok()?)
    }
}

const BLOCK: usize = 256 * 1024;

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

// A receiver can offer at most one prefix before ready. Its digest is a hint:
// only the controller's own bytes determine which part can be skipped.
fn resume_offset(line: &[u8], binary: &[u8]) -> Option<usize> {
    let (decimal, hash) = std::str::from_utf8(line)
        .ok()?
        .strip_prefix("resume ")?
        .strip_suffix('\n')?
        .split_once(' ')?;
    let offset = decimal.parse::<usize>().ok()?;
    if offset == 0
        || offset >= binary.len()
        || !offset.is_multiple_of(BLOCK)
        || offset.to_string() != decimal
        || !valid_sha256(hash)
    {
        return None;
    }
    Some(if hex::encode(Sha256::digest(&binary[..offset])) == hash {
        offset
    } else {
        0
    })
}

// Unlike admission, a read-only check sends no size to the worker. Even a
// matching prefix is unusable if the unrounded file already reaches EOF.
fn parse_checked_digest(reply: &[u8], binary: &[u8]) -> Option<(String, Option<usize>)> {
    let (installed, rest) = std::str::from_utf8(reply)
        .ok()?
        .split_once("  jewel-node\n")?;
    if !valid_sha256(installed) {
        return None;
    }
    if rest.is_empty() {
        return Some((installed.to_owned(), None));
    }
    let (offer, raw) = rest.strip_suffix('\n')?.rsplit_once(' ')?;
    let bytes = raw.parse::<usize>().ok()?;
    if raw != bytes.to_string() || !(BLOCK..64 * 1024 * 1024).contains(&bytes) {
        return None;
    }
    let offset = bytes / BLOCK * BLOCK;
    let hash = offer.strip_prefix(&format!("resume {offset} "))?;
    if !valid_sha256(hash) {
        return None;
    }
    let matched = if bytes < binary.len() {
        resume_offset(format!("{offer}\n").as_bytes(), binary).filter(|&n| n > 0)
    } else {
        None
    };
    Some((installed.to_owned(), matched))
}

async fn admission_line(reader: &mut russh::ChannelReadHalf) -> Result<Vec<u8>, SshClientError> {
    let mut line = Vec::new();
    let mut eof = false;
    while let Some(message) = reader.wait().await {
        match message {
            // OpenSSH can send EOF before the command's refusal status.
            ChannelMsg::Eof => eof = true,
            ChannelMsg::Data { data } => {
                if eof || data.len() > 96 - line.len() {
                    return Err(SshClientError::ResponseMismatch);
                }
                line.extend_from_slice(&data);
                if line.contains(&b'\n') {
                    return Ok(line);
                }
            }
            ChannelMsg::ExitStatus { exit_status } if exit_status != 0 => {
                return Err(SshClientError::RemoteExit(exit_status));
            }
            ChannelMsg::Failure | ChannelMsg::Close | ChannelMsg::ExitStatus { .. } => break,
            _ => {}
        }
    }
    Err(SshClientError::ChannelClosed)
}

impl NodeInstaller {
    pub async fn connect(options: SshConnectOptions) -> Result<Self, SshClientError> {
        tokio::time::timeout(DEADLINE, async {
            // A slow upload can block a single transport flush longer than
            // the handshake timeout. Keep this session alive like a deployment;
            // inspection and installation still have independent hard deadlines.
            let (session, _) = authenticate(options, Transport::Installer).await?;
            let output = inspect(&session, b"uname -s && uname -m").await?;
            let arch = NodeArch::from_uname(&output)?;
            Ok(Self { session, arch })
        })
        .await
        .map_err(|_| SshClientError::Timeout)?
    }

    pub fn arch(&self) -> NodeArch {
        self.arch
    }

    /// The SSH login, target, package list and worker identity cannot be
    /// overridden by the HTTP caller. Never relay the remote shell's output.
    pub async fn prepare_worker(self) -> Result<(), SshClientError> {
        let reply = tokio::time::timeout(
            Duration::from_secs(260),
            inspect(&self.session, include_bytes!("prepare-worker.sh")),
        )
        .await
        .map_err(|_| SshClientError::Timeout)??;
        if reply == b"ready\n" {
            Ok(())
        } else {
            Err(SshClientError::ResponseMismatch)
        }
    }

    pub async fn installed_digest(&self) -> Result<String, SshClientError> {
        const CHECK: &[u8] = br#"set -eu
cd "$HOME"
test ! -L .jewel && test ! -L .jewel/bin || exit 75
if test ! -e .jewel || { test -d .jewel && test -x .jewel && test ! -e .jewel/bin; }; then exit 127; fi
cd .jewel/bin || exit 75
if test -x . && test ! -e jewel-node && test ! -L jewel-node; then exit 127; fi
test ! -L jewel-node && test -f jewel-node && test -x jewel-node || exit 75
test "$(stat -c %s jewel-node)" -le 67108864 || exit 75
sha256sum jewel-node"#;
        let output = tokio::time::timeout(DEADLINE, inspect(&self.session, CHECK))
            .await
            .map_err(|_| SshClientError::Timeout)??;
        std::str::from_utf8(&output)
            .ok()
            .and_then(|text| text.strip_suffix("  jewel-node\n"))
            .filter(|digest| valid_sha256(digest))
            .map(str::to_owned)
            .ok_or(SshClientError::ResponseMismatch)
    }

    /// Explicit update checks only. Installation negotiates its own prefix
    /// under the receiver's lock, independent of this read-only observation.
    pub async fn checked_digest(
        &self,
        binary: &[u8],
    ) -> Result<(String, Option<usize>), SshClientError> {
        const CHECK: &[u8] = include_bytes!("check-node-prefix.sh");
        let output = tokio::time::timeout(
            DEADLINE,
            inspect_bounded::<CHECKED_DIGEST_LIMIT>(&self.session, CHECK),
        )
        .await
        .map_err(|_| SshClientError::Timeout)??;
        parse_checked_digest(&output, binary).ok_or(SshClientError::ResponseMismatch)
    }

    /// An absent expected digest means create-only. Updates compare under a
    /// directory lock held through rollback; an open stdio session keeps its inode.
    pub async fn install(
        self,
        digest: &str,
        binary: Vec<u8>,
        expected: Option<&str>,
    ) -> Result<(), SshClientError> {
        self.install_with_progress(digest, binary, expected, |_| {})
            .await
    }

    /// Update from the worker's fixed, pre-positioned file. The header and
    /// EOF are the entire request; never negotiate or fall back to an upload.
    pub async fn install_offline(
        self,
        digest: &str,
        size: usize,
        expected: &str,
    ) -> Result<(), SshClientError> {
        const UPDATED: &[u8] = b"offline-updated\n";
        if !valid_sha256(digest)
            || !valid_sha256(expected)
            || expected == digest
            || !(1..=64 * 1024 * 1024).contains(&size)
        {
            return Err(SshClientError::ResponseMismatch);
        }
        tokio::time::timeout(Duration::from_secs(90), async {
            let mut channel = self.session.channel_open_session().await?;
            channel.exec(true, INSTALL).await?;
            channel
                .data_bytes(Bytes::from(format!(
                    "{digest}\noffline-v1:{expected}\n{size}\n"
                )))
                .await?;
            channel.eof().await?;
            let mut reply = BoundedInspection::<{ UPDATED.len() }>::default();
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::ExitSignal { .. } => return Err(SshClientError::ChannelClosed),
                    ChannelMsg::ExitStatus { exit_status: 0 } if reply.exited => {
                        return Err(SshClientError::ResponseMismatch)
                    }
                    _ => {}
                }
                if reply.accept(message)? {
                    return (reply.output == UPDATED)
                        .then_some(())
                        .ok_or(SshClientError::ResponseMismatch);
                }
            }
            Err(SshClientError::ChannelClosed)
        })
        .await
        .map_err(|_| SshClientError::Timeout)?
    }

    /// Only complete intermediate blocks are acknowledged. The last block
    /// requires a successful digest, health check and publication as well.
    pub async fn install_with_progress(
        self,
        digest: &str,
        binary: Vec<u8>,
        expected: Option<&str>,
        mut progress: impl FnMut(usize),
    ) -> Result<(), SshClientError> {
        self.install_with_receipts(digest, binary, expected, |_, received| progress(received))
            .await
    }

    /// Report (verified prefix, cumulative confirmed bytes) only after ready.
    /// A failed transfer does not guarantee that the worker kept those bytes.
    pub async fn install_with_receipts(
        self,
        digest: &str,
        binary: Vec<u8>,
        expected: Option<&str>,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<(), SshClientError> {
        if !valid_sha256(digest)
            || expected.is_some_and(|s| !valid_sha256(s) || s == digest)
            || !(1..=64 * 1024 * 1024).contains(&binary.len())
        {
            return Err(SshClientError::ResponseMismatch);
        }
        tokio::time::timeout(Duration::from_secs(1260), async {
            let channel = self.session.channel_open_session().await?;
            channel.exec(true, INSTALL).await?;
            let (mut reader, writer) = channel.split();
            let previous = expected
                .map(|s| format!("resume-v1:{s}"))
                .unwrap_or_default();
            writer
                .data_bytes(Bytes::from(format!(
                    "{digest}\n{previous}\n{}\n",
                    binary.len()
                )))
                .await?;
            // Do not send the binary until the directory lock and capacity check
            // succeed. Otherwise a closed upload channel can hide a remote refusal.
            let offset = tokio::time::timeout(DEADLINE, async {
                let first = admission_line(&mut reader).await?;
                if first == b"ready\n" {
                    return Ok(0);
                }
                let offset = expected
                    .and_then(|_| resume_offset(&first, &binary))
                    .ok_or(SshClientError::ResponseMismatch)?;
                writer
                    .data_bytes(Bytes::from(format!("{offset}\n")))
                    .await?;
                if admission_line(&mut reader).await? != b"ready\n" {
                    return Err(SshClientError::ResponseMismatch);
                }
                Ok(offset)
            })
            .await
            .map_err(|_| SshClientError::Timeout)??;
            if offset > 0 {
                progress(offset, offset);
            }
            // Keep at most two blocks ahead of the receiver. A slow TCP flush
            // must not strand megabytes ahead of a remote timeout or refusal.
            let total = binary.len();
            let mut remaining = Bytes::from(binary).slice(offset..);
            let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(2);
            let send = async {
                let mut sent = 0;
                while !remaining.is_empty() {
                    if sent >= 2 * BLOCK {
                        rx.recv().await.ok_or(SshClientError::ChannelClosed)?;
                    }
                    let block = remaining.split_to(remaining.len().min(BLOCK));
                    sent += block.len();
                    writer.data_bytes(block).await?;
                }
                writer.eof().await?;
                Ok::<(), SshClientError>(())
            };
            let receive = async {
                let mut received = offset;
                let mut complete = Inspection::default();
                // Allow for the final read, startup checks and possible rollback.
                let next = || tokio::time::Instant::now() + Duration::from_secs(240);
                let mut deadline = next();
                while let Some(msg) = tokio::time::timeout_at(deadline, reader.wait())
                    .await
                    .map_err(|_| SshClientError::Timeout)?
                {
                    match msg {
                        ChannelMsg::Data { data } if !complete.eof => {
                            for byte in data {
                                received += BLOCK;
                                if byte != b'.' || received >= total {
                                    return Err(SshClientError::ResponseMismatch);
                                }
                                progress(offset, received);
                                deadline = next();
                                if total - received > BLOCK {
                                    tx.try_send(())
                                        .map_err(|_| SshClientError::ResponseMismatch)?;
                                }
                            }
                        }
                        other => {
                            if complete.accept(other)? {
                                return (total - received <= BLOCK)
                                    .then_some(())
                                    .ok_or(SshClientError::ResponseMismatch);
                            }
                        }
                    }
                }
                Err(SshClientError::ChannelClosed)
            };
            tokio::try_join!(send, receive)?;
            Ok(())
        })
        .await
        .map_err(|_| SshClientError::Timeout)?
    }
}

async fn exit_status(channel: &mut russh::ChannelReadHalf) -> Result<(), SshClientError> {
    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::ExitStatus { exit_status: 0 } => return Ok(()),
            ChannelMsg::ExitStatus { exit_status } => {
                return Err(SshClientError::RemoteExit(exit_status))
            }
            ChannelMsg::Failure | ChannelMsg::Close => break,
            _ => {}
        }
    }
    Err(SshClientError::ChannelClosed)
}

// Reject the key at key exchange: this connection never authenticates.
pub async fn host_identity(host: &str, port: u16) -> Result<String, SshClientError> {
    let observed = Arc::new(Mutex::new(None));
    let handler = ClientHandler {
        expected_fingerprint: String::new(),
        observed_fingerprint: observed.clone(),
        forward: Default::default(),
    };
    let result = tokio::time::timeout(
        DEADLINE,
        client::connect(Default::default(), (host, port), handler),
    )
    .await
    .map_err(|_| SshClientError::Timeout)?;
    let fingerprint = observed.lock().ok().and_then(|g| g.clone());
    fingerprint.ok_or_else(|| {
        result
            .err()
            .map(SshClientError::Ssh)
            .unwrap_or(SshClientError::ChannelClosed)
    })
}

pub enum Login {
    Password(String),
    PrivateKey(Arc<keys::PrivateKey>),
}

pub struct Enrollment {
    session: client::Handle<ClientHandler>,
    line: String,
}

pub struct AuthorizedKeyEdit {
    session: Enrollment,
    old_line: String,
    retire: bool,
}

impl AuthorizedKeyEdit {
    pub async fn apply(self) -> Result<(), SshClientError> {
        self.session
            .run(if self.retire { "retire" } else { "stage" }, &self.old_line)
            .await
    }
}

impl Enrollment {
    fn line(id: &str, dedicated: &keys::PrivateKey) -> Result<String, SshClientError> {
        if id.is_empty()
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || dedicated.algorithm() != keys::Algorithm::Ed25519
            || !dedicated.comment().is_empty()
        {
            return Err(SshError::InvalidServer.into());
        }
        let public = dedicated
            .public_key()
            .to_openssh()
            .map_err(|_| SshClientError::Authentication)?;
        Ok(format!(
            "no-agent-forwarding,no-X11-forwarding,no-pty {} jewel-{id}",
            public.trim()
        ))
    }

    pub async fn connect(
        server: SshServer,
        login: Login,
        dedicated: &keys::PrivateKey,
    ) -> Result<Self, SshClientError> {
        let credential = match login {
            Login::Password(password) => Credential::Password(password),
            Login::PrivateKey(key) => Credential::Key(key),
        };
        let line = Self::line(&server.id, dedicated)?;
        let options = SshConnectOptions {
            server,
            root_worker: false,
            credential,
            connect_timeout: DEADLINE,
        };
        // Keep the bootstrap connection available for undo while a separate
        // login verifies the new key. Each edit still has its own deadline.
        let (session, _) =
            tokio::time::timeout(DEADLINE, authenticate(options, Transport::Persistent))
                .await
                .map_err(|_| SshClientError::Timeout)??;
        Ok(Self { session, line })
    }

    pub async fn install(&self) -> Result<(), SshClientError> {
        self.run("install", "").await
    }

    pub async fn undo(&self) -> Result<(), SshClientError> {
        self.run("undo", "").await
    }

    /// Always authenticate anew. Stage via the old credential; retire only
    /// via the independently authenticated replacement.
    pub async fn prepare_rotation(
        server: SshServer,
        previous: Arc<keys::PrivateKey>,
        next: Arc<keys::PrivateKey>,
        retire: bool,
    ) -> Result<AuthorizedKeyEdit, SshClientError> {
        let old_line = Self::line(&server.id, &previous)?;
        let login = Login::PrivateKey(if retire { next.clone() } else { previous });
        let session = Self::connect(server, login, &next).await?;
        Ok(AuthorizedKeyEdit {
            session,
            old_line,
            retire,
        })
    }

    async fn run(&self, action: &str, previous: &str) -> Result<(), SshClientError> {
        const COMMAND: &[u8] = include_bytes!("authorized-keys.sh");
        tokio::time::timeout(DEADLINE, async {
            let channel = self.session.channel_open_session().await?;
            channel.exec(true, COMMAND).await?;
            channel
                .data_bytes(Bytes::from(format!(
                    "{action}\n{}\n{previous}\n",
                    self.line
                )))
                .await?;
            channel.eof().await?;
            exit_status(&mut channel.split().0).await
        })
        .await
        .map_err(|_| SshClientError::Timeout)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_checks_local_prefix_and_never_skips_the_final_block() {
        let binary = vec![7; 2 * BLOCK + 1];
        let hash = hex::encode(Sha256::digest(&binary[..BLOCK]));
        let check = |line: &str| resume_offset(line.as_bytes(), &binary);
        assert_eq!(check(&format!("resume {BLOCK} {hash}\n")), Some(BLOCK));
        let full = hex::encode(Sha256::digest(&binary[..2 * BLOCK]));
        let offer = format!("resume {} {full}\n", 2 * BLOCK);
        assert_eq!(check(&offer), Some(2 * BLOCK));
        assert_eq!(resume_offset(offer.as_bytes(), &binary[..2 * BLOCK]), None);
        assert_eq!(check(&format!("resume {BLOCK} {full}\n")), Some(0));
        for offset in [
            "0",
            "1",
            "0262144",
            "+262144",
            "262145",
            "786432",
            "18446744073709551616",
        ] {
            assert_eq!(check(&format!("resume {offset} {hash}\n")), None);
        }
        for bad in ["", " ", "\nready", "\r", "\nresume", "\0"] {
            assert_eq!(check(&format!("resume {BLOCK} {hash}{bad}")), None);
        }
        assert_eq!(
            check(&format!("resume {BLOCK} {}\n", hash.to_uppercase())),
            None
        );
        assert_eq!(check(&format!("ready {BLOCK} {hash}\n")), None);
    }

    #[test]
    fn checked_digest_only_reports_matching_whole_blocks_of_a_partial_file() {
        let binary = vec![7; 2 * BLOCK + 1];
        let installed = "a".repeat(64);
        let first = format!("{installed}  jewel-node\n");
        let hash = hex::encode(Sha256::digest(&binary[..BLOCK]));
        let two = hex::encode(Sha256::digest(&binary[..2 * BLOCK]));
        let check = |line: &str, size| {
            let reply = format!("{first}{line}");
            let (digest, offset) = parse_checked_digest(reply.as_bytes(), &binary[..size]).unwrap();
            assert_eq!(digest, installed);
            offset
        };
        assert_eq!(check("", binary.len()), None);
        let tail = format!("resume {BLOCK} {hash} 262161\n");
        assert_eq!(check(&tail, BLOCK + 18), Some(BLOCK));
        assert_eq!(check(&tail, BLOCK + 17), None);
        assert_eq!(check(&tail, BLOCK + 1), None);
        assert_eq!(check(&tail, BLOCK - 1), None);
        let exact = format!("resume 524288 {two} 524288\n");
        assert_eq!(check(&exact, binary.len()), Some(2 * BLOCK));
        assert_eq!(check(&exact, 2 * BLOCK), None);
        assert_eq!(
            check(&format!("resume {BLOCK} {two} 262144\n"), binary.len()),
            None
        );
    }

    #[test]
    fn checked_digest_rejects_malformed_or_extra_data_even_for_inapplicable_offers() {
        let hash = "a".repeat(64);
        let first = format!("{hash}  jewel-node\n");
        let line = format!("resume {BLOCK} {hash} 262161\n");
        for invalid in [
            String::new(),
            first.to_uppercase(),
            first.replace("  ", " "),
            first.replace('\n', "\r\n"),
            first.trim_end().to_owned(),
            format!("{first}\n"),
            format!("{first}{line}{line}"),
            format!("{first}{line}extra"),
            format!("{first}resume {BLOCK} {hash}\n"),
            format!("{first}resume {BLOCK} {hash} 262161"),
            format!("{first}resume {BLOCK} {} 262161\n", hash.to_uppercase()),
            format!("{first}resume {BLOCK} {hash} 262161\r\n"),
            format!("{first}resume {BLOCK} {hash}  262161\n"),
            format!("{first}resume 0 {hash} 1\n"),
            format!("{first}resume 262145 {hash} 262161\n"),
            format!("{first}resume 0262144 {hash} 262161\n"),
            format!("{first}resume +262144 {hash} 262161\n"),
        ] {
            assert!(parse_checked_digest(invalid.as_bytes(), &[]).is_none());
        }
        for raw in [
            "",
            "0",
            "0262161",
            "+262161",
            "262143",
            "524288",
            "18446744073709551616",
        ] {
            let reply = format!("{first}resume {BLOCK} {hash} {raw}\n");
            assert!(parse_checked_digest(reply.as_bytes(), &[]).is_none());
        }
        let mut invalid = format!("{first}{line}").into_bytes();
        invalid[0] = 0xff;
        assert!(parse_checked_digest(&invalid, &[]).is_none());
    }

    #[test]
    fn checked_digest_bounds_fragmented_output() {
        let mut reply = BoundedInspection::<CHECKED_DIGEST_LIMIT>::default();
        for len in [128, 48] {
            assert!(!reply
                .accept(ChannelMsg::Data {
                    data: Bytes::from(vec![0; len])
                })
                .unwrap());
        }
        assert!(matches!(
            reply.accept(ChannelMsg::Data {
                data: Bytes::from_static(b"x")
            }),
            Err(SshClientError::ResponseMismatch)
        ));
    }

    #[test]
    fn worker_checks_only_accept_exact_flags() {
        assert_eq!(
            serde_json::to_value(WorkerChecks::parse(b"10111\n")).unwrap(),
            serde_json::json!({
                "root":true, "bwrap":false, "prlimit":true, "git":true, "python":"outdated"
            })
        );
        for invalid in [
            "14113\n",
            "12123\n",
            "",
            "1011\n",
            "10114\n",
            "02x03\n",
            "11113\nextra",
            "11113\r\n",
            "131134\n",
            "13113x\n",
            "1311312\n",
            "131131",
            "131131\r\n",
            "131131\nextra",
            "131141\n",
        ] {
            assert!(WorkerChecks::parse(invalid.as_bytes()).is_none());
        }
        for (reply, size) in [
            (b"11113\n", None),
            (b"12113\n", Some(false)),
            (b"13113\n", Some(true)),
        ] {
            let checks = WorkerChecks::parse(reply).unwrap();
            assert!(checks.bwrap);
            assert_eq!(checks.bwrap_size, size);
            let value = serde_json::to_value(checks).unwrap();
            assert_eq!(value.get("bwrap_size").is_some(), size.is_some());
        }
    }

    #[test]
    fn worker_release_is_optional_and_has_only_known_values() {
        assert_eq!(
            WorkerChecks::parse(b"131130\n").unwrap(),
            WorkerChecks::parse(b"13113\n").unwrap()
        );
        for (reply, release) in [
            (b"131131\n", "ubuntu_22_04"),
            (b"131132\n", "ubuntu_24_04"),
            (b"131133\n", "debian_12"),
        ] {
            let checks = WorkerChecks::parse(reply).unwrap();
            assert_eq!(
                serde_json::to_value(checks).unwrap(),
                serde_json::json!({
                    "root": true, "bwrap": true, "bwrap_size": true, "prlimit": true,
                    "git": true, "python": "ready", "release": release
                })
            );
        }
    }

    #[test]
    fn inspection_waits_for_both_exit_and_complete_stdout() {
        let data = |s| ChannelMsg::Data {
            data: Bytes::from_static(s),
        };
        let success = || ChannelMsg::ExitStatus { exit_status: 0 };
        for end in [ChannelMsg::Eof, ChannelMsg::Close] {
            let mut reply = Inspection::default();
            assert!(!reply.accept(data(b"Linux\n")).unwrap());
            assert!(!reply.accept(success()).unwrap());
            assert!(!reply.accept(data(b"x86_64\n")).unwrap());
            assert!(reply.accept(end).unwrap());
            assert_eq!(
                NodeArch::from_uname(&reply.output).unwrap(),
                NodeArch::X86_64
            );
        }
        let mut reply = Inspection::default();
        assert!(!reply.accept(data(b"Linux\naarch64\n")).unwrap());
        assert!(!reply.accept(ChannelMsg::Eof).unwrap());
        assert!(reply.accept(success()).unwrap());
        assert_eq!(
            NodeArch::from_uname(&reply.output).unwrap(),
            NodeArch::Aarch64
        );
    }

    #[test]
    fn inspection_rejects_unconfirmed_failed_or_oversized_output() {
        let mut reply = Inspection::default();
        assert!(!reply.accept(ChannelMsg::Eof).unwrap());
        assert!(matches!(
            reply.accept(ChannelMsg::Close),
            Err(SshClientError::ChannelClosed)
        ));
        let mut reply = Inspection::default();
        assert!(!reply.accept(ChannelMsg::Eof).unwrap());
        assert!(matches!(
            reply.accept(ChannelMsg::ExitStatus { exit_status: 75 }),
            Err(SshClientError::RemoteExit(75))
        ));
        let mut reply = Inspection::default();
        assert!(!reply
            .accept(ChannelMsg::ExitStatus { exit_status: 0 })
            .unwrap());
        assert!(matches!(
            reply.accept(ChannelMsg::Data {
                data: Bytes::from_static(&[0; 129])
            }),
            Err(SshClientError::ResponseMismatch)
        ));
    }

    #[test]
    fn platform_is_an_exact_linux_pair() {
        assert_eq!(
            NodeArch::from_uname(b"Linux\nx86_64\n").unwrap(),
            NodeArch::X86_64
        );
        assert_eq!(
            NodeArch::from_uname(b"Linux\narm64\n").unwrap(),
            NodeArch::Aarch64
        );
        for value in [
            "Darwin\narm64\n",
            "Linux\narmv7l\n",
            "Linux\n../aarch64\n",
            "Linux\nx86_64\nextra\n",
        ] {
            assert!(NodeArch::from_uname(value.as_bytes()).is_err());
        }
    }
}
