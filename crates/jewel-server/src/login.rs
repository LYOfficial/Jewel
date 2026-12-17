// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

const WINDOW: Duration = Duration::from_secs(60);
const PER_ACCOUNT: usize = 5;
const TOTAL: usize = 60;

#[derive(Default, Clone)]
pub(super) struct Attempts(Arc<Mutex<VecDeque<(Instant, String)>>>);

impl Attempts {
    // Reserve before verification; concurrent requests and disconnects count.
    // Keep at most TOTAL bounded names, even when every login is different.
    fn reserve(&self, name: &str, now: Instant) -> Result<(), Duration> {
        let mut attempts = self.0.lock().unwrap();
        while attempts
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= WINDOW)
        {
            attempts.pop_front();
        }
        let mut matching = attempts.iter().filter(|(_, user)| user == name);
        let first = matching.next();
        if matching.count() >= PER_ACCOUNT - 1 {
            return Err(WINDOW - now.duration_since(first.unwrap().0));
        }
        if attempts.len() >= TOTAL {
            return Err(WINDOW - now.duration_since(attempts[0].0));
        }
        attempts.push_back((now, name.to_owned()));
        Ok(())
    }
}

pub(super) fn limited(wait: Duration, code: &str) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(
            header::RETRY_AFTER,
            wait.as_millis().div_ceil(1000).max(1).to_string(),
        )],
        Json(json!({"error":code})),
    )
        .into_response()
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct Credentials {
    #[schema(min_length = 1, max_length = 100)]
    username: String,
    #[schema(write_only)]
    password: String,
}

/// Sign in with a local password. Change the initial password before other operations.
#[utoipa::path(post, path = "/api/v1/auth/login", tag = "Session", request_body = Credentials,
    responses((status = 200, body = openapi::LoginReceipt), (status = 401, description = "Invalid credentials"),
        (status = 429, description = "Retry after the indicated delay", headers(("Retry-After" = u64)))))]
pub(super) async fn sign_in(
    State(store): State<Store>,
    axum::Extension(attempts): axum::Extension<Attempts>,
    Json(request): Json<Credentials>,
) -> Response {
    let invalid = || {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"invalid credentials"})),
        )
            .into_response()
    };
    if request.username.is_empty() || request.username.len() > 100 {
        return invalid();
    }
    if let Err(wait) = attempts.reserve(&request.username, Instant::now()) {
        return limited(wait, "login_rate_limited");
    }
    match store
        .password_login(&request.username, &request.password)
        .await
    {
        Ok((user, token)) => {
            attempts
                .0
                .lock()
                .unwrap()
                .retain(|(_, name)| name != &request.username);
            Json(openapi::LoginReceipt {
                token,
                identity: user,
            })
            .into_response()
        }
        Err(StoreError::PasswordBusy) => store_error(StoreError::PasswordBusy),
        Err(_) => invalid(),
    }
}

/// Revoke the current session.
#[utoipa::path(post, path = "/api/v1/auth/logout", tag = "Session", responses((status = 204)))]
pub(super) async fn sign_out(
    State(store): State<Store>,
    headers: HeaderMap,
    auth: server_access::Session,
) -> Response {
    let (Some(token), Some(_)) = (bearer_token(&headers), auth) else {
        return store_error(StoreError::Forbidden);
    };
    match store.revoke_session(token).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => store_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_window_is_bounded_across_accounts_and_expires_in_order() {
        let attempts = Attempts::default();
        let start = Instant::now();
        for seconds in 0..5 {
            attempts
                .reserve("alice", start + Duration::from_secs(seconds))
                .unwrap();
        }
        let later = start + Duration::from_secs(10);
        assert_eq!(
            attempts.reserve("alice", later),
            Err(Duration::from_secs(50))
        );
        for i in 5..60 {
            attempts.reserve(&i.to_string(), later).unwrap();
        }
        assert_eq!(attempts.reserve("bob", later), Err(Duration::from_secs(50)));
        assert!(attempts.reserve("alice", start + WINDOW).is_ok());
        assert_eq!(
            attempts.reserve("alice", start + WINDOW),
            Err(Duration::from_secs(1))
        );
        assert!(attempts.reserve("bob", later + WINDOW).is_ok());
    }
}
