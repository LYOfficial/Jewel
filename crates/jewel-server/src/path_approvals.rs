// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::{MergePaths, PathPolicy};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    revision: i64,
    rules: String,
}

pub(super) async fn get_policy(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<PathPolicy>, Response> {
    superadmin_id(&store, &headers).await?;
    store
        .path_policy(&owner, &repo)
        .await
        .map(Json)
        .map_err(store_error)
}

pub(super) async fn set_policy(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Update>,
) -> Result<Json<PathPolicy>, Response> {
    let actor = superadmin_id(&store, &headers).await?;
    store
        .set_path_policy(&owner, &repo, &actor, input.revision, &input.rules)
        .await
        .map(Json)
        .map_err(|err| match err {
            StoreError::Conflict => (
                StatusCode::CONFLICT,
                Json(json!({"error":"path_policy_changed"})),
            )
                .into_response(),
            other => store_error(other),
        })
}

pub(super) fn evidence(repo: &FsPath, target: &str, tree: &str) -> Result<MergePaths, GitError> {
    let paths = jewel_git::merge_paths(repo, target, tree)?;
    let target_rules = jewel_git::owners_file(repo, target)?;
    let merged_rules = if paths
        .iter()
        .any(|p| p == ".jewel/owners" || p.starts_with(".jewel/owners/"))
    {
        jewel_git::owners_file(repo, tree)?
    } else {
        String::new()
    };
    Ok(MergePaths {
        paths,
        target_rules,
        merged_rules,
    })
}

pub(super) async fn preview(
    store: &Store,
    id: &str,
    repo: PathBuf,
    diff: &jewel_git::DiffSummary,
) -> Result<serde_json::Value, StoreError> {
    // merge-tree --write-tree creates objects even for a read-only diff request.
    if data_disk::publish(&repo).is_err() {
        return Ok(json!({"invalid":true,"error":"git_storage_full"}));
    }
    let source = diff.source_branch.clone();
    let target = diff.target_branch.clone();
    let source_oid = diff.source_oid.clone();
    let target_oid = diff.target_oid.clone();
    let result = tokio::task::spawn_blocking(move || {
        let tree = jewel_git::merge_tree(&repo, &source, &target, &source_oid, &target_oid)?;
        evidence(&repo, &target_oid, &tree)
    })
    .await;
    let paths = match result {
        Ok(Ok(paths)) => paths,
        Ok(Err(GitError::MergeConflict(_))) => return Ok(json!({"conflict":true})),
        _ => return Ok(json!({"invalid":true})),
    };
    match store
        .path_approvals(id, &diff.source_oid, &diff.target_oid, &paths)
        .await
    {
        Ok(items) => Ok(json!({"items":items})),
        Err(StoreError::InvalidValue(_)) => Ok(json!({"invalid":true})),
        Err(other) => Err(other),
    }
}

pub(super) async fn merge(
    store: &Store,
    pr: jewel_store::PullRequestRecord,
    repo: PathBuf,
    source: String,
    target: String,
    session: Option<&str>,
) -> Result<jewel_store::PullRequestRecord, StoreError> {
    // Compute once outside SQLite's write lock. Publish this same tree under
    // dual-ref CAS; conflicts must still enter the existing Run conflict flow.
    let (pr, repo, source, target, tree, paths) = tokio::task::spawn_blocking(move || {
        data_disk::journal(&repo)?;
        let tree = jewel_git::merge_tree(
            &repo,
            &pr.source_branch,
            &pr.target_branch,
            &source,
            &target,
        );
        let paths = match &tree {
            Ok(tree) => evidence(&repo, &target, tree)
                .map_err(|_| StoreError::InvalidTransition("path policy unavailable".into()))?,
            Err(GitError::MergeConflict(_)) => MergePaths {
                paths: vec![],
                target_rules: String::new(),
                merged_rules: String::new(),
            },
            Err(e) => return Err(StoreError::InvalidTransition(e.to_string())),
        };
        Ok((pr, repo, source, target, tree, paths))
    })
    .await
    .map_err(|_| StoreError::Conflict)??;
    let attempt = store
        .prepare_checked(
            (&pr.id, pr.edit_revision, session),
            &source,
            &target,
            None,
            &paths,
            || {
                let tree = tree.map_err(|err| match err {
                    GitError::MergeConflict(paths) => StoreError::MergeConflict(paths),
                    other => StoreError::InvalidTransition(other.to_string()),
                })?;
                merge_pool::prepare(&repo, &pr.title, &source, &target, &tree)
            },
        )
        .await?;
    merge_pool::publish(store, &attempt).await?;
    store.pull_request(&pr.id).await
}
