// SPDX-License-Identifier: GPL-3.0-or-later
//! Only a human administrator can authorize an exact workflow definition.
use super::*;
use jewel_store::{WorkflowPin, WorkflowSchedule};
use sha2::{Digest, Sha256};
use workflow_dispatch::{Target, WorkflowStopped};

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ScheduleRequest)]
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

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum ScheduleCandidate {
    Ready {
        path: String,
        cron: String,
        jobs: usize,
    },
    Invalid {
        path: String,
        reason: String,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum SchedulePreview {
    Available {
        branch: String,
        revision: String,
        items: Vec<ScheduleCandidate>,
        schedules: Vec<WorkflowSchedule>,
    },
    Unavailable {
        unavailable: bool,
        items: Vec<ScheduleCandidate>,
        schedules: Vec<WorkflowSchedule>,
    },
}

/// Preview UTC timers and list existing schedules even if Git is unavailable.
#[utoipa::path(get, path = "/api/v1/runs/{id}/schedules", operation_id = "list_schedules", tag = "Workflows",
    responses((status = 200, body = SchedulePreview), (status = 404, description = "Unknown Run")))]
pub(super) async fn list(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let found = Target::discover(&store, &run, |target, path| match plan(target, path) {
        Ok(Some(p)) => Some(ScheduleCandidate::Ready {
            path: path.into(),
            cron: p.cron,
            jobs: p.rows.len(),
        }),
        Ok(None) => None,
        Err(reason) => Some(ScheduleCandidate::Invalid {
            path: path.into(),
            reason,
        }),
    })
    .await?;
    let schedules = store.schedules(&run, session).await.map_err(store_error)?;
    let preview = match found {
        Some((target, items)) => SchedulePreview::Available {
            branch: target.branch,
            revision: target.revision,
            items,
            schedules,
        },
        None => SchedulePreview::Unavailable {
            unavailable: true,
            items: vec![],
            schedules,
        },
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(preview)))
}

/// Enable a reviewed timer on the exact default-branch revision.
#[utoipa::path(post, path = "/api/v1/runs/{id}/schedules", operation_id = "enable_schedule", tag = "Workflows",
    request_body = RequestBody, responses((status = 201, body = WorkflowSchedule),
        (status = 400, description = "Invalid workflow or event"), (status = 404, description = "Run, branch or file missing"),
        (status = 409, description = "Stale revision or existing timer"), (status = 413, description = "Request or workflow limit exceeded"),
        (status = 422, description = "Invalid fields or Git read failed")))]
pub(super) async fn start(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(body): Json<RequestBody>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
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
            session,
            WorkflowPin {
                branch: &body.branch,
                revision: &body.revision,
                path: &body.path,
                digest: &p.digest,
            },
            &p.cron,
        )
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(timer)))
}

/// Remove one exact timer without cancelling previous jobs.
#[utoipa::path(post, path = "/api/v1/runs/{id}/schedules/{schedule}/stop", operation_id = "stop_schedule", tag = "Workflows",
    responses((status = 200, body = WorkflowStopped), (status = 404, description = "Unknown timer for this Run")))]
pub(super) async fn stop(
    State(store): State<Store>,
    Path((run, id)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Json<WorkflowStopped>, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .stop_schedule(&run, session, &id)
        .await
        .map_err(store_error)?;
    Ok(Json(WorkflowStopped { stopped: true }))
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
