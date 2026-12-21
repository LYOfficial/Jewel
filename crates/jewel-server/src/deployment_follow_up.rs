// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve the existing investigation task of a failed managed deployment.
use super::*;
use jewel_store::deployment_follow_up::{DeploymentFollowUp, FollowUpPin};

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct RollbackChanges {
    deployment_id: String,
    run_id: String,
    server_id: String,
    revision: String,
    rollback_revision: String,
    previous_deployment_id: String,
    #[schema(max_items = 200)]
    paths: Vec<String>,
}

fn display_paths(paths: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    paths.len() <= 200 && paths.iter().all(|path| {
        path.len() <= 1024
            && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
            && !path.chars().any(|c| c.is_control() || matches!(c,
                '\\' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            && seen.insert(path)
    })
}

/// List changed paths from the restored commit to the failed release. Human superadmins only.
#[utoipa::path(get, path = "/api/v1/deployments/{id}/rollback-changes", tag = "Deployments",
    responses((status = 200, body = RollbackChanges), (status = 400, description = "Unexpected query"),
        (status = 404, description = "No applicable rollback"),
        (status = 409, description = "Inconsistent records, unavailable commits or unsupported paths"),
        (status = 429, description = "Comparison capacity reached")))]
pub(super) async fn rollback_changes(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Result<Response, Response> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let session = server_access::admin(&auth, &headers)?;
    if query.is_some() {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    let before = store
        .rollback_comparison(&id, session)
        .await
        .map_err(failure)?;
    let conflict = || StatusCode::CONFLICT.into_response();
    let slot = SLOTS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS.into_response())?;
    let repo = browse_repository_path(&before.repository_owner, &before.repository_name)
        .map_err(|_| conflict())?;
    let base = before.rollback_revision.clone();
    let failed = before.revision.clone();
    let (paths, _lease) = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        // Reject tag aliases and private checkpoint objects. Compare the two
        // trees directly, including both ends of a rename and binary files.
        for oid in [&base, &failed] {
            if jewel_git::browse_commit(&repo, oid)? != *oid {
                return Err(GitError::InvalidRef);
            }
        }
        jewel_git::merge_paths(&repo, &base, &failed).map(|paths| (paths, repo))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(|_| conflict())?;
    if !display_paths(&paths)
        || before
            != store
                .rollback_comparison(&id, session)
                .await
                .map_err(failure)?
    {
        return Err(conflict());
    }
    Ok(private_json(RollbackChanges {
        deployment_id: id,
        run_id: before.run_id,
        server_id: before.server_id,
        revision: before.revision,
        rollback_revision: before.rollback_revision,
        previous_deployment_id: before.previous_deployment_id,
        paths,
    }))
}

#[test]
fn rollback_changes_reject_ambiguous_or_excessive_paths_as_a_set() {
    assert!(display_paths(&[]));
    assert!(display_paths(&["目录/新 文件".into(), "é".repeat(512)]));
    let mut paths = (0..200).map(|i| format!("{i}.txt")).collect::<Vec<_>>();
    assert!(display_paths(&paths));
    paths.push("last".into());
    assert!(!display_paths(&paths));
    for invalid in [
        "",
        "/f",
        "dir/",
        "dir//f",
        "./f",
        "a/../b",
        "a\\b",
        "a\r",
        "a\u{85}",
        "a\u{202e}b",
        "\u{2066}",
        "same",
        &"é".repeat(513),
    ] {
        assert!(!display_paths(&["same".into(), invalid.into()]));
    }
}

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
