// SPDX-License-Identifier: GPL-3.0-or-later
//! Repository-scoped HTTPS credentials. Basic auth accepts only scoped Git
//! tokens, never account passwords, session tokens or the deployment token.
use super::*;
use server_access::{admin, member_session, Session};

pub(super) async fn authenticate(
    store: &Store,
    headers: &HeaderMap,
) -> Option<jewel_store::GitGrant> {
    let (scheme, value) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    let basic;
    let (username, secret) = if scheme.eq_ignore_ascii_case("basic") && value.len() <= 256 {
        basic = base64::engine::general_purpose::STANDARD
            .decode(value)
            .ok()?;
        let (user, secret) = std::str::from_utf8(&basic).ok()?.split_once(':')?;
        (Some(user), secret)
    } else if scheme.eq_ignore_ascii_case("bearer") {
        (None, value)
    } else {
        return None;
    };
    if !(secret.starts_with("jewel_git_") || secret.starts_with("jewel_bot_")) || secret.len() != 53
    {
        return None;
    }
    store
        .authenticate_git_token(secret, username)
        .await
        .ok()
        .flatten()
}

/// List active personal Git credentials without secrets.
#[utoipa::path(get, path = "/api/v1/git-tokens", operation_id = "list_git_tokens", tag = "Git credentials",
    responses((status = 200, body = openapi::Items<jewel_store::GitToken>)))]
pub(super) async fn list(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let items = store
        .git_tokens(member_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(private_json(openapi::Items { items }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = GitTokenRequest)]
pub(super) struct Issue {
    #[schema(min_length = 1, max_length = 80)]
    title: String,
    repository_id: String,
    writable: bool,
    #[schema(minimum = 1, maximum = 365)]
    days: u16,
}

/// Issue a personal Git token for a single repository. Store the token immediately.
#[utoipa::path(post, path = "/api/v1/git-tokens", operation_id = "issue_git_token", tag = "Git credentials", request_body = Issue,
    responses((status = 201, body = openapi::TokenReceipt<jewel_store::GitToken>), (status = 409, description = "git_token_conflict"),
        (status = 400, description = "Invalid title or lifetime"), (status = 413, description = "Body exceeds 16 KiB"),
        (status = 422, description = "Invalid token request")))]
pub(super) async fn issue(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Json(request): Json<Issue>,
) -> Result<Response, Response> {
    let (item, token) = store
        .issue_git_token(
            member_session(&auth, &headers)?,
            &request.repository_id,
            &request.title,
            request.writable,
            request.days,
        )
        .await
        .map_err(|e| match e {
            StoreError::Conflict => (
                StatusCode::CONFLICT,
                Json(json!({"error":"git_token_conflict"})),
            )
                .into_response(),
            other => store_error(other),
        })?;
    Ok((
        StatusCode::CREATED,
        Json(openapi::TokenReceipt { item, token }),
    )
        .into_response())
}

/// Revoke one personal Git token.
#[utoipa::path(post, path = "/api/v1/git-tokens/{id}/revoke", operation_id = "revoke_git_token", tag = "Git credentials",
    responses((status = 204), (status = 404, description = "Unknown token for this account")))]
pub(super) async fn revoke(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    store
        .revoke_git_token(member_session(&auth, &headers)?, &id)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AgentIssue {
    #[schema(pattern = "^[a-z][a-z0-9-]{2,39}$")]
    username: String,
    repository_id: String,
    #[schema(pattern = "^[a-z][a-z0-9-]{0,39}$")]
    scope: String,
    #[schema(minimum = 1, maximum = 30)]
    days: u16,
}

/// List active external agent Git grants as a superadmin.
#[utoipa::path(get, path = "/api/v1/admin/agent-git-tokens", operation_id = "list_agent_git_tokens", tag = "Git credentials",
    responses((status = 200, body = openapi::Items<jewel_store::AgentGitToken>)))]
pub(super) async fn agents(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let items = store
        .agent_git_tokens(admin(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(private_json(openapi::Items { items }))
}

/// Issue a Git credential restricted to agent/external/{username}/{scope}/ for pushes.
#[utoipa::path(post, path = "/api/v1/admin/agent-git-tokens", tag = "Git credentials", request_body = AgentIssue,
    responses((status = 201, body = openapi::TokenReceipt<jewel_store::AgentGitToken>), (status = 409, description = "agent_git_conflict"),
        (status = 400, description = "Invalid agent, scope or lifetime"), (status = 404, description = "Unknown repository"),
        (status = 413, description = "Body exceeds 16 KiB"), (status = 422, description = "Invalid token request")))]
pub(super) async fn issue_agent(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Json(request): Json<AgentIssue>,
) -> Result<Response, Response> {
    let (item, token) = store
        .issue_agent_git_token(
            admin(&auth, &headers)?,
            &request.username,
            &request.repository_id,
            &request.scope,
            request.days,
        )
        .await
        .map_err(|e| match e {
            StoreError::Conflict => (
                StatusCode::CONFLICT,
                Json(json!({"error":"agent_git_conflict"})),
            )
                .into_response(),
            other => store_error(other),
        })?;
    Ok((
        StatusCode::CREATED,
        Json(openapi::TokenReceipt { item, token }),
    )
        .into_response())
}

/// Revoke one external agent Git token as a superadmin.
#[utoipa::path(post, path = "/api/v1/admin/agent-git-tokens/{id}/revoke", tag = "Git credentials",
    responses((status = 204), (status = 404, description = "Unknown agent token")))]
pub(super) async fn revoke_agent(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    store
        .revoke_agent_git_token(admin(&auth, &headers)?, &id)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}
