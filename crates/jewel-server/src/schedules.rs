// SPDX-License-Identifier: GPL-3.0-or-later
//! Only a human administrator can authorize an exact workflow definition.
use super::*;
use jewel_store::WorkflowSchedule;
use sha2::{Digest, Sha256};
use workflow_dispatch::Target;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestBody {
    branch: String,
    revision: String,
    path: String,
}

struct Plan {
    cron: String,
    digest: String,
    rows: Vec<WorkflowRow>,
}

fn plan(target: &Target, path: &str) -> Result<Option<Plan>, String> {
    let (workflow, text) = target.definition(path)?;
    let Some(cron) = workflow.triggers.as_ref().and_then(|t| t.cron()) else {
        return Ok(None);
    };
    let batch = uuid::Uuid::now_v7().to_string();
    let rows = workflow_rows(
        &workflow,
        path,
        &[],
        Some((&batch, &target.branch, &target.revision)),
    )?;
    Ok(Some(Plan {
        cron: cron.to_owned(),
        digest: hex::encode(Sha256::digest(text)),
        rows,
    }))
}

pub(super) fn authorized(auth: &server_access::Session) -> bool {
    auth.as_ref()
        .is_some_and(|u| u.is_superadmin && u.user.kind == "human")
}

pub(super) async fn list(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
) -> Result<Json<serde_json::Value>, Response> {
    if !authorized(&auth) {
        return Err(store_error(StoreError::Forbidden));
    }
    store.run(&run).await.map_err(store_error)?;
    let schedules = store.schedules(&run).await.map_err(store_error)?;
    // Keep stop available even if the branch is gone or discovery fails.
    let Ok(target) = Target::load(&store, &run).await else {
        return Ok(Json(
            json!({"schedules":schedules,"items":[],"unavailable":true}),
        ));
    };
    tokio::task::spawn_blocking(move || {
        let mut items = Vec::new();
        for path in &target.files {
            match plan(&target,path) {
                Ok(Some(p))=>items.push(json!({"path":path,"cron":p.cron,"jobs":p.rows.len()})),
                Ok(None)=>(),
                Err(reason)=>items.push(json!({"path":path,"reason":reason})),
            }
        }
        Json(json!({"branch":target.branch,"revision":target.revision,"items":items,"schedules":schedules}))
    }).await.map_err(|_|StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(super) async fn start(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(body): Json<RequestBody>,
) -> Result<impl IntoResponse, Response> {
    if !authorized(&auth) {
        return Err(store_error(StoreError::Forbidden));
    }
    let target = Target::load(&store, &run).await?;
    if body.branch != target.branch || body.revision != target.revision {
        return Err(git_edit_error(GitError::CasRejected));
    }
    if !target.files.contains(&body.path) {
        return Err(store_error(StoreError::NotFound));
    }
    let (body, p) = tokio::task::spawn_blocking(move || {
        let p = plan(&target, &body.path)
            .map_err(|e| store_error(StoreError::InvalidValue(e)))?
            .ok_or_else(|| store_error(StoreError::InvalidValue("event_mismatch".into())))?;
        if branch_head(&target.repo, &target.branch).map_err(git_edit_error)? != target.revision {
            return Err(git_edit_error(GitError::CasRejected));
        }
        Ok((body, p))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())??;
    let timer = store
        .start_schedule(
            &run,
            &body.branch,
            &body.revision,
            &body.path,
            &p.cron,
            &p.digest,
        )
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(timer)))
}

pub(super) async fn stop(
    State(store): State<Store>,
    Path((run, id)): Path<(String, String)>,
    auth: server_access::Session,
) -> Result<Json<serde_json::Value>, Response> {
    if !authorized(&auth) {
        return Err(store_error(StoreError::Forbidden));
    }
    store.stop_schedule(&run, &id).await.map_err(store_error)?;
    Ok(Json(json!({"stopped":true})))
}

async fn tick(store: &Store, timer: &WorkflowSchedule) -> Result<()> {
    let Ok(target) = Target::load(store, &timer.run_id).await else {
        return Ok(store.fire_schedule(timer, None).await?);
    };
    if target.branch != timer.branch || !target.files.contains(&timer.path) {
        return Ok(store.fire_schedule(timer, None).await?);
    }
    let path = timer.path.clone();
    let (revision, graph) = tokio::task::spawn_blocking(move || {
        let graph = plan(&target, &path).ok().flatten();
        (target.revision, graph)
    })
    .await?;
    if let Some(p) = graph.filter(|p| p.digest == timer.digest && p.cron == timer.cron) {
        let jobs = WorkflowBatch::inputs(&timer.run_id, &timer.path, &p.rows, "periodic", None);
        store.fire_schedule(timer, Some((&revision, &jobs))).await?;
    } else {
        store.fire_schedule(timer, None).await?;
    }
    Ok(())
}

pub(super) async fn scheduler(store: Store) {
    let holder = uuid::Uuid::now_v7().to_string();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let timers = match store.due_schedules().await {
            Ok(timers) if !timers.is_empty() => timers,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(%error,"cannot read workflow schedules");
                continue;
            }
        };
        if !store
            .acquire_scheduler_lease("schedules", &holder, 30)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        for timer in timers {
            if let Err(error) = tick(&store, &timer).await {
                tracing::warn!(%error,schedule=%timer.id,"cannot commit scheduled workflow");
            }
        }
    }
}
