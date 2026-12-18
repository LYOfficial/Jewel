// SPDX-License-Identifier: GPL-3.0-or-later
//! Administrator-confirmed automatic merges. The pool never trusts a check
//! supplied by a proposed workflow or a verdict on a different base.
use super::*;
use jewel_store::Candidate;

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = AutoMergeConfirmation)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirmation {
    confirm: bool,
    #[schema(min_items = 1, max_items = 64)]
    command: Vec<String>,
    #[serde(default)]
    held: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
struct AutoMergeReceipt {
    run_id: String,
    #[schema(required = true)]
    configuration: Option<jewel_store::AutoMergeConfig>,
}

/// Pin the required presubmit once, before dispatch, using a human superadmin session.
#[utoipa::path(post, path = "/api/v1/runs/{id}/auto-merge", operation_id = "confirm_auto_merge", tag = "Pull requests", request_body = Confirmation,
    responses((status = 201, body = AutoMergeReceipt), (status = 400), (status = 409), (status = 413), (status = 422)))]
pub(super) async fn confirm(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Confirmation>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    if !input.confirm {
        return Err(store_error(StoreError::InvalidValue(
            "explicit confirmation required".into(),
        )));
    }
    let config = store
        .confirm_auto_merge(&run, session, &input.command, input.held)
        .await
        .map_err(store_error)?;
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(AutoMergeReceipt {
            run_id: run,
            configuration: Some(config),
        }),
    ))
}

/// Read the pinned command and current hold flag as a human superadmin.
#[utoipa::path(get, path = "/api/v1/runs/{id}/auto-merge", operation_id = "auto_merge_configuration", tag = "Pull requests",
    responses((status = 200, body = AutoMergeReceipt), (status = 404)))]
pub(super) async fn configuration(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let config = store
        .auto_merge_configuration(&run, server_access::admin(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(AutoMergeReceipt {
            run_id: run,
            configuration: config,
        }),
    ))
}

/// Read this pull request's queue binding and current candidate in one snapshot.
#[utoipa::path(get, path = "/api/v1/pull-requests/{id}/merge-pool", operation_id = "merge_pool_status", tag = "Pull requests",
    responses((status = 200, body = jewel_store::MergePoolStatus), (status = 404)))]
pub(super) async fn status(
    State(store): State<Store>,
    Path(pr): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let pool = store
        .merge_pool_status(&pr, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(pool)))
}

pub(super) async fn scheduler(store: Store) {
    let holder = uuid::Uuid::now_v7().to_string();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !store
            .acquire_scheduler_lease("merge-pool", &holder, 10)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        if let Err(error) = reconcile(&store, false).await {
            tracing::warn!(%error,"pending merge reconciliation failed");
        }
        let candidates = match store.merge_candidates().await {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(%error,"merge queue unavailable");
                continue;
            }
        };
        for candidate in candidates {
            if let Err(error) = advance(&store, &candidate).await {
                tracing::warn!(run=%candidate.run_id,%error,"merge check deferred");
            }
        }
    }
}

fn allowed(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !path.chars().any(char::is_control)
        && lower.split('/').all(|part| {
            !part.starts_with('.')
                && !part.starts_with("dockerfile")
                && !part.ends_with(".lock")
                && !part.starts_with("requirements")
                && !matches!(
                    part,
                    "agents.md"
                        | "codeowners"
                        | "owners"
                        | "cargo.toml"
                        | "pyproject.toml"
                        | "go.mod"
                        | "go.sum"
                        | "package.json"
                        | "package-lock.json"
                        | "pnpm-lock.yaml"
                        | "makefile"
                        | "compose.yml"
                        | "compose.yaml"
                        | "docker-compose.yml"
                        | "docker-compose.yaml"
                        | "deploy"
                        | "workflows"
                )
        })
}

fn checked_tree(
    repo: &FsPath,
    pr: &jewel_store::PullRequestRecord,
    source: &str,
    target: &str,
) -> Result<String, GitError> {
    let tree = jewel_git::merge_tree(repo, &pr.source_branch, &pr.target_branch, source, target)?;
    let mut remaining = 256 * 1024;
    for path in jewel_git::changed_text_paths(repo, target, &tree)? {
        if !allowed(&path) {
            return Err(GitError::InvalidPath);
        }
        let content = read_blob(repo, &tree, &path, remaining)?;
        if content.contains('\0') || jewel_agent_bridge::sensitive(&content, &[]) {
            return Err(GitError::NotText);
        }
        remaining -= content.len();
    }
    Ok(tree)
}

async fn advance(store: &Store, c: &Candidate) -> Result<()> {
    if matches!(c.job_state.as_deref(), Some("queued" | "running")) {
        return Ok(());
    }
    let (pr, dir, source, target) = inspect_pull_heads(store.pull_request(&c.pr_id).await?)
        .await
        .map_err(|_| anyhow::anyhow!("missing PR branch"))?;
    if source != c.source_oid {
        store.block_candidate(c, None).await?;
        return Ok(());
    }
    if target != c.target_oid {
        store.refresh_candidate(c, &target).await?;
        return Ok(());
    }
    // Capacity pressure is transient. Keep the candidate eligible for a later pass.
    if data_disk::publish(&dir).is_err() {
        return Ok(());
    }
    let (pr, dir, result) = tokio::task::spawn_blocking(move || {
        let result = checked_tree(&dir, &pr, &source, &target);
        (pr, dir, result)
    })
    .await?;
    let tree = match result {
        Ok(tree) => tree,
        Err(GitError::CasRejected) => return Ok(()),
        Err(GitError::MergeConflict(paths)) => {
            store.block_candidate(c, Some(paths)).await?;
            return Ok(());
        }
        Err(_) => {
            store.block_candidate(c, None).await?;
            return Ok(());
        }
    };
    if c.job_id.is_none() {
        store.schedule_presubmit(c, &tree).await?;
    } else if c.job_state.as_deref() == Some("succeeded") && c.tree_oid.as_ref() == Some(&tree) {
        let target = c.target_oid.clone();
        let (dir, tree, paths) = tokio::task::spawn_blocking(move || {
            let paths = path_approvals::evidence(&dir, &target, &tree);
            (dir, tree, paths)
        })
        .await?;
        let Ok(paths) = paths else {
            return Ok(store.block_candidate(c, None).await?);
        };
        let result = store
            .prepare_checked(
                (&pr.id, pr.edit_revision, None),
                &c.source_oid,
                &c.target_oid,
                Some(&tree),
                &paths,
                || prepare(&dir, &pr.title, &c.source_oid, &c.target_oid, &tree),
            )
            .await;
        match result {
            Ok(attempt) => publish(store, &attempt).await?,
            Err(StoreError::PathApprovalRequired) => (),
            Err(StoreError::InvalidValue(_)) => store.block_candidate(c, None).await?,
            Err(other) => return Err(other.into()),
        }
    } else {
        store.block_candidate(c, None).await?;
    }
    Ok(())
}

fn git_error(error: GitError) -> StoreError {
    StoreError::InvalidTransition(api_error::git(&error))
}

pub(super) fn prepare(
    dir: &FsPath,
    title: &str,
    source: &str,
    target: &str,
    tree: &str,
) -> Result<jewel_store::PreparedMerge, StoreError> {
    data_disk::journal(dir)?;
    Ok(jewel_store::PreparedMerge {
        method: MergeMethod::Merge,
        tree_oid: tree.into(),
        merge_oid: jewel_git::prepare_merge(dir, source, target, tree, title).map_err(git_error)?,
    })
}

fn inspect(dir: &FsPath, m: &jewel_store::MergeIntent) -> Result<bool, StoreError> {
    jewel_git::reconcile_merge(
        dir,
        (&m.attempt, m.method),
        &m.target_branch,
        &m.merge_oid,
        &m.tree_oid,
        &m.source_oid,
        &m.target_oid,
    )
    .map_err(git_error)
}

pub(super) async fn publish(store: &Store, attempt: &str) -> Result<(), StoreError> {
    let mut full = false;
    let published = store
        .resolve_merge(attempt, false, |m| {
            let dir = browse_repository_path(&m.owner, &m.repository)
                .map_err(|_| StoreError::NotFound)?;
            if data_disk::publish(&dir).is_err() {
                // Resolve the intent as aborted before writing any Git evidence.
                full = true;
                return Ok(false);
            }
            jewel_git::arm_merge(&dir, attempt, &m.target_oid).map_err(git_error)?;
            match jewel_git::publish_merge(
                &dir,
                (&m.source_branch, &m.target_branch),
                &m.source_oid,
                &m.target_oid,
                &m.merge_oid,
                Some((attempt, m.method)),
                data_disk::publish,
            ) {
                Ok(()) => Ok(true),
                Err(GitError::StorageFull) => {
                    let observed = inspect(&dir, m)?;
                    full = !observed;
                    Ok(observed)
                }
                Err(_) => inspect(&dir, m),
            }
        })
        .await?;
    if full {
        return Err(StoreError::GitStorageFull);
    }
    if !published {
        return Err(git_error(GitError::CasRejected));
    }
    Ok(())
}

pub(super) async fn reconcile(store: &Store, startup: bool) -> Result<()> {
    for attempt in store.pending_merges(startup).await? {
        let result = store
            .resolve_merge(&attempt, true, |m| {
                let dir = browse_repository_path(&m.owner, &m.repository)
                    .map_err(|_| StoreError::NotFound)?;
                inspect(&dir, m)
            })
            .await;
        if matches!(result, Err(StoreError::CorruptRunState)) {
            tracing::warn!(%attempt, "verified merge awaiting Run repair");
        } else if startup {
            result.with_context(|| format!("merge attempt {attempt}"))?;
        } else if let Err(error) = result {
            tracing::warn!(%attempt, %error,"cannot reconcile merge");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protect_policy_and_dependency_paths_in_subdirectories() {
        for path in [
            ".jewel/jewel.yml",
            "nested/.github/workflows/ci.yml",
            "service/Dockerfile.release",
            "App/Cargo.toml",
            "src/package-lock.json",
            "web/AGENTS.md",
            "app/requirements-dev.txt",
        ] {
            assert!(!allowed(path), "{path}");
        }
        assert!(allowed("src/health.py"));
    }
}
