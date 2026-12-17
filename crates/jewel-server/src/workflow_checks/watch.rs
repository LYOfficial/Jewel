// SPDX-License-Identifier: GPL-3.0-or-later
//! Sample both ordinary PR heads, including changes made outside receive-pack.
//! Only the explicitly approved target definition may create jobs.
use super::*;
use jewel_store::pr_watches::{Scan, Watch};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    #[serde(default)]
    expected_revision: i64,
    run_id: String,
    path: String,
    source_oid: String,
    target_oid: String,
}

fn human(auth: &server_access::Session) -> Result<(), Response> {
    if auth.as_ref().is_none_or(|u| u.user.kind != "human") {
        return Err(store_error(StoreError::Forbidden));
    }
    Ok(())
}

pub(crate) async fn get_watch(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
) -> Result<Json<serde_json::Value>, Response> {
    human(&auth)?;
    Ok(Json(
        json!({"watch":store.pr_watch(&id).await.map_err(store_error)?}),
    ))
}

pub(crate) async fn stop(
    State(store): State<Store>,
    Path((pr, id)): Path<(String, String)>,
    auth: server_access::Session,
) -> Result<Json<serde_json::Value>, Response> {
    human(&auth)?;
    store.stop_pr_watch(&pr, &id).await.map_err(store_error)?;
    Ok(Json(json!({"stopped":true})))
}

struct Definition {
    digest: String,
    plan: Option<CheckPlan>,
}

fn definition(
    snapshot: &Snapshot,
    path: &str,
    expected: Option<&str>,
) -> Result<Option<Definition>, GitError> {
    if !snapshot.files()?.iter().any(|p| p == path) {
        return Ok(None);
    }
    let text = read_blob(&snapshot.repo, &snapshot.target, path, 256 * 1024)?;
    let digest = hex::encode(Sha256::digest(&text));
    if expected.is_some_and(|d| d != digest) {
        return Ok(None);
    }
    let changes =
        jewel_git::pull_request_paths(&snapshot.repo, &snapshot.target, &snapshot.source)?;
    let Ok(plan) = snapshot.plan_definition(path, &changes, &text) else {
        return Ok(None);
    };
    if branch_head(&snapshot.repo, &snapshot.pr.source_branch)? != snapshot.source
        || branch_head(&snapshot.repo, &snapshot.pr.target_branch)? != snapshot.target
    {
        return Err(GitError::CasRejected);
    }
    Ok(Some(Definition { digest, plan }))
}

pub(crate) async fn start(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    Json(body): Json<Input>,
) -> Result<impl IntoResponse, Response> {
    human(&auth)?;
    let member = server_access::member(&auth);
    if let Some(user) = member {
        store
            .check_run_server(&body.run_id, &user.user.id, None, false)
            .await
            .map_err(store_error)?;
    }
    let snapshot = Snapshot::load(&store, &id).await?;
    if snapshot.pr.source_branch.starts_with("agent/")
        || snapshot.pr.state != "open"
        || snapshot.pr.edit_revision != body.expected_revision
        || snapshot.source != body.source_oid
        || snapshot.target != body.target_oid
    {
        return Err(git_edit_error(GitError::CasRejected));
    }
    let (pr, body, digest) = tokio::task::spawn_blocking(move || {
        let def = definition(&snapshot, &body.path, None)
            .map_err(git_edit_error)?
            .ok_or_else(|| git_edit_error(GitError::CasRejected))?;
        Ok((snapshot.pr, body, def.digest))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())??;
    let watch = store
        .watch_pr(&pr, &body.run_id, &body.path, &digest, member.is_some())
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(watch)))
}

async fn scan(store: &Store, watch: &Watch) -> Result<()> {
    let Ok(snapshot) = Snapshot::load(store, &watch.pr_id).await else {
        return Ok(store.finish_pr_scan(watch, Scan::Unavailable).await?);
    };
    if snapshot.pr.state != "open"
        || snapshot.pr.source_branch != watch.source_branch
        || snapshot.pr.target_branch != watch.target_branch
    {
        return Ok(store.finish_pr_scan(watch, Scan::Changed).await?);
    }
    if watch.source_oid.as_ref() == Some(&snapshot.source)
        && watch.target_oid.as_ref() == Some(&snapshot.target)
    {
        return Ok(store.finish_pr_scan(watch, Scan::Unchanged).await?);
    }
    let path = watch.path.clone();
    let digest = watch.digest.clone();
    let (result, source, target) = tokio::task::spawn_blocking(move || {
        (
            definition(&snapshot, &path, Some(&digest)),
            snapshot.source,
            snapshot.target,
        )
    })
    .await?;
    let scan = match result {
        Err(GitError::ChangedPathLimit | GitError::WorkflowFileLimit) => Scan::Limited,
        Err(GitError::CasRejected) => Scan::Superseded,
        Err(_) => Scan::Unavailable,
        Ok(None) => Scan::Changed,
        Ok(Some(Definition { plan: None, .. })) => Scan::Filtered(&source, &target),
        Ok(Some(Definition {
            plan: Some((check, rows)),
            ..
        })) => {
            let jobs = WorkflowBatch::inputs(&watch.run_id, &watch.path, &rows, "presubmit", None);
            return Ok(store
                .finish_pr_scan(watch, Scan::Matched(&check, &jobs))
                .await?);
        }
    };
    Ok(store.finish_pr_scan(watch, scan).await?)
}

pub(crate) async fn scheduler(store: Store) {
    let holder = uuid::Uuid::now_v7().to_string();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let watches = match store.due_pr_watches().await {
            Ok(w) if !w.is_empty() => w,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(%error,"cannot read PR watches");
                continue;
            }
        };
        if !store
            .acquire_scheduler_lease("pr_watches", &holder, 30)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        for watch in watches {
            if let Err(error) = scan(&store, &watch).await {
                tracing::warn!(%error,watch=%watch.id,"cannot check watched PR");
                if let Err(error) = store.finish_pr_scan(&watch, Scan::Unavailable).await {
                    tracing::warn!(%error,watch=%watch.id,"cannot record failed PR scan");
                }
            }
        }
    }
}
