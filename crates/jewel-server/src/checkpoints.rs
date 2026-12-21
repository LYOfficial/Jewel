// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_agent_bridge::{canonical_bundle, Bundle, FILES};
use jewel_store::{CheckpointIntent, TaskRecord};
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CheckpointFile {
    path: String,
    content: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = CheckpointAppend)]
pub(super) struct Append {
    #[schema(min_items = 5, max_items = 5)]
    files: Vec<CheckpointFile>,
    business_commit: String,
    expected_commit: Option<String>,
}

fn repository(task: &TaskRecord) -> Result<RepositoryPath, Response> {
    browse_repository_path(&task.repository_owner, &task.repository_name)
        .map_err(IntoResponse::into_response)
}

fn inspect(task: &TaskRecord, intent: &CheckpointIntent) -> Result<bool, StoreError> {
    let repo = repository(task).map_err(|_| StoreError::NotFound)?;
    jewel_git::reconcile_checkpoint(
        &repo,
        &intent.run_id,
        intent.previous_commit.as_deref(),
        &intent.checkpoint,
    )
    .map_err(|_| StoreError::RunChanged)
}

pub(super) async fn cleanup(store: Store) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if let Err(error) = reconcile(&store, false).await {
            tracing::warn!(%error, "checkpoint recovery failed");
        }
    }
}

pub(super) async fn reconcile(store: &Store, startup: bool) -> Result<()> {
    for attempt in store.pending_checkpoints(startup).await? {
        let store = store.clone();
        tokio::task::spawn_blocking(move || {
            let result = tokio::runtime::Handle::current()
                .block_on(store.resolve_checkpoint(&attempt, inspect));
            if let Err(error) = result {
                tracing::warn!(%attempt, %error, "checkpoint reconciliation pending");
            }
        })
        .await?;
    }
    Ok(())
}

/// Append a redacted five-file bundle with business and checkpoint ref CAS.
#[utoipa::path(post, path = "/api/v1/runs/{id}/checkpoints", tag = "Runs", operation_id = "append_checkpoint",
    request_body = Append,
    responses((status = 201, body = jewel_git::CheckpointResult), (status = 400), (status = 404),
        (status = 409), (status = 413), (status = 422), (status = 500), (status = 503), (status = 507)))]
pub(super) async fn append(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Append>,
) -> Result<Response, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    let task = store
        .checkpoint_task(&reader, &id, true)
        .await
        .map_err(store_error)?;
    if input.files.len() != FILES.len() {
        return Err(git_edit_error(GitError::InvalidValue(
            "expected five checkpoint files".into(),
        )));
    }
    let repo = repository(&task)?;
    let mut secrets = Vec::new();
    for model in store
        .read_run_models(&id, &reader)
        .await
        .map_err(store_error)?
    {
        secrets.push(
            model_key(&store, &model.model_id)
                .await
                .map_err(store_error)?,
        );
    }
    for key in ["JEWEL_API_TOKEN", "JEWEL_MASTER_KEY"] {
        if let Ok(secret) = std::env::var(key) {
            secrets.push(secret);
        }
    }
    let run = id;
    let business = input.business_commit;
    tokio::task::spawn_blocking(move || {
        let files = input
            .files
            .into_iter()
            .map(|f| (f.path, f.content))
            .collect();
        let bundle = canonical_bundle(&run, &business, &files, &secrets)
            .map_err(|e| git_edit_error(GitError::InvalidValue(e.into())))?;
        let manifest: serde_json::Value = serde_json::from_str(&bundle["manifest.json"])
            .map_err(|_| git_edit_error(GitError::InvalidValue("invalid manifest".into())))?;
        let files = bundle
            .into_iter()
            .map(|(path, content)| FileChange {
                path,
                content: Some(content),
                previous_path: None,
            })
            .collect::<Vec<_>>();
        data_disk::changes(&repo, &files).map_err(git_edit_error)?;
        let runtime = tokio::runtime::Handle::current();
        let mut reservation = None;
        let result = append_checkpoint_checked(
            &repo,
            &run,
            &business,
            &files,
            &format!("Checkpoint for {business}"),
            input.expected_commit.as_deref(),
            |locked, pending| {
                data_disk::publish(locked)?;
                let intent = CheckpointIntent {
                    run_id: run.clone(),
                    repository_id: task.repository_id.clone(),
                    business_commit: business.clone(),
                    previous_commit: pending.previous_commit.clone(),
                    checkpoint: pending.commit_id.clone(),
                    redactions: manifest["redactions"]
                        .as_i64()
                        .ok_or(GitError::InvalidRef)?,
                };
                let decision = runtime
                    .block_on(timeout(
                        Duration::from_secs(2),
                        store.reserve_checkpoint(&reader, &task, &intent),
                    ))
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
                    .and_then(|result| result.map_err(store_error));
                let allowed = decision.is_ok();
                reservation = Some(decision);
                if allowed {
                    Ok(())
                } else {
                    Err(GitError::AccessRevoked)
                }
            },
        );
        if let Some(decision) = reservation {
            let attempt = decision?;
            runtime
                .block_on(store.resolve_checkpoint(&attempt, |task, intent| {
                    if result.is_ok() {
                        Ok(true)
                    } else {
                        inspect(task, intent)
                    }
                }))
                .map_err(store_error)?;
        }
        let result = result.map_err(git_edit_error)?;
        if runtime
            .block_on(store.checkpoint_task(&reader, &run, true))
            .map_err(store_error)?
            != task
        {
            return Err(store_error(StoreError::RunChanged));
        }
        Ok((StatusCode::CREATED, private_json(result)).into_response())
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}

async fn read<T: Serialize + Send + 'static>(
    store: &Store,
    id: &str,
    reader: &ReplayReader,
    load: impl FnOnce(&FsPath, String) -> Result<T, GitError> + Send + 'static,
) -> Result<Response, Response> {
    let task = store
        .checkpoint_task(reader, id, false)
        .await
        .map_err(store_error)?;
    let repo = repository(&task)?;
    let run = id.to_owned();
    let result = tokio::task::spawn_blocking(move || load(&repo, run))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    if store
        .checkpoint_task(reader, id, false)
        .await
        .map_err(store_error)?
        != task
    {
        return Err(store_error(StoreError::RunChanged));
    }
    result.map(private_json).map_err(git_edit_error)
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct HistoryQuery {
    /// Clamped to 1–100.
    #[param(default = 50)]
    limit: Option<u64>,
    /// Full lowercase checkpoint ID from the first page. Requires offset.
    head: Option<String>,
    /// Zero-based position at the pinned head, in decimal digits. Requires head.
    #[serde(default, deserialize_with = "history_offset")]
    #[param(minimum = 0, maximum = 2147483647)]
    offset: Option<u32>,
}

fn history_offset<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    let raw = String::deserialize(d)?;
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(serde::de::Error::custom("invalid checkpoint offset"));
    }
    raw.parse().map(Some).map_err(serde::de::Error::custom)
}

#[derive(Serialize, ToSchema)]
struct CheckpointHistory {
    run_id: String,
    #[schema(required = true)]
    head: Option<String>,
    items: Vec<jewel_git::CommitSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
}

fn history_page(
    repo: &FsPath,
    run_id: String,
    query: HistoryQuery,
) -> Result<CheckpointHistory, GitError> {
    let limit = query.limit.unwrap_or(50).clamp(1, 100) as usize;
    let (head, offset) = match (query.head, query.offset) {
        (None, None) => match checkpoint_head(repo, &run_id) {
            Ok(head) => (head, 0),
            Err(GitError::NotFound) => {
                return Ok(CheckpointHistory {
                    run_id,
                    head: None,
                    items: Vec::new(),
                    next_offset: None,
                })
            }
            Err(e) => return Err(e),
        },
        (Some(head), Some(offset))
            if offset <= i32::MAX as u32 && !head.bytes().any(|c| c.is_ascii_uppercase()) =>
        {
            // A public code revision, or another Run's checkpoint, cannot serve as a cursor.
            jewel_git::verify_checkpoint(repo, &run_id, &head)?;
            (head, offset as usize)
        }
        _ => return Err(GitError::InvalidRef),
    };
    let (items, more) = jewel_git::commit_page(repo, &head, "", offset, limit)?;
    let next_offset = more
        .then_some(offset + limit)
        .filter(|&n| n <= i32::MAX as usize);
    Ok(CheckpointHistory {
        run_id,
        head: Some(head),
        items,
        next_offset,
    })
}

/// Page through this Run's private chain at a fixed checkpoint, newest first.
#[utoipa::path(get, path = "/api/v1/runs/{id}/checkpoints/history", tag = "Runs", operation_id = "checkpoint_history",
    params(HistoryQuery), responses((status = 200, body = CheckpointHistory), (status = 400), (status = 404), (status = 409), (status = 422)))]
pub(super) async fn history(
    State(store): State<Store>,
    Path(id): Path<String>,
    Query(query): Query<HistoryQuery>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    read(&store, &id, &reader, move |repo, run_id| {
        history_page(repo, run_id, query)
    })
    .await
}

#[derive(Serialize, ToSchema)]
struct CheckpointReplay {
    run_id: String,
    commit: String,
    #[schema(value_type = std::collections::BTreeMap<String, String>)]
    files: Bundle,
}

/// Replay the five files of a specific commit on this Run's private chain.
#[utoipa::path(get, path = "/api/v1/runs/{id}/checkpoints/{commit}", tag = "Runs", operation_id = "replay_checkpoint",
    responses((status = 200, body = CheckpointReplay), (status = 400), (status = 404), (status = 409), (status = 422)))]
pub(super) async fn replay(
    State(store): State<Store>,
    Path((id, commit)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    read(&store, &id, &reader, move |repo, run_id| {
        jewel_git::verify_checkpoint(repo, &run_id, &commit)?;
        let files = FILES
            .into_iter()
            .map(|path| {
                Ok((
                    path.into(),
                    read_blob(repo, &commit, path, 4 * 1024 * 1024)?,
                ))
            })
            .collect::<Result<Bundle, GitError>>()?;
        Ok(CheckpointReplay {
            run_id,
            commit,
            files,
        })
    })
    .await
}
