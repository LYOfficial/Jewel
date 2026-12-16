// SPDX-License-Identifier: GPL-3.0-or-later
//! Repository-scoped HTTPS credentials. Basic auth accepts only scoped Git
//! tokens, never account passwords, session tokens or the deployment token.
use super::*;
use server_access::Session;

pub(super) async fn authenticate(
    store: &Store,
    headers: &HeaderMap,
) -> Option<jewel_store::GitTokenGrant> {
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

fn human(auth: &Session) -> Result<&str, Response> {
    auth.as_ref()
        .filter(|a| a.user.kind == "human" && !a.must_change_password)
        .map(|a| a.user.id.as_str())
        .ok_or_else(|| store_error(StoreError::Forbidden))
}

pub(super) async fn list(
    State(store): State<Store>,
    auth: Session,
) -> Result<Json<serde_json::Value>, Response> {
    let items = store.git_tokens(human(&auth)?).await.map_err(store_error)?;
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Issue {
    title: String,
    repository_id: String,
    writable: bool,
    days: u16,
}

pub(super) async fn issue(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
    Json(request): Json<Issue>,
) -> Result<Response, Response> {
    human(&auth)?;
    let (item, token) = store
        .issue_git_token(
            bearer_token(&headers).unwrap_or_default(),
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
        Json(json!({"item": item,"token":token})),
    )
        .into_response())
}

pub(super) async fn revoke(
    State(store): State<Store>,
    auth: Session,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    store
        .revoke_git_token(human(&auth)?, &id)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AgentIssue {
    username: String,
    repository_id: String,
    scope: String,
    days: u16,
}

fn admin<'a>(auth: &Session, headers: &'a HeaderMap) -> Result<&'a str, Response> {
    human(auth)?;
    bearer_token(headers)
        .filter(|_| auth.as_ref().is_some_and(|a| a.is_superadmin))
        .ok_or_else(|| store_error(StoreError::Forbidden))
}

pub(super) async fn agents(
    State(store): State<Store>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Response> {
    let items = store
        .agent_git_tokens(admin(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(Json(json!({"items":items})))
}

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
        Json(json!({"item":item,"token":token})),
    )
        .into_response())
}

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
