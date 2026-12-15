// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

const DEADLINE: Duration = Duration::from_secs(15);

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

impl NodeInstaller {
    pub async fn connect(options: SshConnectOptions) -> Result<Self, SshClientError> {
        tokio::time::timeout(DEADLINE, async {
            let (session, _) = authenticate(options, false).await?;
            let mut channel = session.channel_open_session().await?;
            channel.exec(true, b"uname -s && uname -m").await?;
            channel.eof().await?;
            let mut output = Vec::new();
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } => {
                        if output.len() + data.len() > 64 {
                            return Err(SshClientError::ResponseMismatch);
                        }
                        output.extend_from_slice(&data);
                    }
                    ChannelMsg::ExitStatus { exit_status: 0 } => {
                        let arch = NodeArch::from_uname(&output)?;
                        return Ok(Self { session, arch });
                    }
                    ChannelMsg::ExitStatus { .. } | ChannelMsg::Failure | ChannelMsg::Close => {
                        break
                    }
                    _ => {}
                }
            }
            Err(SshClientError::ChannelClosed)
        })
        .await
        .map_err(|_| SshClientError::Timeout)?
    }

    pub fn arch(&self) -> NodeArch {
        self.arch
    }

    /// Only the digest and the forge-supplied binary travel over stdin. A
    /// failed or competing install cannot replace an existing executable.
    pub async fn install(self, digest: &str, binary: Vec<u8>) -> Result<(), SshClientError> {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(SshClientError::ResponseMismatch);
        }
        const INSTALL: &[u8] = br#"set -eu
umask 077
cd "$HOME"
test "$(uname -s)" = Linux
test ! -L .jewel && test ! -L .jewel/bin || exit 1
mkdir -p .jewel/bin
cd .jewel/bin
IFS= read -r digest
stage=$(mktemp ./.jewel-node.XXXXXXXX)
trap 'rm -f "$stage"' EXIT
cat >"$stage"
printf '%s  %s\n' "$digest" "$stage" | sha256sum -c - >/dev/null
test ! -e jewel-node && test ! -L jewel-node || exit 73
chmod 700 "$stage"
printf '%s\n' '{"id":1,"method":"node.health","params":{}}' | "$stage" | grep -Fq '"status":"ok"' || exit 74
ln -T "$stage" jewel-node || exit 73"#;
        tokio::time::timeout(Duration::from_secs(180), async {
            let channel = self.session.channel_open_session().await?;
            channel.exec(true, INSTALL).await?;
            let (mut reader, writer) = channel.split();
            let send = async {
                writer
                    .data_bytes(Bytes::from(format!("{digest}\n")))
                    .await?;
                writer.data_bytes(Bytes::from(binary)).await?;
                writer.eof().await?;
                Ok::<(), SshClientError>(())
            };
            tokio::try_join!(send, exit_status(&mut reader))?;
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

impl Enrollment {
    pub async fn connect(
        server: SshServer,
        login: Login,
        dedicated: &keys::PrivateKey,
    ) -> Result<Self, SshClientError> {
        let credential = match login {
            Login::Password(password) => Credential::Password(password),
            Login::PrivateKey(key) => Credential::Key(key),
        };
        let public = dedicated
            .public_key()
            .to_openssh()
            .map_err(|_| SshClientError::Authentication)?;
        let line = format!(
            "no-agent-forwarding,no-X11-forwarding,no-pty {} jewel-{}",
            public.trim(),
            server.id
        );
        if line.contains(['\n', '\r']) {
            return Err(SshError::InvalidServer.into());
        }
        let options = SshConnectOptions {
            server,
            credential,
            connect_timeout: DEADLINE,
        };
        let (session, _) = tokio::time::timeout(DEADLINE, authenticate(options, false))
            .await
            .map_err(|_| SshClientError::Timeout)??;
        Ok(Self { session, line })
    }

    pub async fn install(&self) -> Result<(), SshClientError> {
        self.run(
            br#"set -eu
umask 077
cd "$HOME"
test ! -L .ssh && test ! -L .ssh/authorized_keys || exit 1
mkdir -p .ssh
chmod 700 .ssh
cd .ssh
IFS= read -r key
touch authorized_keys
chmod 600 authorized_keys
printf '\n%s\n' "$key" >>authorized_keys"#,
        )
        .await
    }

    pub async fn undo(&self) -> Result<(), SshClientError> {
        self.run(
            br#"set -eu
umask 077
cd "$HOME/.ssh"
IFS= read -r key
file=$(mktemp ./authorized_keys.XXXXXX)
trap 'rm -f "$file"' EXIT
awk -v key="$key" '$0 != key' authorized_keys >"$file"
mv "$file" authorized_keys"#,
        )
        .await
    }

    async fn run(&self, command: &'static [u8]) -> Result<(), SshClientError> {
        tokio::time::timeout(DEADLINE, async {
            let channel = self.session.channel_open_session().await?;
            channel.exec(true, command).await?;
            channel
                .data_bytes(Bytes::from(format!("{}\n", self.line)))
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
