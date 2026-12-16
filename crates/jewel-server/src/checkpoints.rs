// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_agent_bridge::{canonical_bundle, Bundle, FILES};

#[derive(Deserialize)]
struct File {
    path: String,
    content: String,
}

#[derive(Deserialize)]
pub(super) struct Append {
    files: Vec<File>,
    business_commit: String,
    expected_commit: Option<String>,
}

async fn repository(store: &Store, id: &str) -> Result<PathBuf, Response> {
    let task = store.task_for_run(id).await.map_err(store_error)?;
    browse_repository_path(&task.repository_owner, &task.repository_name)
        .map_err(IntoResponse::into_response)
}

pub(super) async fn append(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(input): Json<Append>,
) -> Result<Response, Response> {
    if input.files.len() != FILES.len() {
        return Err(git_edit_error(GitError::InvalidValue(
            "expected five checkpoint files".into(),
        )));
    }
    let repo = repository(&store, &id).await?;
    let mut secrets = Vec::new();
    for model in store.run_models(&id).await.map_err(store_error)? {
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
    let run = id.clone();
    let revision = input.business_commit;
    let business = revision.clone();
    let (result, redactions) = tokio::task::spawn_blocking(move || {
        let files = input
            .files
            .into_iter()
            .map(|f| (f.path, f.content))
            .collect();
        let bundle = canonical_bundle(&run, &business, &files, &secrets)
            .map_err(|e| GitError::InvalidValue(e.into()))?;
        let manifest: serde_json::Value = serde_json::from_str(&bundle["manifest.json"])
            .map_err(|_| GitError::InvalidValue("invalid manifest".into()))?;
        let files = bundle
            .into_iter()
            .map(|(path, content)| FileChange {
                path,
                content: Some(content),
                previous_path: None,
            })
            .collect::<Vec<_>>();
        data_disk::changes(&repo, &files)?;
        let result = append_checkpoint_checked(
            &repo,
            &run,
            &business,
            &files,
            &format!("Checkpoint for {business}"),
            input.expected_commit.as_deref(),
            data_disk::publish,
        )?;
        Ok((result, manifest["redactions"].clone()))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(git_edit_error)?;
    let event = json!({"kind":"checkpoint.appended","run_id":id,"business_commit":revision,"checkpoint":result.commit_id,"redactions":redactions});
    store
        .record_checkpoint(&id, &event.to_string())
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(result)).into_response())
}

pub(super) async fn replay(
    State(store): State<Store>,
    Path((id, commit)): Path<(String, String)>,
) -> Result<Response, Response> {
    let repo = repository(&store, &id).await?;
    let files = tokio::task::spawn_blocking(move || {
        jewel_git::verify_checkpoint(&repo, &id, &commit)?;
        FILES
            .into_iter()
            .map(|path| {
                Ok((
                    path.into(),
                    read_blob(&repo, &commit, path, 4 * 1024 * 1024)?,
                ))
            })
            .collect::<Result<Bundle, GitError>>()
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(git_edit_error)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"files":files})),
    )
        .into_response())
}
