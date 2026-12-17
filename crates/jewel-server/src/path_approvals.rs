// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::{MergePaths, PathPolicy};

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = PathPolicyUpdate)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    revision: i64,
    /// One pattern and @username per line. Empty text clears the platform policy.
    rules: String,
}

/// Read the platform path approval policy as a superadmin.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/path-approvals", tag = "Pull requests",
    responses((status = 200, body = PathPolicy), (status = 404)))]
pub(super) async fn get_policy(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    store
        .path_policy(&owner, &repo, server_access::admin(&auth, &headers)?)
        .await
        .map(receipt)
        .map_err(store_error)
}

fn receipt(policy: PathPolicy) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(policy)).into_response()
}

/// Replace the platform policy at the reviewed revision as a superadmin.
#[utoipa::path(put, path = "/api/v1/repositories/{owner}/{repo}/path-approvals", tag = "Pull requests", request_body = Update,
    responses((status = 200, body = PathPolicy), (status = 400, description = "Invalid rules or reviewer"),
        (status = 404), (status = 409, description = "Policy changed or merge in progress"),
        (status = 413, description = "Body exceeds 256 KiB"), (status = 422)))]
pub(super) async fn set_policy(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Update>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .set_path_policy(&owner, &repo, session, input.revision, &input.rules)
        .await
        .map(receipt)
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

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
#[schema(as = PathApprovalPreview)]
pub(super) enum Preview {
    Ready {
        items: Vec<jewel_store::PathApproval>,
    },
    Conflict {
        conflict: bool,
        paths: Vec<String>,
    },
    Invalid {
        invalid: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'static str>,
    },
}

pub(super) async fn preview(
    store: &Store,
    id: &str,
    repo: PathBuf,
    diff: &jewel_git::DiffSummary,
) -> Result<Preview, StoreError> {
    // merge-tree --write-tree creates objects even for a read-only diff request.
    if data_disk::publish(&repo).is_err() {
        return Ok(Preview::Invalid {
            invalid: true,
            error: Some("git_storage_full"),
        });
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
        Ok(Err(GitError::MergeConflict(paths))) => {
            return Ok(Preview::Conflict {
                conflict: true,
                paths,
            })
        }
        _ => {
            return Ok(Preview::Invalid {
                invalid: true,
                error: None,
            })
        }
    };
    match store
        .path_approvals(id, &diff.source_oid, &diff.target_oid, &paths)
        .await
    {
        Ok(items) => Ok(Preview::Ready { items }),
        Err(StoreError::InvalidValue(_)) => Ok(Preview::Invalid {
            invalid: true,
            error: None,
        }),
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
    method: MergeMethod,
) -> Result<jewel_store::PullRequestRecord, StoreError> {
    // Compute once outside SQLite's write lock. Publish this same tree under
    // dual-ref CAS; conflicts must still enter the existing Run conflict flow.
    static REPLAYS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let slot = if method == MergeMethod::Rebase {
        Some(
            REPLAYS
                .try_acquire()
                .map_err(|_| StoreError::InvalidTransition("rebase_busy".into()))?,
        )
    } else {
        None
    };
    let (pr, source, target, prepared, paths) = tokio::task::spawn_blocking(move || {
        let _slot = slot;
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
        let prepared = match tree {
            Err(GitError::MergeConflict(paths)) => Err(StoreError::MergeConflict(paths)),
            Err(other) => return Err(StoreError::InvalidTransition(other.to_string())),
            Ok(tree) if method == MergeMethod::Merge => {
                merge_pool::prepare(&repo, &pr.title, &source, &target, &tree)
            }
            Ok(tree) => jewel_git::prepare_linear(
                &repo,
                method,
                &source,
                &target,
                &tree,
                &pr.title,
                data_disk::publish,
            )
            .map(|merge_oid| jewel_store::PreparedMerge {
                method,
                tree_oid: tree,
                merge_oid,
            })
            .map_err(|error| match error {
                GitError::StorageFull => StoreError::GitStorageFull,
                GitError::MergeConflict(paths) => StoreError::MergeConflict(paths),
                GitError::RebaseUnavailable => StoreError::RebaseUnavailable,
                other => StoreError::InvalidTransition(other.to_string()),
            }),
        };
        Ok((pr, source, target, prepared, paths))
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
            || prepared,
        )
        .await?;
    merge_pool::publish(store, &attempt).await?;
    store.read_pull(&pr.id, session).await
}
