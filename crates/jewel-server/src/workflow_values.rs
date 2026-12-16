// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::workflow_values::{Approval, Reference, Write};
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
        for (env, kind, key) in job.bindings(name, &workflow).map_err(|e| e.to_string())? {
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

pub(super) async fn preview(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
) -> Result<impl IntoResponse, Response> {
    authorize(&auth)?;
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
                items.push(json!({"path":path,"reason":"invalid_definition"}));
                continue;
            }
        };
        match store.preview_bindings(&run, &refs).await {
            Ok(bindings) => items.push(json!({"path":path,"bindings":bindings})),
            Err(StoreError::InvalidTransition(_) | StoreError::InvalidValue(_)) => {
                items.push(json!({"path":path,"reason":"unavailable"}))
            }
            Err(e) => return Err(store_error(e)),
        }
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"branch":target.branch,"revision":target.revision,"items":items})),
    ))
}

pub(super) async fn verify(
    store: &Store,
    run: &str,
    auth: &server_access::Session,
    approval: &Approval,
) -> Result<(), Response> {
    authorize(auth)?;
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
        .iter()
        .eq(approval.bindings.iter().map(|b| &b.reference))
    {
        return Err(changed());
    }
    Ok(())
}

fn authorize(auth: &server_access::Session) -> Result<(), Response> {
    if !schedules::authorized(auth) {
        return Err(store_error(StoreError::Forbidden));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Revoke {
    branch: String,
    revision: String,
    path: String,
}

pub(super) async fn revoke(
    State(store): State<Store>,
    Path(run): Path<String>,
    auth: server_access::Session,
    Json(input): Json<Revoke>,
) -> Result<impl IntoResponse, Response> {
    authorize(&auth)?;
    store
        .revoke_workflow_grant(&run, &input.branch, &input.revision, &input.path)
        .await
        .map_err(store_error)?;
    Ok(Json(json!({"revoked":true})))
}

pub(super) async fn list(
    State(store): State<Store>,
    Path(scope): Path<String>,
    auth: server_access::Session,
) -> Result<impl IntoResponse, Response> {
    authorize(&auth)?;
    let items = store.workflow_values(&scope).await.map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"items":items})),
    ))
}

pub(super) async fn write(
    State(store): State<Store>,
    Path(scope): Path<String>,
    auth: server_access::Session,
    body: Result<Json<Write>, axum::extract::rejection::JsonRejection>,
) -> Result<impl IntoResponse, Response> {
    authorize(&auth)?;
    // Never include a parser diagnostic containing the submitted value.
    let Json(input) =
        body.map_err(|_| store_error(StoreError::InvalidValue("workflow_value".into())))?;
    let key = configured_master_key().map_err(store_error)?;
    let item = store
        .write_workflow_value(&scope, &input, &key)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(item)))
}

pub(super) async fn remove(
    State(store): State<Store>,
    Path((scope, revision)): Path<(String, String)>,
    auth: server_access::Session,
) -> Result<Json<serde_json::Value>, Response> {
    authorize(&auth)?;
    store
        .remove_workflow_value(&scope, &revision)
        .await
        .map_err(store_error)?;
    Ok(Json(json!({"removed":true})))
}
