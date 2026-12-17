// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit and agent-start workflows pinned to a default-branch snapshot.
use super::*;
use jewel_store::{ManualWorkflow, WorkflowSource};

#[derive(Default, Deserialize)]
pub(super) enum Event {
    #[default]
    #[serde(rename = "workflow_dispatch")]
    Manual,
    #[serde(rename = "jewel.run")]
    Run,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    #[serde(default)]
    event: Event,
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

pub(super) async fn list(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Query(preview): Query<Preview>,
) -> Result<Json<serde_json::Value>, Response> {
    access(&store, &run, &auth).await?;
    let target = Target::load(&store, &run).await?;
    tokio::task::spawn_blocking(move || {
        let mut items = Vec::new();
        let mut budget = WorkflowBudget::default();
        for path in &target.files {
            let batch = uuid::Uuid::now_v7().to_string();
            match target.plan(path, &batch, &preview.event) {
                Ok(rows) => {
                    if matches!(preview.event, Event::Run) && !budget.accepts(path, &rows) {
                        items.push(json!({"path":path,"reason":"run_workflow_limit"}));
                        break;
                    }
                    items.push(json!({"path":path,"jobs":rows.len()}));
                }
                Err(e) if e == "event_mismatch" => (),
                Err(reason) => items.push(json!({"path":path,"reason":reason})),
            }
        }
        Json(json!({"branch":target.branch,"revision":target.revision,"items":items}))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(super) async fn start(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(request): Json<ManualWorkflow>,
) -> Result<Response, Response> {
    let member = access(&store, &run, &auth).await?;
    if let Some(items) = request
        .receipt(&store, &run, member)
        .await
        .map_err(|e| match e {
            StoreError::Conflict => StatusCode::CONFLICT.into_response(),
            other => store_error(other),
        })?
    {
        return Ok((
            StatusCode::CREATED,
            Json(json!({"workflow":request.path,"items":items})),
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
        source: Some(WorkflowSource::Manual(&request, &batch)),
    }
    .enqueue(&store, &run, member)
    .await)
}
