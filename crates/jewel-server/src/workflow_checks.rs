// SPDX-License-Identifier: GPL-3.0-or-later
//! Manual presubmit checks use the target definition and an immutable PR source.
use super::*;
use jewel_actions::{workflow_paths, WorkflowJobPlan};
use jewel_store::{CheckSource, PullRequestRecord};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Dispatch {
    path: String,
    source_oid: String,
    target_oid: String,
    runner_server_id: Option<String>,
}

struct Snapshot {
    pr: PullRequestRecord,
    repo: PathBuf,
    source: String,
    target: String,
}

impl Snapshot {
    async fn load(store: &Store, id: &str) -> Result<Self, Response> {
        let pr = store.pull_request(id).await.map_err(store_error)?;
        if pr.origin.imported_at.is_some() {
            return Err(store_error(StoreError::InvalidTransition(
                "historical pull request".into(),
            )));
        }
        let repo = browse_repository_path(&pr.repository_owner, &pr.repository_name)
            .map_err(IntoResponse::into_response)?;
        let (source, target) = if pr.state == "merged" {
            let (source, target, _) = store
                .merged_revisions(id)
                .await
                .map_err(store_error)?
                .ok_or_else(|| store_error(StoreError::NotFound))?;
            (source, target)
        } else {
            let root = repo.clone();
            let from = pr.source_branch.clone();
            let into = pr.target_branch.clone();
            tokio::task::spawn_blocking(move || -> Result<_, GitError> {
                Ok((branch_head(&root, &from)?, branch_head(&root, &into)?))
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
        })
    }

    fn files(&self) -> Result<Vec<String>, GitError> {
        let mut files = Vec::new();
        for dir in workflow_paths() {
            let entries = match list_tree(&self.repo, &self.target, dir) {
                Err(GitError::NotFound) => continue,
                result => result?,
            };
            for entry in entries {
                if matches!(entry.mode.as_str(), "100644" | "100755")
                    && (entry.name.ends_with(".yml") || entry.name.ends_with(".yaml"))
                {
                    if files.len() >= 32 {
                        return Err(GitError::Operation("more than 32 workflow files".into()));
                    }
                    files.push(format!("{dir}/{}", entry.name));
                }
            }
        }
        Ok(files)
    }

    fn plan(
        &self,
        path: &str,
        changes: &[String],
    ) -> Result<(CheckSource, Vec<WorkflowRow>), String> {
        let text =
            read_blob(&self.repo, &self.target, path, 256 * 1024).map_err(|e| e.to_string())?;
        let workflow = parse_workflow(&text).map_err(|e| e.to_string())?;
        let Some(triggers) = &workflow.triggers else {
            return Err("event_mismatch".into());
        };
        if !triggers.contains("pull_request") {
            return Err("event_mismatch".into());
        }
        if !triggers.matches("pull_request", changes) {
            return Err("paths_mismatch".into());
        }
        let check = CheckSource {
            pr_id: self.pr.id.clone(),
            source_oid: self.source.clone(),
            target_oid: self.target.clone(),
            path: path.to_owned(),
            batch: uuid::Uuid::now_v7().to_string(),
        };
        let run = self
            .pr
            .source_branch
            .strip_prefix("agent/")
            .unwrap_or_default();
        let rows = workflow_rows(&workflow, path, &[], Some((&check, run)))?;
        Ok((check, rows))
    }
}

#[derive(Deserialize)]
pub(super) struct ListOptions {
    #[serde(default)]
    results_only: bool,
}

pub(super) async fn list(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    Query(options): Query<ListOptions>,
) -> Result<Json<serde_json::Value>, Response> {
    let snapshot = Snapshot::load(&store, &id).await?;
    let member = server_access::member(&auth).map(|u| u.user.id.as_str());
    let checks = store
        .workflow_checks(&id, &snapshot.source, &snapshot.target, member)
        .await
        .map_err(store_error)?;
    let mut response = json!({"source_oid":snapshot.source,"target_oid":snapshot.target,"items":checks,"workflows":[],"dispatch":"closed"});
    if snapshot.pr.state == "open" {
        response["dispatch"] = json!(store
            .workflow_check_access(&id, member)
            .await
            .map_err(store_error)?);
        if options.results_only {
            return Ok(Json(response));
        }
        let (files, modified) = tokio::task::spawn_blocking(move || -> Result<_, GitError> {
            let changes =
                jewel_git::pull_request_paths(&snapshot.repo, &snapshot.target, &snapshot.source)?;
            let modified = changes.iter().any(|p| {
                workflow_paths()
                    .iter()
                    .any(|dir| p.strip_prefix(dir).is_some_and(|s| s.starts_with('/')))
            });
            let mut files = Vec::new();
            for path in snapshot.files()? {
                let reason = snapshot.plan(&path, &changes).err();
                files.push(json!({"path":path,"matches":reason.is_none(),"reason":reason}));
            }
            Ok((files, modified))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map_err(git_edit_error)?;
        response["workflows"] = json!(files);
        response["workflow_changed"] = json!(modified);
    }
    Ok(Json(response))
}

pub(super) async fn dispatch(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    Json(input): Json<Dispatch>,
) -> Result<Response, Response> {
    let snapshot = Snapshot::load(&store, &id).await?;
    if snapshot.pr.state != "open"
        || input.source_oid != snapshot.source
        || input.target_oid != snapshot.target
    {
        return Err(store_error(StoreError::InvalidTransition(
            "pull request revision changed".into(),
        )));
    }
    let run = snapshot
        .pr
        .source_branch
        .strip_prefix("agent/")
        .ok_or_else(|| {
            store_error(StoreError::InvalidTransition(
                "pull request has no associated run".into(),
            ))
        })?
        .to_owned();
    let path = input.path.clone();
    let (check, rows) = tokio::task::spawn_blocking(move || -> Result<_, GitError> {
        if !snapshot.files()?.contains(&path) {
            return Err(GitError::NotFound);
        }
        let changes =
            jewel_git::pull_request_paths(&snapshot.repo, &snapshot.target, &snapshot.source)?;
        Ok(snapshot.plan(&path, &changes))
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
        source: Some(&check),
    }
    .enqueue(&store, &run, member)
    .await)
}

pub(super) fn pin_plan(
    plan: &mut [WorkflowJobPlan],
    check: &CheckSource,
    run: &str,
) -> Result<(), StoreError> {
    for job in plan {
        // Isolate needs from past revisions and direct YAML submissions in the same Run.
        job.instance.key = format!("{}:{}", check.batch, job.instance.key);
        for need in &mut job.needs {
            *need = format!("{}:{need}", check.batch);
        }
        if let Some(i) = job
            .commands
            .iter()
            .position(|cmd| cmd[0] == "__jewel_checkout__")
        {
            if i != 0 || !job.commands[0][1].is_empty() {
                return Err(StoreError::InvalidValue(
                    "PR checkout must be the first active step and cannot override ref".into(),
                ));
            }
            job.commands[0][1] = format!("agent/{run}");
            job.commands[0].push("pinned".into());
            job.commands.insert(
                1,
                vec![
                    "git".into(),
                    "checkout".into(),
                    "--detach".into(),
                    check.source_oid.clone(),
                ],
            );
            job.command_env.insert(1, Default::default());
        }
    }
    Ok(())
}
