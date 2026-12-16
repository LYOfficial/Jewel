// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::workflow_values::Write;

fn authorize(auth: &server_access::Session) -> Result<(), Response> {
    if !schedules::authorized(auth) {
        return Err(store_error(StoreError::Forbidden));
    }
    Ok(())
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
