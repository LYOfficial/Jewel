// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::workflow_values::{Approval, Binding, Metadata, Reference, Write};
use workflow_dispatch::Target;

// Re-read Git at dispatch. Never derive a binding from the client payload.
fn references(target: &Target, path: &str) -> Result<Vec<Reference>, String> {
    let (workflow, _) = target.definition(path)?;
    if workflow.jobs.values().all(|j| j.secrets.is_empty()) {
        return Ok(vec![]);
    }
    workflow_rows(
        &workflow,
        path,
        &[],
        Some(("preview", &target.branch, &target.revision)),
    )?;
    let mut refs = Vec::new();
    for (name, job) in &workflow.jobs {
        for (env, kind, key) in job.bindings(name, &workflow).map_err(api_error::workflow)? {
            refs.push(Reference {
                job: name.clone(),
                env: env.into(),
                kind: kind.into(),
                name: key.into(),
            });
        }
    }
    Ok(refs)
}

#[derive(Serialize, utoipa::ToSchema)]
struct WorkflowGrantPreview {
    branch: String,
    revision: String,
    items: Vec<WorkflowGrantItem>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum WorkflowGrantItem {
    Ready {
        path: String,
        bindings: Vec<Binding>,
    },
    Blocked {
        path: String,
        reason: WorkflowGrantReason,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum WorkflowGrantReason {
    InvalidDefinition,
    Unavailable,
}

/// Preview post-merge bindings on the default branch without disclosing values.
#[utoipa::path(get, path = "/api/v1/runs/{id}/workflow-grant", operation_id = "preview_workflow_grant", tag = "Workflows",
    responses((status = 200, body = WorkflowGrantPreview), (status = 404, description = "Run or branch missing"),
        (status = 413, description = "Too many definitions"), (status = 422, description = "Git read failed")))]
pub(super) async fn preview(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let target = Target::load(&store, &run).await?;
    let (target, files) = tokio::task::spawn_blocking(move || {
        let files = target
            .files
            .iter()
            .map(|path| (path.clone(), references(&target, path)))
            .collect::<Vec<_>>();
        (target, files)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let mut items = Vec::new();
    for (path, refs) in files {
        let refs = match refs {
            Ok(r) if r.is_empty() => continue,
            Ok(r) => r,
            Err(_) => {
                items.push(WorkflowGrantItem::Blocked {
                    path,
                    reason: WorkflowGrantReason::InvalidDefinition,
                });
                continue;
            }
        };
        match store.preview_bindings(&run, session, &refs).await {
            Ok(bindings) => items.push(WorkflowGrantItem::Ready { path, bindings }),
            Err(StoreError::InvalidTransition(_) | StoreError::InvalidValue(_)) => {
                items.push(WorkflowGrantItem::Blocked {
                    path,
                    reason: WorkflowGrantReason::Unavailable,
                })
            }
            Err(e) => return Err(store_error(e)),
        }
    }
    // Empty and invalid definitions also spend time reading Git.
    store
        .check_admin_session(session)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(WorkflowGrantPreview {
            branch: target.branch,
            revision: target.revision,
            items,
        }),
    ))
}

pub(super) async fn verify(store: &Store, run: &str, approval: &Approval) -> Result<(), Response> {
    let target = Target::load(store, run).await?;
    let changed = || {
        store_error(StoreError::InvalidTransition(
            "workflow_value_changed".into(),
        ))
    };
    if approval.branch != target.branch
        || approval.revision != target.revision
        || !target.files.contains(&approval.path)
        || approval.bindings.is_empty()
        || approval.bindings.len() > 128
    {
        return Err(changed());
    }
    let path = approval.path.clone();
    let refs = tokio::task::spawn_blocking(move || references(&target, &path))
        .await
        .map_err(|_| changed())?
        .map_err(|_| changed())?;
    if !refs
        .into_iter()
        .eq(approval.bindings.iter().map(Binding::reference))
    {
        return Err(changed());
    }
    Ok(())
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = WorkflowGrantRevoke)]
#[serde(deny_unknown_fields)]
pub(super) struct Revoke {
    branch: String,
    revision: String,
    path: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct WorkflowGrantRevoked {
    revoked: bool,
}

/// Revoke the exact grant issued for this Run.
#[utoipa::path(post, path = "/api/v1/runs/{id}/workflow-grant/revoke", operation_id = "revoke_workflow_grant", tag = "Workflows",
    request_body = Revoke, responses((status = 200, body = WorkflowGrantRevoked), (status = 409, description = "Stale grant"),
        (status = 422, description = "Invalid fields")))]
pub(super) async fn revoke(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Revoke>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .revoke_workflow_grant(&run, session, &input.branch, &input.revision, &input.path)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(WorkflowGrantRevoked { revoked: true }),
    ))
}

/// List metadata only. Scope: instance, organization:<id> or repository:<id>.
#[utoipa::path(get, path = "/api/v1/admin/workflow-values/{scope}", operation_id = "list_workflow_values", tag = "Workflows",
    responses((status = 200, body = openapi::Items<Metadata>), (status = 404, description = "Unknown scope")))]
pub(super) async fn list(
    State(store): State<Store>,
    Path(scope): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let items = store
        .workflow_values(&scope, session)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(openapi::Items { items }),
    ))
}

/// Create or replace one write-only value. At most 128 entries per scope.
#[utoipa::path(post, path = "/api/v1/admin/workflow-values/{scope}", operation_id = "write_workflow_value", tag = "Workflows",
    request_body = Write, responses((status = 200, body = Metadata), (status = 400, description = "Invalid workflow value"),
        (status = 404, description = "Unknown scope"), (status = 409, description = "Duplicate, stale revision or scope full"),
        (status = 413, description = "Body exceeds 32 KiB")))]
pub(super) async fn write(
    State(store): State<Store>,
    Path(scope): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<Write>, axum::extract::rejection::JsonRejection>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    // Never include a parser diagnostic containing the submitted value.
    let Json(input) = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            StatusCode::PAYLOAD_TOO_LARGE.into_response()
        } else {
            store_error(StoreError::InvalidValue("workflow_value".into()))
        }
    })?;
    let key = configured_master_key().map_err(store_error)?;
    let item = store
        .write_workflow_value(&scope, session, &input, &key)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(item)))
}

#[derive(Serialize, utoipa::ToSchema)]
struct WorkflowValueRemoved {
    removed: bool,
}

/// Delete one exact revision in this scope.
#[utoipa::path(post, path = "/api/v1/admin/workflow-values/{scope}/{revision}/remove", operation_id = "remove_workflow_value", tag = "Workflows",
    responses((status = 200, body = WorkflowValueRemoved), (status = 404, description = "Unknown scope"),
        (status = 409, description = "Stale revision")))]
pub(super) async fn remove(
    State(store): State<Store>,
    Path((scope, revision)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .remove_workflow_value(&scope, session, &revision)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(WorkflowValueRemoved { removed: true }),
    ))
}
