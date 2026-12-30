// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::{AuthUserRecord, ServerGrant};

pub(super) type Session = Option<axum::Extension<AuthUserRecord>>;

pub(super) fn admin<'a>(auth: &Session, headers: &'a HeaderMap) -> Result<&'a str, Response> {
    bearer_token(headers)
        .filter(|_| {
            auth.as_ref().is_some_and(|a| {
                a.is_superadmin && a.user.kind == "human" && !a.must_change_password
            })
        })
        .ok_or_else(|| store_error(StoreError::Forbidden))
}

/// Count distinct workers with free slots from stored probes and current usage.
/// Human superadmins only. This neither probes hosts nor reserves or authorizes a job.
#[utoipa::path(get, path = "/api/v1/servers/worker-readiness", tag = "Servers",
    responses((status = 200, body = jewel_store::WorkerReadiness)))]
pub(super) async fn worker_readiness(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    store
        .worker_readiness(admin(&auth, &headers)?)
        .await
        .map(private_json)
        .map_err(store_error)
}

/// Edit display and scheduling settings as a human host manager or superadmin.
#[utoipa::path(put, path = "/api/v1/servers/{id}/settings", tag = "Servers",
    request_body = jewel_store::ServerSettingsChange,
    responses((status = 200, body = jewel_store::ServerSettings),
        (status = 400, description = "Invalid settings"), (status = 404, description = "Unknown server"),
        (status = 409, description = "Settings changed, name taken, lifecycle locked or capacity in use"),
        (status = 413, description = "Body exceeds 16 KiB"), (status = 422, description = "Invalid request fields")))]
pub(super) async fn edit_server(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::ServerSettingsChange>,
) -> Result<Json<jewel_store::ServerSettings>, Response> {
    store
        .edit_server(member_session(&auth, &headers)?, &id, change)
        .await
        .map(Json)
        .map_err(|error| match error {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "server_settings_changed")
            }
            StoreError::InvalidTransition(code) => api_error::response(StatusCode::CONFLICT, &code),
            other => store_error(other),
        })
}

/// Search audit metadata as a human superadmin. At most 25 results per 256 scanned rows.
#[utoipa::path(post, path = "/api/v1/admin/audit/search", tag = "Administration",
    request_body = jewel_store::AuditSearch,
    responses((status = 200, body = jewel_store::AuditPage),
              (status = 400, description = "Invalid cursor or search text"),
              (status = 413, description = "Body exceeds 4096 bytes"),
              (status = 422, description = "Invalid request fields")))]
pub(super) async fn search_audit(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Json(request): Json<jewel_store::AuditSearch>,
) -> Result<Json<jewel_store::AuditPage>, Response> {
    store
        .search_audit(admin(&auth, &headers)?, request)
        .await
        .map(Json)
        .map_err(store_error)
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(super) struct UsageQuery {
    /// UTC calendar month, YYYY-MM. Omit for the last 30 UTC days.
    #[param(pattern = "^[0-9]{4}-(0[1-9]|1[0-2])$")]
    month: Option<String>,
}

/// Gateway usage at admission prices and top ten repositories and models by token count.
#[utoipa::path(get, path = "/api/v1/admin/usage", tag = "Administration",
    params(UsageQuery),
    responses((status = 200, body = jewel_store::UsageReport),
        (status = 400, description = "Invalid or future UTC month")))]
pub(super) async fn admin_usage(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Query(query): Query<UsageQuery>,
) -> Result<Json<jewel_store::UsageReport>, Response> {
    store
        .admin_usage_window(admin(&auth, &headers)?, query.month.as_deref())
        .await
        .map(Json)
        .map_err(store_error)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RevokePersonalModel {
    recipient_id: String,
    confirm: bool,
}

/// Permanently revoke the specified account's allocation, preserving usage and Run snapshots.
#[utoipa::path(post, path = "/api/v1/models/{id}/revoke", tag = "Administration", request_body = RevokePersonalModel,
    responses((status = 204), (status = 400, description = "Confirmation required"),
        (status = 404, description = "Unknown model"), (status = 409, description = "Recipient mismatch or shared model"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid request fields")))]
pub(super) async fn revoke_personal_model(
    State(store): State<Store>,
    Path(model): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(input): Json<RevokePersonalModel>,
) -> Result<StatusCode, Response> {
    let session = admin(&auth, &headers)?;
    if !input.confirm {
        return Err(store_error(StoreError::InvalidValue(
            "confirmation required".into(),
        )));
    }
    store
        .revoke_personal_model(session, &model, &input.recipient_id)
        .await
        .map_err(|error| match error {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "model_recipient_changed")
            }
            other => store_error(other),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

/// Read the current per-Run model spending policy as a human superadmin.
#[utoipa::path(get, path = "/api/v1/models/{id}/budget", tag = "Administration",
    responses((status = 200, body = jewel_store::GatewayBudget), (status = 404, description = "Unknown model")))]
pub(super) async fn gateway_budget(
    State(store): State<Store>,
    Path(model): Path<String>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Json<jewel_store::GatewayBudget>, Response> {
    store
        .gateway_budget(admin(&auth, &headers)?, &model)
        .await
        .map(Json)
        .map_err(store_error)
}

/// Update the shared Run cap. The current rates apply to prior and reserved tokens on the next call.
#[utoipa::path(put, path = "/api/v1/models/{id}/budget", tag = "Administration", request_body = jewel_store::GatewayBudgetChange,
    responses((status = 200, body = jewel_store::GatewayBudget), (status = 400, description = "Invalid rates or budget"),
        (status = 404, description = "Unknown model"), (status = 409, description = "gateway_budget_changed"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid request fields")))]
pub(super) async fn set_gateway_budget(
    State(store): State<Store>,
    Path(model): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::GatewayBudgetChange>,
) -> Result<Json<jewel_store::GatewayBudget>, Response> {
    store
        .set_gateway_budget(admin(&auth, &headers)?, &model, change)
        .await
        .map(Json)
        .map_err(|error| match error {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "gateway_budget_changed")
            }
            other => store_error(other),
        })
}

/// List organization role candidates and their current revision as a superadmin.
#[utoipa::path(get, path = "/api/v1/admin/organizations/{id}/members", tag = "Administration", responses((status = 200, body = jewel_store::Roster)))]
pub(super) async fn roster(
    State(store): State<Store>,
    Path(org): Path<String>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Json<jewel_store::Roster>, Response> {
    store
        .organization_members(admin(&auth, &headers)?, &org)
        .await
        .map(Json)
        .map_err(store_error)
}

/// Set an organization role. Use `none` to remove membership.
#[utoipa::path(post, path = "/api/v1/admin/organizations/{id}/members", tag = "Administration", request_body = jewel_store::RoleChange,
    responses((status = 200, body = jewel_store::Roster), (status = 409, description = "organization_members_changed")))]
pub(super) async fn set_role(
    State(store): State<Store>,
    Path(org): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::RoleChange>,
) -> Result<Json<jewel_store::Roster>, Response> {
    store
        .change_organization_role(admin(&auth, &headers)?, &org, &change)
        .await
        .map(Json)
        .map_err(|e| match e {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "organization_members_changed")
            }
            other => store_error(other),
        })
}

/// Read teams, eligible members and repositories as a human superadmin.
#[utoipa::path(get, path = "/api/v1/admin/organizations/{id}/teams", tag = "Administration",
    responses((status = 200, body = jewel_store::TeamRoster), (status = 404, description = "Unknown organization")))]
pub(super) async fn organization_teams(
    State(store): State<Store>,
    Path(org): Path<String>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    store
        .organization_teams(admin(&auth, &headers)?, &org)
        .await
        .map(private_json)
        .map_err(store_error)
}

/// As a human superadmin, create a team with `team_id: null` or replace all members
/// and repository grants of an existing team without changing its name.
#[utoipa::path(put, path = "/api/v1/admin/organizations/{id}/teams", tag = "Administration",
    request_body = jewel_store::TeamChange,
    responses((status = 200, body = jewel_store::TeamRoster), (status = 400, description = "Invalid team or grants"),
        (status = 404, description = "Unknown organization, team, member or repository"),
        (status = 409, description = "organization_teams_changed"),
        (status = 413, description = "Body exceeds 64 KiB"), (status = 422, description = "Invalid request fields")))]
pub(super) async fn save_organization_team(
    State(store): State<Store>,
    Path(org): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::TeamChange>,
) -> Result<Response, Response> {
    store
        .save_organization_team(admin(&auth, &headers)?, &org, &change)
        .await
        .map(private_json)
        .map_err(|error| match error {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "organization_teams_changed")
            }
            other => store_error(other),
        })
}

pub(super) fn member_session<'a>(
    auth: &Session,
    headers: &'a HeaderMap,
) -> Result<&'a str, Response> {
    bearer_token(headers)
        .filter(|_| {
            auth.as_ref()
                .is_some_and(|a| a.user.kind == "human" && !a.must_change_password)
        })
        .ok_or_else(|| store_error(StoreError::Forbidden))
}

/// For endpoints which also permit the static API token. Storage rechecks the actor.
pub(super) fn optional_session<'a>(
    auth: &Session,
    headers: &'a HeaderMap,
) -> Result<Option<&'a str>, Response> {
    auth.as_ref()
        .map(|_| member_session(auth, headers))
        .transpose()
}

/// Change code visibility using the members revision. Public still requires login.
#[utoipa::path(post, path = "/api/v1/repositories/{id}/visibility", tag = "Repositories", request_body = jewel_store::VisibilityChange,
    responses((status = 200, body = jewel_store::RepositoryRoster), (status = 409, description = "repository_visibility_changed")))]
pub(super) async fn set_repository_visibility(
    State(store): State<Store>,
    Path(repo): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::VisibilityChange>,
) -> Result<Json<jewel_store::RepositoryRoster>, Response> {
    store
        .change_repository_visibility(member_session(&auth, &headers)?, &repo, &change)
        .await
        .map(Json)
        .map_err(|e| match e {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "repository_visibility_changed")
            }
            other => store_error(other),
        })
}

/// Read the direct grants, inherited access and shared visibility revision.
#[utoipa::path(get, path = "/api/v1/repositories/{id}/members", tag = "Repositories", responses((status = 200, body = jewel_store::RepositoryRoster)))]
pub(super) async fn repository_members(
    State(store): State<Store>,
    Path(repo): Path<String>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Json<jewel_store::RepositoryRoster>, Response> {
    store
        .repository_members(member_session(&auth, &headers)?, &repo)
        .await
        .map(Json)
        .map_err(store_error)
}

/// Set a direct code grant or remove it with `none`. Project access is separate.
#[utoipa::path(post, path = "/api/v1/repositories/{id}/members", tag = "Repositories", request_body = jewel_store::RepositoryRoleChange,
    responses((status = 200, body = jewel_store::RepositoryRoster), (status = 409, description = "repository_members_changed")))]
pub(super) async fn set_repository_role(
    State(store): State<Store>,
    Path(repo): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::RepositoryRoleChange>,
) -> Result<Json<jewel_store::RepositoryRoster>, Response> {
    store
        .change_repository_role(member_session(&auth, &headers)?, &repo, &change)
        .await
        .map(Json)
        .map_err(|e| match e {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "repository_members_changed")
            }
            other => store_error(other),
        })
}

pub(super) fn member(session: &Session) -> Option<&AuthUserRecord> {
    session.as_deref().filter(|u| !u.is_superadmin)
}

pub(super) async fn owns_namespace(store: &Store, session: &Session, owner: &str) -> bool {
    let Some(user) = member(session) else {
        return true;
    };
    store
        .personal_namespace(&user.user.id, owner)
        .await
        .unwrap_or(false)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Member {
    username: String,
}

/// Create a member as a superadmin. The initial password is shown only once.
#[utoipa::path(post, path = "/api/v1/admin/members", tag = "Administration", request_body = Member,
    responses((status = 201, body = openapi::Invitation), (status = 409, description = "namespace_taken")))]
pub(super) async fn invite(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Json(request): Json<Member>,
) -> Response {
    let session = match admin(&auth, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    match store.create_member(session, &request.username).await {
        Ok((user, password)) => (
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(openapi::Invitation {
                user,
                initial_password: password,
            }),
        )
            .into_response(),
        Err(StoreError::Conflict) => api_error::response(StatusCode::CONFLICT, "namespace_taken"),
        Err(e) => store_error(e),
    }
}

/// Read the host grants and eligible human accounts in one snapshot.
#[utoipa::path(get, path = "/api/v1/servers/{id}/permissions", tag = "Servers",
    responses((status = 200, body = jewel_store::ServerPermissions),
              (status = 404, description = "No active delegable server")))]
pub(super) async fn permissions(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let roster = store
        .server_grants(&id, member_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(roster)).into_response())
}

/// Unconditional replacement for existing clients. Prefer PUT after reading grants.
#[utoipa::path(post, path = "/api/v1/servers/{id}/permissions", tag = "Servers", request_body = ServerGrant,
    responses((status = 200, body = ServerGrant), (status = 400, description = "Invalid server role"),
        (status = 404, description = "Unknown server or member"), (status = 413, description = "Body exceeds 4096 bytes"),
        (status = 422, description = "Invalid grant fields")))]
pub(super) async fn replace_grant(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(grant): Json<ServerGrant>,
) -> Result<Json<ServerGrant>, Response> {
    store
        .set_server_grant(&id, member_session(&auth, &headers)?, &grant, None)
        .await
        .map_err(store_error)?;
    Ok(Json(grant))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GrantChange {
    expected: ServerGrant,
    grant: ServerGrant,
}

/// Compare all four rights for one member before replacing them. All false means absent.
#[utoipa::path(put, path = "/api/v1/servers/{id}/permissions", tag = "Servers", request_body = GrantChange,
    responses((status = 200, body = ServerGrant), (status = 400, description = "Invalid server role"),
        (status = 404, description = "Unknown server or member"), (status = 409, description = "server_grant_changed"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid grant fields")))]
pub(super) async fn update_grant(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(change): Json<GrantChange>,
) -> Result<Json<ServerGrant>, Response> {
    store
        .set_server_grant(
            &id,
            member_session(&auth, &headers)?,
            &change.grant,
            Some(&change.expected),
        )
        .await
        .map_err(|e| match e {
            StoreError::InvalidTransition(code) => api_error::response(StatusCode::CONFLICT, &code),
            other => store_error(other),
        })?;
    Ok(Json(change.grant))
}

// Static automation retains its existing job routes. Server administration
// and raw deployment commands always require an identified administrator.
pub(super) async fn authorize(
    store: &Store,
    auth: Option<&AuthUserRecord>,
    path: &str,
    write: bool,
) -> Result<(), StoreError> {
    let Some(route) = path.strip_prefix("/api/v1/") else {
        return Ok(());
    };
    if auth.is_some_and(|a| a.is_superadmin) {
        return Ok(());
    }
    let parts: Vec<_> = route.split('/').collect();
    match parts.as_slice() {
        ["servers", id, action @ ("probe" | "probe-history" | "install-node" | "node-update" | "key-rotation"
        | "docker" | "settings")] => {
            let user = auth.ok_or(StoreError::Forbidden)?;
            let grant = store.server_grant(id, &user.user.id).await?;
            let ok = match *action {
                "install-node" | "node-update" | "key-rotation" | "settings" => grant.manage,
                "docker" => grant.operate,
                _ => grant.manage || grant.operate,
            };
            return if ok {
                Ok(())
            } else {
                Err(StoreError::Forbidden)
            };
        }
        ["servers", _, "permissions"] if auth.is_some() => return Ok(()),
        ["servers" | "deployments", ..] if write => return Err(StoreError::Forbidden),
        _ => {}
    }
    let Some(user) = auth else { return Ok(()) };
    // Canonical resource IDs only. Bind member requests to the same personal
    // namespace as the scheduler, including indirect access via a PR or job.
    if route.contains('%') {
        return Err(StoreError::Forbidden);
    }
    let actor = &user.user.id;
    let authorized = match parts.as_slice() {
        // The store checks the exact session and repository in the access transaction.
        ["repositories", _, "members" | "visibility" | "default-branch"] => true,
        ["jobs", id, ..] => return store.check_job_owner(id, &user.user.id).await,
        ["repositories", namespace, name, "models" | "coding-options"] => {
            !write && store.project_access(actor, namespace, name).await?
        }
        // Code visibility alone never grants access to project discussions.
        ["repositories", namespace, name, "issues"] => {
            store.project_access(actor, namespace, name).await?
        }
        // The literal search text travels in a POST body, not in URL logs.
        ["repositories", namespace, name, "search"] => {
            store
                .git_access(&user.user.id, namespace, name, false)
                .await?
        }
        ["repositories", namespace, name, "tree" | "blob" | "commits" | "branches" | "tags" | "commit" | "new-file"] => {
            store
                .git_access(&user.user.id, namespace, name, write)
                .await?
        }
        ["tasks", id, ..] => {
            store
                .personal_namespace(actor, &store.task(id).await?.repository_owner)
                .await?
        }
        ["task-runs"] => write,
        ["runs", _, "workflow" | "checkpoints" | "auto-merge"] if write => false,
        ["runs", id, "takeover" | "transition" | "guidance", ..] if write => {
            return store.check_dispatch_owner(id, &user.user.id).await;
        }
        ["runs", id, ..] => {
            store
                .personal_namespace(actor, &store.task_for_run(id).await?.repository_owner)
                .await?
        }
        ["issues", id, ..] => {
            store
                .personal_namespace(actor, &store.issue(id).await?.repository_owner)
                .await?
        }
        // The dedicated handler checks the assigned team before Git access and
        // again in the signature transaction. All other PR routes stay private.
        ["pull-requests", _, "team-approval"] => true,
        ["pull-requests", id, ..] => {
            store
                .personal_namespace(actor, &store.pull_request(id).await?.repository_owner)
                .await?
        }
        ["notifications", "read"] => write,
        // The history reader rechecks the original session, operate grant and host pin.
        ["servers", _, "containers", _, "stats-history"] => !write,
        ["deployments", _] | ["deployments", _, "sites"] => !write,
        ["status" | "openapi.json" | "bootstrap" | "models" | "servers" | "deployments" | "runs"
        | "notifications"] => !write,
        ["tasks" | "repositories" | "pull-requests"] => true,
        ["auth"
        | "git-keys"
        | "git-tokens"
        | "ssh-keys"
        | "external-identities"
        | "import-jobs"
        | "import-authorizations", ..] => true,
        _ => false,
    };
    if !authorized {
        return Err(StoreError::Forbidden);
    }
    Ok(())
}
