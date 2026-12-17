// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit and agent-start workflows pinned to a default-branch snapshot.
use super::*;
use jewel_store::{ManualWorkflow, WorkflowSource};

#[derive(Default, Deserialize, utoipa::ToSchema)]
pub(super) enum Event {
    #[default]
    #[serde(rename = "workflow_dispatch")]
    Manual,
    #[serde(rename = "jewel.run")]
    Run,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    /// Defaults to workflow_dispatch.
    #[param(inline)]
    event: Option<Event>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct WorkflowReceipt {
    pub workflow: String,
    pub items: Vec<jewel_store::JobRecord>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub(super) enum WorkflowCandidate {
    Ready { path: String, jobs: usize },
    Invalid { path: String, reason: String },
}

#[derive(Serialize, utoipa::ToSchema)]
struct WorkflowPreview {
    branch: String,
    revision: String,
    items: Vec<WorkflowCandidate>,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunTarget {
    pub branch: String,
    pub revision: String,
}

pub(super) struct Target {
    pub repo: PathBuf,
    pub branch: String,
    pub revision: String,
    pub files: Vec<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct WorkflowStopped {
    pub stopped: bool,
}

impl Target {
    // A missing default branch must not prevent removing existing triggers.
    // Read current grants and revalidate the session only after Git discovery.
    pub(super) async fn discover<T: Send + 'static>(
        store: &Store,
        run: &str,
        inspect: fn(&Target, &str) -> Option<T>,
    ) -> Result<Option<(RunTarget, Vec<T>)>, Response> {
        store.run(run).await.map_err(store_error)?;
        let Ok(target) = Self::load(store, run).await else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || {
            let items = target
                .files
                .iter()
                .filter_map(|path| inspect(&target, path))
                .collect();
            Some((
                RunTarget {
                    branch: target.branch,
                    revision: target.revision,
                },
                items,
            ))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    }

    pub(super) async fn load(store: &Store, run: &str) -> Result<Self, Response> {
        let task = store.task_for_run(run).await.map_err(store_error)?;
        let repository = store
            .repository(&task.repository_id)
            .await
            .map_err(store_error)?;
        let repo = browse_repository_path(&repository.owner, &repository.name)
            .map_err(IntoResponse::into_response)?;
        let branch = repository.default_branch;
        tokio::task::spawn_blocking(move || -> Result<_, GitError> {
            let revision = branch_head(&repo, &branch)?;
            let files = workflow_checks::workflow_files(&repo, &revision)?;
            Ok(Self {
                repo,
                branch,
                revision,
                files,
            })
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map_err(git_edit_error)
    }

    pub(super) fn definition(
        &self,
        path: &str,
    ) -> Result<(jewel_actions::Workflow, String), String> {
        let text =
            read_blob(&self.repo, &self.revision, path, 256 * 1024).map_err(|e| e.to_string())?;
        let workflow = parse_workflow(&text).map_err(|e| e.to_string())?;
        Ok((workflow, text))
    }

    fn plan(&self, path: &str, batch: &str, event: &Event) -> Result<Vec<WorkflowRow>, String> {
        let (workflow, _) = self.definition(path)?;
        if !workflow.triggers.as_ref().is_some_and(|t| {
            t.contains(match event {
                Event::Manual => "workflow_dispatch",
                Event::Run => "jewel.run",
            })
        }) {
            return Err("event_mismatch".into());
        }
        workflow_rows(
            &workflow,
            path,
            &[],
            Some((batch, &self.branch, &self.revision)),
        )
    }
}

// Keep the Git work outside SQLite's writer lock. The exact object ID, never
// the mutable branch tip, supplies both definitions and detached checkouts.
pub(super) async fn run_graphs(
    store: &Store,
    run: &str,
    auth: &server_access::Session,
    expected: &RunTarget,
) -> Result<Vec<(String, Vec<WorkflowRow>)>, Response> {
    access(store, run, auth).await?;
    let target = Target::load(store, run).await?;
    if target.branch != expected.branch || target.revision != expected.revision {
        return Err(git_edit_error(GitError::CasRejected));
    }
    tokio::task::spawn_blocking(move || {
        let mut graphs = Vec::new();
        let mut budget = WorkflowBudget::default();
        for path in &target.files {
            let batch = uuid::Uuid::now_v7().to_string();
            let rows = match target.plan(path, &batch, &Event::Run) {
                Ok(rows) => rows,
                Err(e) if e == "event_mismatch" => continue,
                Err(reason) => {
                    return Err((
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({"error":"invalid_run_workflow","path":path,"reason":reason})),
                    )
                        .into_response())
                }
            };
            if !budget.accepts(path, &rows) {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"error":"run_workflow_limit"})),
                )
                    .into_response());
            }
            graphs.push((path.clone(), rows));
        }
        if graphs.is_empty() {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error":"no_run_workflow"})),
            )
                .into_response());
        }
        if branch_head(&target.repo, &target.branch).map_err(git_edit_error)? != target.revision {
            return Err(git_edit_error(GitError::CasRejected));
        }
        Ok(graphs)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}

async fn access<'a>(
    store: &Store,
    run: &str,
    auth: &'a server_access::Session,
) -> Result<Option<&'a str>, Response> {
    let user = auth
        .as_ref()
        .filter(|a| a.user.kind == "human")
        .ok_or_else(|| store_error(StoreError::Forbidden))?;
    if user.is_superadmin {
        return Ok(None);
    }
    store
        .check_run_server(run, &user.user.id, None, false)
        .await
        .map_err(store_error)?;
    Ok(Some(&user.user.id))
}

/// Preview manual or agent-start workflows on the current default branch.
#[utoipa::path(get, path = "/api/v1/runs/{id}/workflows", operation_id = "preview_workflows", tag = "Workflows",
    params(Preview), responses((status = 200, body = WorkflowPreview), (status = 400, description = "Invalid event"),
    (status = 404, description = "Run or branch missing"), (status = 413, description = "Too many definitions"),
    (status = 422, description = "Git read failed")))]
pub(super) async fn list(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(preview): Query<Preview>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let member = access(&store, &run, &auth).await?;
    let event = preview.event.unwrap_or_default();
    let target = Target::load(&store, &run).await?;
    let result = tokio::task::spawn_blocking(move || {
        let mut items = Vec::new();
        let mut budget = WorkflowBudget::default();
        for path in &target.files {
            let batch = uuid::Uuid::now_v7().to_string();
            match target.plan(path, &batch, &event) {
                Ok(rows) => {
                    if matches!(event, Event::Run) && !budget.accepts(path, &rows) {
                        items.push(WorkflowCandidate::Invalid {
                            path: path.clone(),
                            reason: "run_workflow_limit".into(),
                        });
                        break;
                    }
                    items.push(WorkflowCandidate::Ready {
                        path: path.clone(),
                        jobs: rows.len(),
                    });
                }
                Err(e) if e == "event_mismatch" => (),
                Err(reason) => items.push(WorkflowCandidate::Invalid {
                    path: path.clone(),
                    reason,
                }),
            }
        }
        WorkflowPreview {
            branch: target.branch,
            revision: target.revision,
            items,
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    store
        .check_workflow_access(&run, member, session)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

/// Start a pinned manual graph or return this caller's original job IDs on exact replay.
#[utoipa::path(post, path = "/api/v1/runs/{id}/workflows", operation_id = "dispatch_workflow", tag = "Workflows",
    request_body = ManualWorkflow, responses((status = 201, body = WorkflowReceipt),
    (status = 400, description = "Invalid workflow, event or request ID"), (status = 404, description = "Run, branch or file missing"),
    (status = 409, description = "Stale revision or reused request ID"), (status = 413, description = "Request or workflow limit exceeded"),
    (status = 422, description = "Invalid fields or Git read failed")))]
pub(super) async fn start(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<ManualWorkflow>,
) -> Result<Response, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let member = access(&store, &run, &auth).await?;
    if let Some(items) = request
        .receipt(&store, &run, member, session)
        .await
        .map_err(|e| match e {
            StoreError::Conflict => StatusCode::CONFLICT.into_response(),
            other => store_error(other),
        })?
    {
        return Ok((
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(WorkflowReceipt {
                workflow: request.path,
                items,
            }),
        )
            .into_response());
    }
    let target = Target::load(&store, &run).await?;
    if request.branch != target.branch || request.revision != target.revision {
        return Err(git_edit_error(GitError::CasRejected));
    }
    if !target.files.contains(&request.path) {
        return Err(git_edit_error(GitError::NotFound));
    }
    let (request, batch, rows) = tokio::task::spawn_blocking(move || {
        let batch = uuid::Uuid::now_v7().to_string();
        let rows = target
            .plan(&request.path, &batch, &Event::Manual)
            .map_err(|e| store_error(StoreError::InvalidValue(e)))?;
        if branch_head(&target.repo, &target.branch).map_err(git_edit_error)? != target.revision {
            return Err(git_edit_error(GitError::CasRejected));
        }
        Ok((request, batch, rows))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())??;
    Ok(WorkflowBatch {
        name: &request.path,
        rows,
        trust: "presubmit",
        runner: None,
        source: Some(WorkflowSource::Manual {
            request: &request,
            batch: &batch,
            session,
        }),
    }
    .enqueue(&store, &run, member)
    .await)
}
