// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded literal search of a single, immutable branch snapshot.
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

const TREE_LIMIT: usize = 2 * 1024 * 1024;
const FILE_LIMIT: usize = 1024 * 1024;
const BYTE_LIMIT: usize = 32 * FILE_LIMIT;
const HIT_LIMIT: usize = 100;
const ENTRY_LIMIT: usize = 8192;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    branch: String,
    expected_head: String,
    #[schema(min_length = 1, max_length = 128)]
    query: String,
    #[serde(default)]
    directory: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct Hit<'a> {
    path: &'a str,
    mode: &'a str,
    line: usize,
    before: String,
    after: String,
}

fn failure(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error": code}))).into_response()
}

#[derive(Serialize, utoipa::ToSchema)]
struct SearchPage<'a> {
    head: &'a str,
    items: Vec<Hit<'a>>,
    scanned: usize,
    skipped: usize,
    truncated: bool,
}

/// Search for literal text at the reviewed branch tip. Results are capped at 100 lines.
#[utoipa::path(post, path = "/api/v1/repositories/{owner}/{repo}/search", tag = "Code", request_body = Search,
    responses((status = 200, body = SearchPage), (status = 409, description = "search_stale"),
        (status = 429, description = "search_busy"), (status = 504, description = "search_timeout")))]
pub(super) async fn search(
    Path((owner, repo)): Path<(String, String)>,
    Json(input): Json<Search>,
) -> Response {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    if input.query.trim().is_empty()
        || input.query.chars().count() > 128
        || input.query.contains(['\0', '\r', '\n'])
        || jewel_git::validate_branch(&input.branch).is_err()
        || input.branch.len() > 1024
        || input.directory.len() > 4096
        || input.directory.contains(['\0', '\\'])
        || (!input.directory.is_empty()
            && input
                .directory
                .split('/')
                .any(|p| matches!(p, "" | "." | "..")))
    {
        return failure(StatusCode::BAD_REQUEST, "search_invalid");
    }
    let Ok(path) = browse_repository_path(&owner, &repo) else {
        return failure(StatusCode::NOT_FOUND, "repository not found");
    };
    let Ok(_slot) = SLOTS.try_acquire() else {
        return failure(StatusCode::TOO_MANY_REQUESTS, "search_busy");
    };
    let mut response = match timeout(Duration::from_secs(8), scan(&path, &input)).await {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => failure(StatusCode::BAD_GATEWAY, "search_failed"),
        Err(_) => failure(StatusCode::GATEWAY_TIMEOUT, "search_timeout"),
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

fn git(repo: &FsPath) -> TokioCommand {
    let mut cmd = TokioCommand::new("git");
    cmd.current_dir(repo)
        .arg("--no-replace-objects")
        .arg("--literal-pathspecs")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn scan(repo: &FsPath, input: &Search) -> Result<Response> {
    let path = repo.to_owned();
    let branch = input.branch.clone();
    let head = tokio::task::spawn_blocking(move || branch_head(&path, &branch)).await?;
    let oid = input.expected_head.as_str();
    if !head.is_ok_and(|head| head == oid) {
        return Ok(failure(StatusCode::CONFLICT, "search_stale"));
    }
    anyhow::ensure!(matches!(oid.len(), 40 | 64) && oid.bytes().all(|c| c.is_ascii_hexdigit()));
    let mut listing = git(repo);
    listing.args(["ls-tree", "-rlz", oid, "--"]);
    if !input.directory.is_empty() {
        listing.arg(format!("{}/", input.directory));
    }
    let mut tree = listing.spawn()?;
    let mut entries = Vec::new();
    tree.stdout
        .take()
        .context("tree pipe")?
        .take(TREE_LIMIT as u64 + 1)
        .read_to_end(&mut entries)
        .await?;
    let mut truncated = entries.len() > TREE_LIMIT;
    if truncated {
        // Discard any incomplete record without interpreting part of a path.
        entries.truncate(entries.iter().rposition(|b| *b == 0).map_or(0, |i| i + 1));
        drop(tree);
    } else {
        anyhow::ensure!(
            tree.wait().await?.success() && (entries.is_empty() || entries.last() == Some(&0))
        );
    }
    // Fetch by object ID, never by filename. A single process serves all
    // objects; reading one reply per request bounds buffering and backpressure.
    let mut blobs = git(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .spawn()?;
    let mut writer = blobs.stdin.take().context("batch input")?;
    let mut reader = BufReader::new(blobs.stdout.take().context("batch output")?);
    let mut hits = Vec::new();
    let mut skipped = 0;
    let mut scanned = 0;
    let mut remaining = BYTE_LIMIT;
    let mut body = Vec::new();
    let mut header = String::new();
    for (index, raw) in entries
        .split(|b| *b == 0)
        .filter(|r| !r.is_empty())
        .enumerate()
    {
        if index >= ENTRY_LIMIT {
            truncated = true;
            break;
        }
        let Ok(record) = std::str::from_utf8(raw) else {
            skipped += 1;
            continue;
        };
        let (meta, path) = record.split_once('\t').context("tree entry")?;
        let mut fields = meta.split_ascii_whitespace();
        let mode = fields.next().context("file mode")?;
        if !matches!(mode, "100644" | "100755") || path.len() > 4096 || path.contains('\\') {
            skipped += 1;
            continue;
        }
        anyhow::ensure!(fields.next() == Some("blob"));
        let id = fields.next().context("blob id")?;
        let size = fields.next().context("blob size")?.parse::<u64>()?;
        if size > FILE_LIMIT as u64 {
            skipped += 1;
            continue;
        }
        let size = size as usize;
        if size > remaining {
            truncated = true;
            break;
        }
        remaining -= size;
        writer.write_all(format!("{id}\n").as_bytes()).await?;
        header.clear();
        reader.read_line(&mut header).await?;
        anyhow::ensure!(header == format!("{id} blob {size}\n"));
        body.resize(size + 1, 0);
        reader.read_exact(&mut body).await?;
        anyhow::ensure!(body.pop() == Some(b'\n'));
        let Ok(text) = std::str::from_utf8(&body) else {
            skipped += 1;
            continue;
        };
        if text.contains('\0') {
            skipped += 1;
            continue;
        }
        scanned += 1;
        find_lines(&mut hits, path, mode, text, &input.query);
        if hits.len() > HIT_LIMIT {
            hits.truncate(HIT_LIMIT);
            truncated = true;
            break;
        }
    }
    drop(writer);
    anyhow::ensure!(blobs.wait().await?.success());
    Ok(Json(SearchPage {
        head: oid,
        items: hits,
        scanned,
        skipped,
        truncated,
    })
    .into_response())
}

fn find_lines<'a>(hits: &mut Vec<Hit<'a>>, path: &'a str, mode: &'a str, text: &str, query: &str) {
    // CodeMirror counts lone CR and CRLF as one line separator each.
    let normalized = text
        .contains('\r')
        .then(|| text.replace("\r\n", "\n").replace('\r', "\n"));
    for (n, line) in normalized
        .as_deref()
        .unwrap_or(text)
        .split('\n')
        .enumerate()
    {
        let Some((left, right)) = line.split_once(query) else {
            continue;
        };
        let start = left.char_indices().rev().nth(55).map_or(0, |(i, _)| i);
        let end = right
            .char_indices()
            .nth(110)
            .map_or(right.len(), |(i, _)| i);
        hits.push(Hit {
            path,
            mode,
            line: n + 1,
            before: format!("{}{}", if start == 0 { "" } else { "…" }, &left[start..]),
            after: format!(
                "{}{}",
                &right[..end],
                if end == right.len() { "" } else { "…" }
            ),
        });
        if hits.len() > HIT_LIMIT {
            break;
        }
    }
}
