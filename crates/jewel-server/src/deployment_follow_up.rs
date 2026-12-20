// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve the existing investigation task of a failed managed deployment.
use super::*;
use jewel_store::deployment_follow_up::{DeploymentFollowUp, FollowUpPin};

fn failure(error: StoreError) -> Response {
    match error {
        StoreError::Conflict => StatusCode::CONFLICT.into_response(),
        other => store_error(other),
    }
}

/// Read the investigation task and its first Run, if any. Human superadmins only.
#[utoipa::path(get, path = "/api/v1/deployments/{id}/follow-up", tag = "Deployments",
    responses((status = 200, body = DeploymentFollowUp),
        (status = 404, description = "No applicable failed managed deployment"),
        (status = 409, description = "Inconsistent investigation records")))]
pub(super) async fn deployment_investigation(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    store
        .deployment_follow_up(&id, server_access::admin(&auth, &headers)?, None)
        .await
        .map(private_json)
        .map_err(failure)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfirmInvestigation {
    run_id: String,
    server_id: String,
    revision: String,
    task_id: String,
    confirm: bool,
}

/// Find or create the first Run of this task. Does not dispatch an agent or retry deployment.
#[utoipa::path(post, path = "/api/v1/deployments/{id}/follow-up", tag = "Deployments",
    request_body = ConfirmInvestigation,
    responses((status = 200, body = DeploymentFollowUp), (status = 400, description = "Confirmation required"),
        (status = 404, description = "No applicable failed managed deployment"),
        (status = 409, description = "Deployment or investigation task changed"),
        (status = 413, description = "Body exceeds 4 KiB"), (status = 422, description = "Invalid fields")))]
pub(super) async fn start_investigation(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(body): Json<ConfirmInvestigation>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    if !body.confirm {
        return Err(store_error(StoreError::InvalidValue(
            "investigation confirmation".into(),
        )));
    }
    let pin = FollowUpPin {
        run_id: body.run_id,
        server_id: body.server_id,
        revision: body.revision,
        task_id: body.task_id,
    };
    store
        .deployment_follow_up(&id, session, Some(&pin))
        .await
        .map(private_json)
        .map_err(failure)
}
