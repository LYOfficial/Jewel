// SPDX-License-Identifier: GPL-3.0-or-later
//! Administrator-confirmed automatic merges. The pool never trusts a check
//! supplied by a proposed workflow or a verdict on a different base.
use super::*;
use jewel_store::Candidate;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirmation {
    confirm: bool,
    command: Vec<String>,
    #[serde(default)]
    held: bool,
}

pub(super) async fn confirm(
    State(store): State<Store>,
    Path(run): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Confirmation>,
) -> Result<StatusCode, Response> {
    let actor = superadmin_id(&store, &headers).await?;
    if !input.confirm {
        return Err(store_error(StoreError::InvalidValue(
            "explicit confirmation required".into(),
        )));
    }
    store
        .confirm_auto_merge(&run, &actor, &input.command, input.held)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::CREATED)
}

pub(super) async fn configuration(
    State(store): State<Store>,
    Path(run): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Response> {
    superadmin_id(&store, &headers).await?;
    store.run(&run).await.map_err(store_error)?;
    let config = store
        .auto_merge_configuration(&run)
        .await
        .map_err(store_error)?;
    Ok(Json(json!({"configuration":config})))
}

pub(super) async fn status(
    State(store): State<Store>,
    Path(pr): Path<String>,
) -> Result<Json<serde_json::Value>, Response> {
    let Some((run, held, state)) = store.pool_run(&pr).await.map_err(store_error)? else {
        return Ok(Json(json!({"run_id":null,"candidate":null})));
    };
    let candidate = match store.merge_candidate(&pr).await {
        Ok(item) => Some(item),
        Err(StoreError::NotFound) => None,
        Err(error) => return Err(store_error(error)),
    };
    Ok(Json(
        json!({"run_id":run,"state":state,"held":held,"candidate":candidate}),
    ))
}

pub(super) async fn allow_manual_job(store: &Store, id: &str) -> Result<(), Response> {
    if store.required_job(id).await.map_err(store_error)? {
        return Err(store_error(StoreError::InvalidTransition(
            "platform check: use /retest on the PR".into(),
        )));
    }
    Ok(())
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
    let (pr, dir, source, target) = pull_request_heads(store, &c.pr_id)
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
    StoreError::InvalidTransition(error.to_string())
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
            .await
            .with_context(|| format!("merge attempt {attempt}"));
        if startup {
            result?;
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
