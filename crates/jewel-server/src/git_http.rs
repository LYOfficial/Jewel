// SPDX-License-Identifier: GPL-3.0-or-later
//! Smart HTTP: bound both compressed and decoded input, and stream pack output.
use super::*;
use async_compression::tokio::bufread::GzipDecoder;
use axum::body::Bytes;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt};
use tokio_stream::StreamExt;
use tokio_util::io::{ReaderStream, StreamReader};

const PUSH_LIMIT: u64 = 1 << 30;
const FETCH_LIMIT: u64 = 64 << 20;
const DEADLINE: Duration = Duration::from_secs(600);
static PUSH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
static FETCH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(128);
static STAGE_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

enum Input {
    Negotiation(Vec<u8>),
    File(std::fs::File, u64),
}

// Ordinary fetch negotiations must still work below the disk floor. Keep
// at most 64 KiB per fetch slot in memory. Validate the entire body including
// gzip trailers before starting Git, even when no file was needed.
async fn stage(source: impl AsyncRead + Unpin, limit: u64) -> Result<Input, StatusCode> {
    const FULL: StatusCode = StatusCode::INSUFFICIENT_STORAGE;
    let mut file = None;
    let mut input = source.take(limit + 1);
    let mut buffer = vec![0; 65537];
    let mut used = 0;
    let mut written = 0;
    loop {
        let count = input
            .read(&mut buffer[used..])
            .await
            .map_err(|e| match e.kind() {
                io::ErrorKind::FileTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::BAD_REQUEST,
            })?;
        if input.limit() == 0 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        used += count;
        if count != 0 && used < buffer.len() {
            continue;
        }
        if count == 0 && file.is_none() && limit == FETCH_LIMIT {
            buffer.truncate(used);
            return Ok(Input::Negotiation(buffer));
        }
        // Serialize only the local check and write, never a network read.
        let _guard = STAGE_WRITE.lock().await;
        if !data_disk::sample().allows(used as u64) {
            return Err(FULL);
        }
        let writer = match file.as_mut() {
            Some(file) => file,
            None => file.insert(tokio::fs::File::from_std(
                tempfile::tempfile_in(&config::get().data.dir).map_err(|_| FULL)?,
            )),
        };
        writer.write_all(&buffer[..used]).await.map_err(|_| FULL)?;
        writer.flush().await.map_err(|_| FULL)?;
        written += used as u64;
        used = 0;
        if count == 0 {
            break;
        }
    }
    let mut file = file.unwrap();
    file.rewind()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Input::File(file.into_std().await, written))
}

async fn request_file(headers: &HeaderMap, body: Body, limit: u64) -> Result<Input, StatusCode> {
    let mut encodings = headers.get_all(header::CONTENT_ENCODING).iter();
    let encoding = encodings
        .next()
        .map_or(b"identity".as_slice(), HeaderValue::as_bytes);
    let gzip = encoding.eq_ignore_ascii_case(b"gzip");
    if encodings.next().is_some() || (!gzip && !encoding.eq_ignore_ascii_case(b"identity")) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|n| n.to_str().ok())
        .and_then(|n| n.parse::<u64>().ok())
        .is_some_and(|n| n > limit)
    {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut remaining = limit;
    let stream = body.into_data_stream().map(move |chunk| {
        let bytes = chunk.map_err(io::Error::other)?;
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok::<_, io::Error>(bytes)
    });
    let input = StreamReader::new(stream);
    if gzip {
        let mut decoded = GzipDecoder::new(input);
        decoded.multiple_members(true);
        stage(decoded, limit).await
    } else {
        stage(input, limit).await
    }
}

pub(super) async fn rpc(
    path: RepositoryPath,
    command: &str,
    headers: HeaderMap,
    body: Body,
    hook: Option<pushes::Hook>,
    token: Option<(&Store, &jewel_store::GitGrant)>,
) -> Response {
    let (limit, slots) = if command == "receive-pack" {
        if data_disk::push_budget(&path).is_none() {
            return git_error(StatusCode::INSUFFICIENT_STORAGE);
        }
        (PUSH_LIMIT, &PUSH_SLOTS)
    } else {
        (FETCH_LIMIT, &FETCH_SLOTS)
    };
    let Ok(slot) = slots.try_acquire() else {
        return git_error(StatusCode::SERVICE_UNAVAILABLE);
    };
    let input = match timeout(DEADLINE, request_file(&headers, body, limit)).await {
        Ok(Ok(file)) => file,
        Ok(Err(status)) => return git_error(status),
        Err(_) => return git_error(StatusCode::REQUEST_TIMEOUT),
    };
    // A slow client can hold an authenticated request for minutes. Recheck
    // after staging, before Git sees a single byte of its negotiation or pack.
    if let Some((store, grant)) = token {
        if !grant
            .check(store, command == "receive-pack")
            .await
            .unwrap_or(false)
        {
            return git_error(StatusCode::FORBIDDEN);
        }
    }
    let receive = if command == "receive-pack" {
        let Input::File(_, bytes) = &input else {
            unreachable!()
        };
        let Some(budget) = data_disk::push_budget(&path).filter(|n| n >= bytes) else {
            return git_error(StatusCode::INSUFFICIENT_STORAGE);
        };
        Some((budget, hook.as_ref()))
    } else {
        None
    };
    let Ok((mut process, guard)) = git_ssh::pack(&path, command, receive).await else {
        return git_error(StatusCode::INTERNAL_SERVER_ERROR);
    };
    if let Some((_, grant)) = token.filter(|_| command == "receive-pack") {
        let Ok(pin) = serde_json::to_string(grant) else {
            return git_error(StatusCode::INTERNAL_SERVER_ERROR);
        };
        process.env("JEWEL_RECEIVE_TOKEN_PIN", pin);
    }
    if let Some(protocol) = headers
        .get("git-protocol")
        .and_then(|value| value.to_str().ok())
    {
        process.env("GIT_PROTOCOL", protocol);
    }
    let feed = match input {
        Input::File(file, _) if command == "upload-pack" => {
            process.stdin(file);
            None
        }
        other => {
            process.stdin(Stdio::piped());
            Some(other)
        }
    };
    process
        .args(["--stateless-rpc", "--"])
        .arg(&*path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok((mut child, group)) = jewel_node::CommandGroup::spawn(&mut process) else {
        return git_error(StatusCode::INTERNAL_SERVER_ERROR);
    };
    drop(process);
    let mut output = ReaderStream::with_capacity(child.stdout.take().unwrap(), 65536);
    let reader = token
        .filter(|_| command == "upload-pack")
        .map(|(store, grant)| (store.clone(), grant.clone()));
    let (sender, mut receiver) = mpsc::channel::<io::Result<Bytes>>(5);
    tokio::spawn(async move {
        // Keep the first-push reservation until the child has exited. A closed
        // HTTP response must also cancel a child blocked before its first byte.
        let _resources = (slot, guard, group, path.clone());
        // A stalled client cannot keep a timed-out child or its slot alive
        // waiting for space to report a truncated response.
        let Ok(failure) = sender.reserve().await else {
            let _ = child.kill().await;
            return;
        };
        let stdin = child.stdin.take();
        let send = async move {
            match feed {
                Some(Input::Negotiation(bytes)) => stdin.unwrap().write_all(&bytes).await,
                Some(Input::File(file, _)) => {
                    git_ssh::feed_push(tokio::fs::File::from_std(file), stdin.unwrap(), &path).await
                }
                None => Ok(()),
            }
        };
        let deliver = async {
            let mut checked = None;
            while let Some(chunk) = output.next().await {
                let chunk = chunk?;
                // Recheck after backpressure, including the first byte after a slow pack.
                let permit = sender
                    .reserve()
                    .await
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
                if let Some((store, grant)) = &reader {
                    let now = tokio::time::Instant::now();
                    if checked.is_none_or(|until| now >= until) {
                        if !grant.check(store, false).await.unwrap_or(false) {
                            return Err(io::ErrorKind::PermissionDenied.into());
                        }
                        checked = Some(now + Duration::from_secs(1));
                    }
                }
                permit.send(Ok(chunk));
            }
            let status = child.wait().await?;
            pushes::Hook::finished(hook).await;
            if !status.success() {
                return Err(io::Error::other("Git RPC failed"));
            }
            Ok(())
        };
        let result = tokio::select! {
            _ = sender.closed() => None,
            result = timeout(DEADLINE, async { tokio::try_join!(send, deliver).map(|_| ()) }) => Some(result.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))),
        };
        if !matches!(result, Some(Ok(()))) {
            let _ = child.kill().await;
            if let Some(Err(error)) = result {
                failure.send(Err(error));
            }
        }
    });
    let response = match receiver.recv().await {
        Some(Ok(first)) => {
            Body::from_stream(tokio_stream::once(Ok(first)).chain(ReceiverStream::new(receiver)))
        }
        Some(Err(e)) if e.kind() == io::ErrorKind::TimedOut => {
            return git_error(StatusCode::GATEWAY_TIMEOUT)
        }
        Some(Err(_)) => return git_error(StatusCode::BAD_REQUEST),
        None => Body::empty(),
    };
    let content_type =
        HeaderValue::from_str(&format!("application/x-git-{command}-result")).unwrap();
    ([(header::CONTENT_TYPE, content_type)], response).into_response()
}
