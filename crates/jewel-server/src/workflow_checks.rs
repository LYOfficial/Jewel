// SPDX-License-Identifier: GPL-3.0-or-later
//! Use pre-merge target definitions for both PR and post-merge workflows.
use super::*;
use jewel_actions::{workflow_paths, WorkflowJobPlan};
use jewel_store::{CheckSource, MergeCheck, PendingCheck, PullRequestRecord, WorkflowSource};
use sha2::{Digest, Sha256};

pub(super) mod watch;

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = DispatchPullRequestCheck)]
#[serde(deny_unknown_fields)]
pub(super) struct Dispatch {
    #[serde(default)]
    expected_revision: i64,
    path: String,
    source_oid: String,
    target_oid: String,
    runner_server_id: Option<String>,
    run_id: Option<String>,
}

struct Snapshot {
    pr: PullRequestRecord,
    repo: RepositoryPath,
    source: String,
    target: String,
    merged: Option<String>,
}

type CheckPlan = (CheckSource, Vec<WorkflowRow>);

fn workflow_changed(changes: &[String]) -> bool {
    changes.iter().any(|p| {
        workflow_paths()
            .iter()
            .any(|dir| p == dir || p.strip_prefix(dir).is_some_and(|s| s.starts_with('/')))
    })
}

impl Snapshot {
    async fn requested(store: &Store, id: &str, session: Option<&str>) -> Result<Self, Response> {
        let pr = store.read_pull(id, session).await.map_err(store_error)?;
        Self::load(store, pr).await
    }

    async fn background(store: &Store, id: &str) -> Result<Self, Response> {
        let pr = store.pull_request(id).await.map_err(store_error)?;
        Self::load(store, pr).await
    }

    async fn load(store: &Store, pr: PullRequestRecord) -> Result<Self, Response> {
        if pr.origin.imported_at.is_some() {
            return Err(store_error(StoreError::InvalidTransition(
                "historical pull request".into(),
            )));
        }
        let repo = browse_repository_path(&pr.repository_owner, &pr.repository_name)
            .map_err(IntoResponse::into_response)?;
        let (source, target, merged) = if pr.state == "merged" {
            let (source, target, merged, _) = store
                .merged_revisions(&pr.id)
                .await
                .map_err(store_error)?
                .ok_or_else(|| store_error(StoreError::NotFound))?;
            (source, target, Some(merged))
        } else {
            let root = repo.clone();
            let from = pr.source_branch.clone();
            let into = pr.target_branch.clone();
            tokio::task::spawn_blocking(move || -> Result<_, GitError> {
                Ok((branch_head(&root, &from)?, branch_head(&root, &into)?, None))
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
            .map_err(git_edit_error)?
        };
        Ok(Self {
            pr,
            repo,
            source,
            target,
            merged,
        })
    }

    fn files(&self) -> Result<Vec<String>, GitError> {
        workflow_files(&self.repo, &self.target)
    }
}

pub(super) fn workflow_files(repo: &FsPath, revision: &str) -> Result<Vec<String>, GitError> {
    let mut files = Vec::new();
    for dir in workflow_paths() {
        let entries = match list_tree(repo, revision, dir) {
            Err(GitError::NotFound) => continue,
            result => result?,
        };
        for entry in entries {
            if matches!(entry.mode.as_str(), "100644" | "100755")
                && (entry.name.ends_with(".yml") || entry.name.ends_with(".yaml"))
            {
                if files.len() >= 32 {
                    return Err(GitError::WorkflowFileLimit);
                }
                files.push(format!("{dir}/{}", entry.name));
            }
        }
    }
    Ok(files)
}

impl Snapshot {
    fn plan(&self, path: &str, changes: &[String]) -> Result<CheckPlan, String> {
        let text = read_blob(&self.repo, &self.target, path, 256 * 1024)
            .map_err(|e| api_error::git(&e))?;
        self.plan_definition(path, changes, &text)?
            .ok_or_else(|| "paths_mismatch".into())
    }

    fn plan_definition(
        &self,
        path: &str,
        changes: &[String],
        text: &str,
    ) -> Result<Option<CheckPlan>, String> {
        let workflow = parse_workflow(text).map_err(api_error::workflow)?;
        let Some(triggers) = &workflow.triggers else {
            return Err("event_mismatch".into());
        };
        let (trigger, branch) = if self.merged.is_some() {
            ("jewel.merged", &self.pr.target_branch)
        } else {
            ("pull_request", &self.pr.source_branch)
        };
        if !triggers.contains(trigger) {
            return Err("event_mismatch".into());
        }
        let matches = triggers.matches(trigger, changes);
        // A filtered ordinary definition can be subscribed to. Validate the
        // expansion before offering it, even if no current paths match.
        if !matches && (self.merged.is_some() || self.pr.source_branch.starts_with("agent/")) {
            return Ok(None);
        }
        let check = CheckSource {
            pr_id: self.pr.id.clone(),
            edit_revision: self.pr.edit_revision,
            source_oid: self.source.clone(),
            target_oid: self.target.clone(),
            path: path.to_owned(),
            batch: uuid::Uuid::now_v7().to_string(),
            publication: None,
            merge: self.merged.as_ref().map(|oid| MergeCheck {
                attempt: String::new(),
                oid: oid.clone(),
                workflow_changed: workflow_changed(changes),
            }),
        };
        let revision = self.merged.as_ref().unwrap_or(&self.source);
        let rows = workflow_rows(&workflow, path, &[], Some((&check.batch, branch, revision)))?;
        Ok(matches.then_some((check, rows)))
    }
}

async fn discover(store: &Store, event: &PendingCheck) -> Result<&'static str> {
    let snapshot = Snapshot::background(store, &event.pr_id)
        .await
        .map_err(|_| anyhow::anyhow!("cannot load check snapshot"))?;
    let merged = event.merge_oid.is_some();
    if snapshot.pr.state != if merged { "merged" } else { "open" }
        || snapshot.merged != event.merge_oid
        || snapshot.source != event.source_oid
        || snapshot.target != event.target_oid
    {
        return Ok("stale");
    }
    let discovery = tokio::task::spawn_blocking(move || -> Result<_, GitError> {
        let files = snapshot.files()?;
        let mut batches = Vec::new();
        let mut outcome = "no_match";
        if !files.is_empty() {
            let changes = if let Some(oid) = &snapshot.merged {
                // The PR may independently make the same workflow edit as
                // the target, leaving no first-parent diff in the merge.
                let mut changes = jewel_git::merge_paths(&snapshot.repo, &snapshot.target, oid)?;
                if !workflow_changed(&changes) {
                    changes.extend(jewel_git::pull_request_paths(
                        &snapshot.repo,
                        &snapshot.target,
                        &snapshot.source,
                    )?);
                }
                changes
            } else {
                jewel_git::pull_request_paths(&snapshot.repo, &snapshot.target, &snapshot.source)?
            };
            let mut budget = WorkflowBudget::default();
            for path in files {
                match snapshot.plan(&path, &changes) {
                    Ok((check, rows)) => {
                        if !budget.accepts(&path, &rows) {
                            return Ok((snapshot, Vec::new(), "limit_exceeded"));
                        }
                        batches.push((check, rows));
                        if outcome == "no_match" {
                            outcome = "matched";
                        }
                    }
                    Err(reason)
                        if matches!(reason.as_str(), "event_mismatch" | "paths_mismatch") =>
                    {
                        continue
                    }
                    Err(_) => outcome = "invalid_definition",
                }
            }
        }
        Ok((snapshot, batches, outcome))
    })
    .await?;
    let (snapshot, batches, outcome) = match discovery {
        Err(GitError::ChangedPathLimit | GitError::WorkflowFileLimit) => {
            return Ok("limit_exceeded")
        }
        other => other?,
    };
    // Post-merge discovery uses the durable pair and the exact merge commit.
    // It must also work after the source branch is removed or main advances.
    if !merged && !batches.is_empty() {
        let current = tokio::task::spawn_blocking(move || -> Result<_, GitError> {
            Ok(
                branch_head(&snapshot.repo, &snapshot.pr.source_branch)? == snapshot.source
                    && branch_head(&snapshot.repo, &snapshot.pr.target_branch)? == snapshot.target,
            )
        })
        .await??;
        if !current {
            return Ok("stale");
        }
    }
    for (mut check, rows) in batches {
        if let Some(merge) = &mut check.merge {
            merge.attempt.clone_from(&event.attempt);
        } else {
            check.publication = Some(event.attempt.clone());
        }
        let batch = WorkflowBatch {
            name: &check.path,
            rows,
            trust: if merged { "postsubmit" } else { "presubmit" },
            runner: None,
            source: WorkflowSource::Check(&check),
        };
        match jewel_store::with_request_actor(
            event.actor.clone(),
            batch.persist(store, &event.run_id, event.delegated_by.as_deref()),
        )
        .await
        {
            Ok(_) | Err(StoreError::Conflict) => (),
            Err(StoreError::Forbidden) => return Ok("ineligible"),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(outcome)
}

pub(super) async fn scheduler(store: Store) {
    let holder = uuid::Uuid::now_v7().to_string();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let events = match store.pending_checks().await {
            Ok(events) if !events.is_empty() => events,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(%error, "cannot list pending checks");
                continue;
            }
        };
        if !store
            .acquire_scheduler_lease("workflow_checks", &holder, 30)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        for event in events {
            let outcome = discover(&store, &event).await.unwrap_or("unavailable");
            if let Err(error) = store.finish_check_event(&event, outcome).await {
                tracing::warn!(%error, attempt=%event.attempt, "cannot acknowledge workflow discovery");
            }
        }
    }
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(super) struct ListOptions {
    /// Skip Git discovery and Run choices during results polling.
    #[serde(default)]
    #[param(required = false)]
    results_only: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
struct CheckDefinition {
    path: String,
    matches: bool,
    #[schema(required = true)]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    jobs: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
}

impl Snapshot {
    fn preview(&self, path: String, changes: &[String]) -> CheckDefinition {
        let definition = read_blob(&self.repo, &self.target, &path, 256 * 1024)
            .map_err(|e| api_error::git(&e))
            .and_then(|text| {
                let plan = self.plan_definition(&path, changes, &text)?;
                Ok((
                    plan.map(|(_, jobs)| jobs.len()),
                    hex::encode(Sha256::digest(text)),
                ))
            });
        let (jobs, digest, reason) = match definition {
            Ok((jobs, hash)) => (
                jobs,
                Some(hash),
                jobs.is_none().then(|| "paths_mismatch".into()),
            ),
            Err(reason) => (None, None, Some(reason)),
        };
        CheckDefinition {
            path,
            matches: jobs.is_some(),
            reason,
            jobs,
            digest,
        }
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct PullRequestChecks {
    pr_id: String,
    edit_revision: i64,
    source_oid: String,
    target_oid: String,
    workflows: Vec<CheckDefinition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow_changed: Option<bool>,
    #[serde(flatten)]
    snapshot: jewel_store::CheckSnapshot,
}

/// Discover target definitions and return live, authorized results for the exact revision pair.
#[utoipa::path(get, path = "/api/v1/pull-requests/{id}/checks", operation_id = "list_pr_checks", tag = "Workflows",
    params(ListOptions), responses((status = 200, body = PullRequestChecks), (status = 400), (status = 404), (status = 409), (status = 413), (status = 422)))]
pub(super) async fn list(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(options): Query<ListOptions>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::optional_session(&auth, &headers)?;
    let snapshot = Snapshot::requested(&store, &id, session).await?;
    let (snapshot, workflows, workflow_changed) = if snapshot.pr.state == "open"
        && !options.results_only
    {
        tokio::task::spawn_blocking(move || -> Result<_, GitError> {
            let changes =
                jewel_git::pull_request_paths(&snapshot.repo, &snapshot.target, &snapshot.source)?;
            let modified = workflow_changed(&changes);
            let files = snapshot
                .files()?
                .into_iter()
                .map(|path| snapshot.preview(path, &changes))
                .collect();
            Ok((snapshot, files, Some(modified)))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map_err(git_edit_error)?
    } else {
        (snapshot, Vec::new(), None)
    };
    let checks = store
        .workflow_checks(
            &snapshot.pr,
            &snapshot.source,
            &snapshot.target,
            session,
            options.results_only,
        )
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(PullRequestChecks {
            pr_id: id,
            edit_revision: snapshot.pr.edit_revision,
            source_oid: snapshot.source,
            target_oid: snapshot.target,
            workflows,
            workflow_changed,
            snapshot: checks,
        }),
    ))
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct CheckReceipt<'a> {
    pub pr_id: &'a str,
    pub edit_revision: i64,
    pub source_oid: &'a str,
    pub target_oid: &'a str,
    #[serde(flatten)]
    pub batch: workflow_dispatch::WorkflowReceipt,
}

/// Dispatch one secret-free target definition for the displayed revision pair.
#[utoipa::path(post, path = "/api/v1/pull-requests/{id}/checks", operation_id = "dispatch_pr_check", tag = "Workflows", request_body = Dispatch,
    responses((status = 201, body = CheckReceipt), (status = 400), (status = 404), (status = 409), (status = 413), (status = 422)))]
pub(super) async fn dispatch(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Dispatch>,
) -> Result<Response, Response> {
    let session = server_access::optional_session(&auth, &headers)?;
    let snapshot = Snapshot::requested(&store, &id, session).await?;
    if snapshot.pr.state != "open"
        || input.expected_revision != snapshot.pr.edit_revision
        || input.source_oid != snapshot.source
        || input.target_oid != snapshot.target
    {
        return Err(store_error(StoreError::InvalidTransition(
            "pull request revision changed".into(),
        )));
    }
    let run = match (
        snapshot.pr.source_branch.strip_prefix("agent/"),
        input.run_id,
    ) {
        (Some(run), None) => run.to_owned(),
        (None, Some(run)) if auth.as_ref().is_some_and(|a| a.user.kind == "human") => run,
        (None, Some(_)) => return Err(store_error(StoreError::Forbidden)),
        _ => {
            return Err(store_error(StoreError::InvalidTransition(
                "invalid check run selection".into(),
            )))
        }
    };
    let path = input.path.clone();
    let (check, rows) = tokio::task::spawn_blocking(move || -> Result<_, GitError> {
        if !snapshot.files()?.contains(&path) {
            return Err(GitError::NotFound);
        }
        let changes =
            jewel_git::pull_request_paths(&snapshot.repo, &snapshot.target, &snapshot.source)?;
        let plan = snapshot.plan(&path, &changes);
        if branch_head(&snapshot.repo, &snapshot.pr.source_branch)? != snapshot.source
            || branch_head(&snapshot.repo, &snapshot.pr.target_branch)? != snapshot.target
        {
            return Err(GitError::CasRejected);
        }
        Ok(plan)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(git_edit_error)?
    .map_err(|s| store_error(StoreError::InvalidValue(s)))?;
    let member = server_access::member(&auth).map(|u| u.user.id.as_str());
    Ok(WorkflowBatch {
        name: &input.path,
        rows,
        trust: "presubmit",
        runner: input.runner_server_id.as_deref(),
        source: WorkflowSource::RequestedCheck {
            check: &check,
            session,
        },
    }
    .enqueue(&store, &run, member)
    .await)
}

pub(super) fn pin_plan(
    plan: &mut [WorkflowJobPlan],
    batch: &str,
    branch: &str,
    revision: &str,
) -> Result<(), StoreError> {
    for job in plan {
        // Isolate needs from past revisions and direct YAML submissions in the same Run.
        job.instance.key = format!("{batch}:{}", job.instance.key);
        for need in &mut job.needs {
            *need = format!("{batch}:{need}");
        }
        if let Some(i) = job
            .commands
            .iter()
            .position(|cmd| cmd[0] == "__jewel_checkout__")
        {
            if i != 0 || !job.commands[0][1].is_empty() {
                return Err(StoreError::InvalidValue(
                    "Repository checkout must be the first active step and cannot override ref"
                        .into(),
                ));
            }
            job.commands[0][1] = branch.to_owned();
            job.commands[0].push("pinned".into());
            job.commands.insert(
                1,
                vec![
                    "git".into(),
                    "checkout".into(),
                    "--detach".into(),
                    revision.to_owned(),
                ],
            );
            job.command_env.insert(1, Default::default());
        }
    }
    Ok(())
}
