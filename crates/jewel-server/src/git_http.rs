// SPDX-License-Identifier: GPL-3.0-or-later
//! Smart HTTP: bound both compressed and decoded input, and stream pack output.
use super::*;
use async_compression::tokio::bufread::GzipDecoder;
use axum::body::Bytes;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, BufWriter};
use tokio_stream::StreamExt;
use tokio_util::io::{ReaderStream, StreamReader};

const PUSH_LIMIT: u64 = 1 << 30;
const FETCH_LIMIT: u64 = 64 << 20;
const DEADLINE: Duration = Duration::from_secs(600);
static PUSH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
static FETCH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(128);

// Stage on the data volume, not the container's small /tmp. Git must never
// apply a ref update before the gzip trailer and the entire request are valid.
async fn stage(source: impl AsyncRead + Unpin, limit: u64) -> Result<std::fs::File, StatusCode> {
    let root = data_path();
    let file = tempfile::tempfile_in(root.parent().unwrap())
        .map_err(|_| StatusCode::INSUFFICIENT_STORAGE)?;
    let mut writer = BufWriter::with_capacity(65536, tokio::fs::File::from_std(file));
    let mut input = source.take(limit + 1);
    let mut buffer = vec![0; 65536];
    loop {
        let count = input.read(&mut buffer).await.map_err(|e| match e.kind() {
            io::ErrorKind::FileTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            _ => StatusCode::BAD_REQUEST,
        })?;
        if count == 0 {
            break;
        }
        if input.limit() == 0 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        writer
            .write_all(&buffer[..count])
            .await
            .map_err(|_| StatusCode::INSUFFICIENT_STORAGE)?;
    }
    writer
        .flush()
        .await
        .map_err(|_| StatusCode::INSUFFICIENT_STORAGE)?;
    let mut file = writer.into_inner();
    file.rewind()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(file.into_std().await)
}

async fn request_file(
    headers: &HeaderMap,
    body: Body,
    limit: u64,
) -> Result<std::fs::File, StatusCode> {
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
    path: PathBuf,
    command: &str,
    headers: HeaderMap,
    body: Body,
    hook: Option<pushes::Hook>,
) -> Response {
    let (limit, slots) = if command == "receive-pack" {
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
    let Ok((mut process, guard)) = git_ssh::pack(&path, command, hook).await else {
        return git_error(StatusCode::INTERNAL_SERVER_ERROR);
    };
    if let Some(protocol) = headers
        .get("git-protocol")
        .and_then(|value| value.to_str().ok())
    {
        process.env("GIT_PROTOCOL", protocol);
    }
    let Ok(mut child) = process
        .args(["--stateless-rpc", "--"])
        .arg(path)
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return git_error(StatusCode::INTERNAL_SERVER_ERROR);
    };
    drop(process);
    let mut output = ReaderStream::with_capacity(child.stdout.take().unwrap(), 65536);
    let (sender, mut receiver) = mpsc::channel::<io::Result<Bytes>>(5);
    tokio::spawn(async move {
        // Keep the first-push reservation until the child has exited. A closed
        // HTTP response must also cancel a child blocked before its first byte.
        let _resources = (slot, guard);
        // A stalled client cannot keep a timed-out child or its slot alive
        // waiting for space to report a truncated response.
        let Ok(failure) = sender.reserve().await else {
            return;
        };
        let deliver = async {
            while let Some(chunk) = output.next().await {
                sender
                    .send(Ok(chunk?))
                    .await
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            if !child.wait().await?.success() {
                return Err(io::Error::other("Git RPC failed"));
            }
            Ok(())
        };
        let result = tokio::select! {
            _ = sender.closed() => None,
            result = timeout(DEADLINE, deliver) => Some(result.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))),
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
