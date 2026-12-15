// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

const DEADLINE: Duration = Duration::from_secs(15);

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
            let mut channel = self.session.channel_open_session().await?;
            channel.exec(true, command).await?;
            channel
                .data_bytes(Bytes::from(format!("{}\n", self.line)))
                .await?;
            channel.eof().await?;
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
        })
        .await
        .map_err(|_| SshClientError::Timeout)?
    }
}
