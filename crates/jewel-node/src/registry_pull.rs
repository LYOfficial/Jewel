// SPDX-License-Identifier: GPL-3.0-or-later
//! A disconnected pull cannot safely be retried or reconstructed from an
//! existing image. Only the executor that saw the complete stream may verify it.
use super::{storage, NodeRequestError};
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::URL_SAFE, Engine as Base64Engine};
use jewel_core::registry::{pull_repository, valid_digest, valid_operation};
use reqwest::{header::HeaderValue, Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{task::spawn_blocking, time::timeout};

const ENGINE_LIMIT: Duration = Duration::from_secs(110);
const RPC_LIMIT: Duration = Duration::from_secs(115);
const FRAME_LIMIT: usize = 64 * 1024;
const RECEIPT_LIMIT: u64 = 2048;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Target {
    operation_id: String,
    server_id: String,
    repository: String,
    digest: String,
    version: String,
}

// Never derive Serialize or Debug for the incoming credential pair.
struct Credentials {
    username: String,
    secret: String,
}

fn parse(method: &str, mut params: Value) -> Option<(Target, Option<Credentials>)> {
    let fields = params.as_object_mut()?;
    let credentials = match method {
        "registry.pull" => {
            let Value::String(username) = fields.remove("username")? else {
                return None;
            };
            let Value::String(secret) = fields.remove("secret")? else {
                return None;
            };
            if !(1..=128).contains(&username.len())
                || !username.bytes().all(|b| b.is_ascii_graphic() && b != b':')
                || !(1..=4096).contains(&secret.len())
                || !secret.bytes().all(|b| b.is_ascii_graphic())
            {
                return None;
            }
            Some(Credentials { username, secret })
        }
        "registry.status" => None,
        _ => return None,
    };
    let server = jewel_core::ServerId::deserialize(fields.get("server_id")?).ok()?;
    let target: Target = serde_json::from_value(params).ok()?;
    (valid_operation(&target.operation_id)
        && server.to_string() == target.server_id
        && pull_repository(&target.repository)
        && valid_digest(&target.digest)
        && target.version.len() == 64
        && valid_digest(&format!("sha256:{}", target.version)))
    .then_some((target, credentials))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Pending,
    Verified(String),
    Failed,
}

impl Outcome {
    fn reply(&self, target: &Target) -> Value {
        let (state, image_id) = match self {
            Self::Pending => ("pending", None),
            Self::Verified(id) => ("verified", Some(id)),
            Self::Failed => ("failed", None),
        };
        json!({
            "operation_id": target.operation_id, "server_id": target.server_id,
            "repository": target.repository, "digest": target.digest, "version": target.version,
            "state": state, "image_id": image_id,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    target: Target,
    outcome: Outcome,
    checksum: String,
}

fn checksum(target: &Target, outcome: &Outcome) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(
        target, outcome,
    ))?)))
}

struct Claim {
    // The lock inode is permanent, separate from the atomically replaced JSON.
    // Even loss of the JSON must not make a previous claim eligible to send.
    owner: File,
    path: PathBuf,
    target: Target,
}

impl Drop for Claim {
    fn drop(&mut self) {
        // A duplicate descriptor (e.g. during fork/exec) can outlive this
        // owner. End the lock when the receipt is no longer being accessed.
        let _ = self.owner.unlock();
    }
}

enum Decision {
    Reply(Outcome),
    Execute(Claim),
}

impl Claim {
    fn begin(root: &Path, target: Target, pull: bool) -> Result<Decision> {
        ensure!(root.is_absolute());
        let dir = root.join("registry-pulls");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(root)?;
        ensure!(root.symlink_metadata()?.is_dir());
        builder.create(&dir)?;
        ensure!(dir.symlink_metadata()?.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(dir.metadata()?.permissions().mode() & 0o077 == 0);
            File::open(root)?.sync_all()?;
            if let Some(parent) = root.parent() {
                File::open(parent)?.sync_all()?;
            }
        }
        let path = dir.join(&target.operation_id).with_extension("json");
        let owner = path.with_extension("owner");
        storage::validate(&path, &["owner"])?;
        let mut options = File::options();
        options.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
        }
        let (file, fresh) = match options.create_new(true).open(&owner) {
            Ok(file) => (file, true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                (options.create_new(false).open(&owner)?, false)
            }
            Err(e) => return Err(e.into()),
        };
        match file.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => return Ok(Decision::Reply(Outcome::Pending)),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        let claim = Self {
            owner: file,
            path,
            target,
        };
        let outcome = match claim.read()? {
            None if fresh && pull => {
                claim.owner.sync_all()?;
                claim.write(Outcome::Pending)?;
                return Ok(Decision::Execute(claim));
            }
            // Acquiring the lock proves no executor can still commit a result.
            // Seal a missing intent too, before acknowledging a status lookup.
            None | Some(Outcome::Pending) => claim.write(Outcome::Failed)?,
            Some(terminal) => terminal,
        };
        Ok(Decision::Reply(outcome))
    }

    fn read(&self) -> Result<Option<Outcome>> {
        storage::validate(&self.path, &["owner", "json"])?;
        let locked = self.owner.metadata()?;
        ensure!(locked.is_file() && locked.len() == 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // A replacement name is not covered by the original file lock.
            let named = self.path.with_extension("owner").symlink_metadata()?;
            ensure!(
                locked.nlink() == 1 && named.dev() == locked.dev() && named.ino() == locked.ino()
            );
        }
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
        }
        let file = match options.read(true).open(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let mut bytes = Vec::new();
        file.take(RECEIPT_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= RECEIPT_LIMIT);
        let record: Receipt = serde_json::from_slice(&bytes)?;
        ensure!(record.target == self.target && bytes == serde_json::to_vec(&record)?);
        ensure!(record.checksum == checksum(&record.target, &record.outcome)?);
        if let Outcome::Verified(id) = &record.outcome {
            ensure!(valid_digest(id));
        }
        Ok(Some(record.outcome))
    }

    fn write(&self, outcome: Outcome) -> Result<Outcome> {
        let dir = self.path.parent().expect("registry receipt directory");
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        let record = Receipt {
            target: self.target.clone(),
            checksum: checksum(&self.target, &outcome)?,
            outcome,
        };
        temp.write_all(&serde_json::to_vec(&record)?)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(record.outcome)
    }
}

struct Engine {
    client: Client,
    base: String,
}

fn client() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .timeout(ENGINE_LIMIT)
}

#[cfg(target_os = "linux")]
fn local() -> Option<Engine> {
    let socket = super::engine::socket_path().ok()?;
    Some(Engine {
        client: client().unix_socket(socket).build().ok()?,
        base: "http://localhost/v1.44".into(),
    })
}

impl Credentials {
    fn header(self, repository: &str) -> Option<HeaderValue> {
        let config = json!({
            "username": self.username,
            "password": self.secret,
            "serveraddress": repository.split_once('/')?.0,
        });
        let mut value =
            HeaderValue::from_bytes(URL_SAFE.encode(config.to_string()).as_bytes()).ok()?;
        value.set_sensitive(true);
        Some(value)
    }
}

impl Engine {
    async fn pull(&self, target: &Target, credentials: Credentials) -> Option<String> {
        let reference = format!("{}@{}", target.repository, target.digest);
        let mut response = self
            .client
            .post(format!("{}/images/create", self.base))
            .query(&[("fromImage", &reference)])
            .header("X-Registry-Auth", credentials.header(&target.repository)?)
            .send()
            .await
            .ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let mut progress = Progress::default();
        while let Some(chunk) = response.chunk().await.ok()? {
            progress.feed(&chunk, &reference, &target.digest)?;
        }
        if !progress.complete || !progress.frame.is_empty() {
            return None;
        }
        // A local cache hit alone never reaches this request. No auth header
        // is installed on the client, including for this independent inspect.
        let mut response = self
            .client
            .get(format!("{}/images/{reference}/json", self.base))
            .send()
            .await
            .ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > 2 * 1024 * 1024 {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        inspect(&body, &reference)
    }
}

// Engine reports pull failures in a 200 body. Reject even null or malformed
// error fields, and let typed deserialization reject duplicate status/Id keys.
fn reject_error<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom("engine error"))
}

fn engine_object<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

#[derive(Default)]
struct Progress {
    frame: Vec<u8>,
    complete: bool,
}

impl Progress {
    fn feed(&mut self, chunk: &[u8], reference: &str, digest: &str) -> Option<()> {
        #[derive(Deserialize)]
        struct Frame {
            status: String,
            #[serde(
                default,
                rename = "error",
                alias = "errorDetail",
                deserialize_with = "reject_error"
            )]
            _error: (),
        }
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            if self.complete || self.frame.len() + part.len() > FRAME_LIMIT {
                return None;
            }
            self.frame.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let Frame { status, .. } = engine_object(&self.frame)?;
            if status.is_empty()
                || (status.starts_with("Digest:")
                    && status.strip_prefix("Digest: ") != Some(digest))
            {
                return None;
            }
            if status.starts_with("Status:") {
                let image = status
                    .strip_prefix("Status: Downloaded newer image for ")
                    .or_else(|| status.strip_prefix("Status: Image is up to date for "))?;
                if image != reference {
                    return None;
                }
                self.complete = true;
            }
            self.frame.clear();
        }
        Some(())
    }
}

pub(super) fn inspect(bytes: &[u8], reference: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Image {
        #[serde(rename = "Id")]
        id: String,
        #[serde(rename = "RepoDigests")]
        digests: Vec<String>,
        #[serde(
            default,
            rename = "error",
            alias = "errorDetail",
            deserialize_with = "reject_error"
        )]
        _error: (),
    }
    let image: Image = engine_object(bytes)?;
    (valid_digest(&image.id) && image.digests.iter().any(|s| s == reference)).then_some(image.id)
}

async fn execute(
    root: PathBuf,
    target: Target,
    credentials: Option<Credentials>,
    engine: impl FnOnce() -> Option<Engine>,
) -> Result<Value> {
    let requested = target.clone();
    let pull = credentials.is_some();
    let decision = spawn_blocking(move || Claim::begin(&root, requested, pull)).await??;
    let outcome = match decision {
        Decision::Reply(outcome) => outcome,
        Decision::Execute(claim) => {
            // One absolute deadline covers the entire pull stream AND inspect.
            let verified = timeout(ENGINE_LIMIT, async {
                engine()?.pull(&target, credentials?).await
            })
            .await
            .ok()
            .flatten();
            spawn_blocking(move || {
                ensure!(claim.read()? == Some(Outcome::Pending));
                claim.write(verified.map_or(Outcome::Failed, Outcome::Verified))
            })
            .await??
        }
    };
    Ok(outcome.reply(&target))
}

async fn run(
    root: PathBuf,
    method: &str,
    params: Value,
    engine: impl FnOnce() -> Option<Engine>,
) -> Result<Value, NodeRequestError> {
    let (target, credentials) = parse(method, params)
        .ok_or_else(|| NodeRequestError::InvalidParams("invalid registry request".into()))?;
    let limit = if credentials.is_some() {
        RPC_LIMIT
    } else {
        Duration::from_secs(10)
    };
    timeout(limit, execute(root, target, credentials, engine))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| NodeRequestError::Deployment("registry receipt unavailable".into()))
}

#[cfg(target_os = "linux")]
pub(super) async fn dispatch(method: &str, params: Value) -> Result<Value, NodeRequestError> {
    run(super::node_state_root(), method, params, local).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };

    const USER: &str = "mock-user-marker";
    const SECRET: &str = "fake:registry-secret-marker";
    const REPOSITORY: &str = "registry.example.org/team/worker";
    const OPERATION: &str = "bf7577bd-6477-4cc8-ba66-76ef3b28fda4";

    fn digest() -> String {
        format!("sha256:{}", "a".repeat(64))
    }

    fn reference() -> String {
        format!("{REPOSITORY}@{}", digest())
    }

    fn image_id() -> String {
        format!("sha256:{}", "b".repeat(64))
    }

    fn status() -> Value {
        json!({"operation_id": OPERATION, "server_id": "01900192-ccff-78d9-80d6-fdcc142aa419",
            "repository": REPOSITORY, "digest": digest(), "version": "c".repeat(64)})
    }

    fn pull() -> Value {
        let mut params = status();
        params["username"] = json!(USER);
        params["secret"] = json!(SECRET);
        params
    }

    fn expected(state: &str) -> Value {
        let mut reply = status();
        reply["state"] = json!(state);
        reply["image_id"] = if state == "verified" {
            json!(image_id())
        } else {
            Value::Null
        };
        reply
    }

    fn receipt(root: &Path) -> PathBuf {
        root.join("registry-pulls")
            .join(format!("{OPERATION}.json"))
    }

    fn no_engine() -> Option<Engine> {
        panic!("a lookup or replay must never touch the Engine")
    }

    async fn lookup(root: &Path) -> Value {
        run(root.into(), "registry.status", status(), no_engine)
            .await
            .unwrap()
    }

    async fn replay(root: &Path) -> Value {
        run(root.into(), "registry.pull", pull(), no_engine)
            .await
            .unwrap()
    }

    fn redacted(text: &str) {
        assert!(!text.contains(USER) && !text.contains(SECRET));
    }

    fn check_disk(root: &Path) {
        for entry in fs::read_dir(root.join("registry-pulls")).unwrap() {
            let entry = entry.unwrap();
            if entry.metadata().unwrap().len() == 0 {
                continue;
            }
            let data = fs::read_to_string(entry.path()).unwrap();
            redacted(&data);
            assert!(!data.contains("username") && !data.contains("secret"));
        }
    }

    async fn mock() -> (TcpListener, Engine) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine = Engine {
            client: client().build().unwrap(),
            base: format!("http://{}/v1.44", listener.local_addr().unwrap()),
        };
        (listener, engine)
    }

    async fn request(listener: &TcpListener) -> (TcpStream, String) {
        let (stream, _) = timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut request).await.unwrap() > 0);
            assert!(request.len() < 16 * 1024);
        }
        redacted(&request);
        (reader.into_inner(), request)
    }

    async fn respond(mut stream: TcpStream, body: &str) {
        let head = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
    }

    fn terminal() -> String {
        format!(
            "{}\r\n",
            json!({"status":format!("Status: Downloaded newer image for {}", reference())})
        )
    }

    #[tokio::test]
    async fn one_authenticated_digest_pull_then_independent_inspect_and_durable_replay() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (listener, engine) = mock().await;
        let mock_engine = async {
            let (stream, post) = request(&listener).await;
            let first = post.lines().next().unwrap();
            let endpoint = first
                .strip_prefix("POST ")
                .unwrap()
                .strip_suffix(" HTTP/1.1")
                .unwrap();
            let url = reqwest::Url::parse(&format!("http://localhost{endpoint}")).unwrap();
            assert_eq!(url.path(), "/v1.44/images/create");
            assert_eq!(
                url.query_pairs().into_owned().collect::<Vec<_>>(),
                [("fromImage".to_owned(), reference())]
            );
            let headers: Vec<_> = post
                .lines()
                .filter_map(|s| s.split_once(':'))
                .filter(|(k, _)| k.eq_ignore_ascii_case("x-registry-auth"))
                .collect();
            assert_eq!(headers.len(), 1);
            let auth = URL_SAFE.decode(headers[0].1.trim()).unwrap();
            let expected_auth = json!({"username": USER, "password": SECRET,
                "serveraddress": "registry.example.org"});
            assert!(serde_json::from_slice::<Value>(&auth).unwrap() == expected_auth);
            check_disk(root);
            let record: Receipt =
                serde_json::from_slice(&fs::read(receipt(root)).unwrap()).unwrap();
            assert!(record.outcome == Outcome::Pending);
            assert_eq!(lookup(root).await, expected("pending"));
            assert_eq!(replay(root).await, expected("pending"));
            let stream_body = format!(
                "{}\n{}\n{}",
                json!({"status":"Pulling fs layer"}),
                json!({"status":format!("Digest: {}", digest())}),
                terminal()
            );
            respond(stream, &stream_body).await;
            let (stream, get) = request(&listener).await;
            assert_eq!(
                get.lines().next().unwrap(),
                format!("GET /v1.44/images/{}/json HTTP/1.1", reference())
            );
            assert!(!get.to_ascii_lowercase().contains("x-registry-auth"));
            respond(
                stream,
                &json!({"Id": image_id(), "RepoDigests":["other", reference()],
                "Config":{"Env":[SECRET]}})
                .to_string(),
            )
            .await;
        };
        let result = timeout(Duration::from_secs(8), async {
            tokio::join!(
                run(root.into(), "registry.pull", pull(), || Some(engine)),
                mock_engine
            )
            .0
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result, expected("verified"));
        assert_eq!(lookup(root).await, result);
        assert_eq!(replay(root).await, result);
        check_disk(root);
    }

    #[tokio::test]
    async fn lost_executor_never_uses_a_cached_image_or_reissues_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (listener, engine) = mock().await;
        {
            let pending = run(root.into(), "registry.pull", pull(), || Some(engine));
            tokio::pin!(pending);
            tokio::select! {
                _ = &mut pending => panic!("unexpected early return"),
                (_stream, _) = request(&listener) => {
                    assert_eq!(lookup(root).await, expected("pending"));
                }
            }
        }
        assert_eq!(lookup(root).await, expected("failed"));
        assert_eq!(replay(root).await, expected("failed"));
        assert_eq!(lookup(root).await, expected("failed"));
        check_disk(root);
    }

    #[tokio::test]
    async fn duplicate_handle_does_not_keep_a_completed_pull_pending() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (target, _) = parse("registry.status", status()).unwrap();
        let Decision::Execute(claim) = Claim::begin(root, target, true).unwrap() else {
            panic!()
        };
        let duplicate = claim.owner.try_clone().unwrap();
        claim.write(Outcome::Failed).unwrap();
        assert_eq!(lookup(root).await, expected("pending"));
        drop(claim);
        assert_eq!(lookup(root).await, expected("failed"));
        assert_eq!(replay(root).await, expected("failed"));
        drop(duplicate);
    }

    #[tokio::test]
    async fn missing_status_is_sealed_before_late_pull_even_if_json_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(lookup(root).await, expected("failed"));
        assert_eq!(replay(root).await, expected("failed"));
        fs::remove_file(receipt(root)).unwrap();
        assert_eq!(replay(root).await, expected("failed"));
        assert_eq!(lookup(root).await, expected("failed"));
    }

    #[tokio::test]
    async fn corrupt_or_mismatched_receipts_are_not_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (target, _) = parse("registry.status", status()).unwrap();
        let Decision::Execute(claim) = Claim::begin(root, target, true).unwrap() else {
            panic!()
        };
        claim.write(Outcome::Verified(image_id())).unwrap();
        drop(claim);
        for (key, value) in [
            ("version", "d".repeat(64)),
            ("digest", image_id()),
            ("repository", "registry.example.org/team/other".to_owned()),
            ("server_id", OPERATION.to_owned()),
        ] {
            let mut other = status();
            other[key] = json!(value);
            assert!(run(root.into(), "registry.status", other, no_engine)
                .await
                .is_err());
        }
        assert_eq!(lookup(root).await, expected("verified"));
        let data = fs::read_to_string(receipt(root)).unwrap();
        for broken in [
            data.replace(&image_id(), &digest()),
            SECRET.to_owned(),
            String::new(),
        ] {
            fs::write(receipt(root), broken).unwrap();
            for (method, params) in [("registry.status", status()), ("registry.pull", pull())] {
                let error = run(root.into(), method, params, no_engine)
                    .await
                    .unwrap_err();
                redacted(&error.to_string());
            }
        }
    }

    #[tokio::test]
    async fn strict_params_do_not_echo_values_or_make_a_claim() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (key, value) in [
            ("operation_id", status()["server_id"].clone()),
            ("server_id", json!(OPERATION.to_ascii_uppercase())),
            ("repository", json!("docker.io/team/site")),
            ("repository", json!("index.docker.io/team/site")),
            ("repository", json!("registry-1.docker.io/team/site")),
            ("repository", json!(format!("{REPOSITORY}:latest"))),
            ("digest", json!(digest().to_uppercase())),
            ("version", json!("a".repeat(63))),
            ("version", json!("A".repeat(64))),
            ("secret", json!("")),
            ("secret", json!("a".repeat(4097))),
            ("username", json!("user:name")),
            ("username", json!(null)),
            (SECRET, json!(USER)),
        ] {
            let mut bad = pull();
            bad[key] = value;
            let error = run(root.into(), "registry.pull", bad, no_engine)
                .await
                .unwrap_err();
            redacted(&error.to_string());
        }
        for (method, params) in [
            ("registry.status", pull()),
            ("registry.pull", status()),
            ("registry.status", json!([status()])),
            ("registry.pull", json!({"target":pull()})),
        ] {
            let error = run(root.into(), method, params, no_engine)
                .await
                .unwrap_err();
            redacted(&error.to_string());
        }
        assert!(fs::read_dir(root).unwrap().next().is_none());
        let reply = crate::dispatch_request(crate::RpcRequest {
            id: 7,
            method: "registry.status".into(),
            params: pull(),
        })
        .await;
        assert!(reply.result.is_none());
        let error = reply.error.unwrap();
        assert_eq!(
            error.code,
            if cfg!(target_os = "linux") {
                -32000
            } else {
                -32601
            }
        );
        redacted(&error.message);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn replaced_lock_or_linked_receipt_cannot_prove_success() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (target, _) = parse("registry.status", status()).unwrap();
        let Decision::Execute(claim) = Claim::begin(root, target, true).unwrap() else {
            panic!()
        };
        let owner = receipt(root).with_extension("owner");
        fs::remove_file(&owner).unwrap();
        File::create(&owner).unwrap();
        assert!(claim.read().is_err());
        drop(claim);
        let outside = root.join("outside");
        fs::rename(receipt(root), &outside).unwrap();
        std::os::unix::fs::symlink(outside, receipt(root)).unwrap();
        assert!(run(root.into(), "registry.pull", pull(), no_engine)
            .await
            .is_err());
        assert!(run(root.into(), "registry.status", status(), no_engine)
            .await
            .is_err());
    }

    #[test]
    fn progress_requires_complete_bounded_error_free_frames_and_exact_terminal_reference() {
        let reference = reference();
        let digest = digest();
        let complete = |input: &str| {
            let mut progress = Progress::default();
            input
                .as_bytes()
                .chunks(7)
                .all(|chunk| progress.feed(chunk, &reference, &digest).is_some())
                && progress.frame.is_empty()
                && progress.complete
        };
        let done = terminal();
        assert!(complete(&done));
        assert!(complete(
            &done.replace("Downloaded newer image", "Image is up to date")
        ));
        for bad in [
            String::new(),
            format!("{}\n", json!({"status":"Pull complete"})),
            format!("{}\n", json!({"status": format!("Digest: {digest}")})),
            format!("{}\n{done}", json!({"status":"Pulling", "error":SECRET})),
            format!(
                "{}\n{done}",
                json!({"status":"Pulling", "errorDetail":null})
            ),
            format!(
                "{}\n{done}",
                json!({"status": format!("Digest: {}", image_id())})
            ),
            format!("{}\n{done}", json!({"status": "x".repeat(FRAME_LIMIT)})),
            format!("{{\"status\":\"a\",\"status\":\"b\"}}\n{done}"),
            format!("[]\n{done}"),
            format!("{done}{{"),
            format!("{done}{done}"),
            done.trim_end().to_owned(),
            done.replace(&digest, &image_id()),
        ] {
            assert!(!complete(&bad));
        }
    }

    #[test]
    fn inspect_requires_exact_repo_digest_and_full_configuration_id() {
        let reference = reference();
        for data in [
            json!({"Id":image_id(), "RepoDigests":[format!("other.example.org/team/worker@{}", digest())]}),
            json!({"Id":image_id(), "RepoDigests":[format!("{reference}:latest")]}),
            json!({"Id":image_id(), "RepoTags":[reference]}),
            json!({"Id":"sha256:abcd", "RepoDigests":[reference]}),
            json!({"Id":image_id().to_uppercase(), "RepoDigests":[reference]}),
            json!({"Id":image_id(), "RepoDigests":[reference], "error":SECRET}),
            json!({"Id":image_id(), "RepoDigests":[reference, null]}),
        ] {
            assert!(inspect(&serde_json::to_vec(&data).unwrap(), &reference).is_none());
        }
    }

    #[tokio::test]
    async fn failures_including_200_errors_truncation_and_redirect_are_final_and_redacted() {
        for (status_code, body, extra) in [
            (
                200,
                format!(
                    "{}\n{}",
                    json!({"status":"Pulling", "errorDetail":{"message":SECRET}}),
                    terminal()
                ),
                0,
            ),
            (200, terminal(), 1),
            (200, String::new(), 0),
            (401, SECRET.to_owned(), 0),
            (307, SECRET.to_owned(), 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let (listener, engine) = mock().await;
            let serve = async {
                let (mut stream, _) = request(&listener).await;
                let reply = format!("HTTP/1.1 {status_code} Mock\r\nLocation: /again\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()+extra);
                stream.write_all(reply.as_bytes()).await.unwrap();
            };
            let result = timeout(Duration::from_secs(5), async {
                tokio::join!(
                    run(root.into(), "registry.pull", pull(), || Some(engine)),
                    serve
                )
                .0
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(result, expected("failed"));
            assert_eq!(lookup(root).await, result);
            assert_eq!(replay(root).await, result);
            check_disk(root);
        }
    }

    #[tokio::test]
    async fn inspect_shares_the_deadline_and_timeout_is_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (listener, engine) = mock().await;
        let serve = async {
            let (stream, _) = request(&listener).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(65)).await;
            tokio::time::resume();
            respond(stream, &terminal()).await;
            let (stream, _) = request(&listener).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(46)).await;
            tokio::time::resume();
            stream
        };
        let (outcome, _held_open) = tokio::join!(
            run(root.into(), "registry.pull", pull(), || Some(engine)),
            serve
        );
        assert_eq!(outcome.unwrap(), expected("failed"));
        assert_eq!(lookup(root).await, expected("failed"));
    }
}
