// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::imports::ImportAuthorization;
use std::cell::Cell;

#[test]
fn provider_retry_headers_distinguish_denials_and_exhaustion() {
    let mut h = HeaderMap::new();
    let denied = StatusCode::FORBIDDEN;
    let busy = StatusCode::TOO_MANY_REQUESTS;
    let now = 1_700_000_000;
    assert_eq!(retry_delay(denied, &h, 0, now), None);
    assert_eq!(retry_delay(busy, &h, 2, now), Some(8));
    h.insert("x-ratelimit-reset", "1700000060".parse().unwrap());
    h.insert("retry-after", "-1".parse().unwrap());
    assert_eq!(retry_delay(denied, &h, 0, now), None);
    assert_eq!(retry_delay(busy, &h, 0, now), Some(60));
    h.insert(
        "retry-after",
        "Tue, 14 Nov 2023 22:13:30 GMT".parse().unwrap(),
    );
    assert_eq!(retry_delay(denied, &h, 0, now), Some(10));
    h.insert("x-ratelimit-remaining", "0".parse().unwrap());
    assert_eq!(retry_delay(denied, &h, 0, now), Some(60));
    assert_eq!(retry_delay(StatusCode::UNAUTHORIZED, &h, 0, now), None);
    assert_eq!(retry_delay(StatusCode::OK, &h, 0, now), None);
    h.remove("retry-after");
    assert_eq!(retry_delay(denied, &h, 0, now), Some(60));
    h.insert("retry-after", "0".parse().unwrap());
    assert_eq!(retry_delay(busy, &h, 0, now + 61), Some(1));
    h.insert("retry-after", "18446744073709551616".parse().unwrap());
    assert_eq!(retry_delay(busy, &h, 0, now), Some(u64::MAX));
}

fn grant(access: &str, expires: Option<i64>) -> Grant {
    Grant {
        info: ImportAuthorization {
            id: "grant".into(),
            provider: "gitee".into(),
            external_id: "31".into(),
            history: true,
            expires: i64::MAX,
        },
        generation: "client".into(),
        token: GrantToken {
            access: access.into(),
            refresh: Some("single-use".into()),
            expires,
        },
    }
}

#[tokio::test]
async fn concurrent_expiry_and_late_401_reread_the_committed_grant() {
    for (expired, next) in [(true, "new"), (false, "new"), (false, "old")] {
        let rotation = Mutex::default();
        let rejected = (!expired).then(|| AccessToken {
            value: "old".into(),
            revision: 0,
        });
        let reads = Cell::new(0);
        let exchanges = Cell::new(0);
        let committed = Cell::new(false);
        let new = || grant(next, Some(jiff::Timestamp::now().as_second() + 20));
        let request = async || {
            let read = async || {
                reads.set(reads.get() + 1);
                Ok(if committed.get() {
                    new()
                } else {
                    grant("old", expired.then_some(0))
                })
            };
            gitee_credential(&rotation, read, false, rejected.as_ref(), async |_| {
                exchanges.set(exchanges.get() + 1);
                tokio::task::yield_now().await;
                committed.set(true);
                Ok(new().token)
            })
            .await
        };
        let (first, second) = tokio::join!(request(), request());
        for token in [first.unwrap(), second.unwrap()] {
            assert_eq!(token.value, next);
            assert_eq!(token.revision, 1);
        }
        assert_eq!(reads.get(), 2);
        assert_eq!(exchanges.get(), 1);
    }
}

#[tokio::test]
async fn failed_rotation_cannot_replay_a_spent_refresh_or_hide_revocation() {
    let rotation = Mutex::default();
    let exchanges = Cell::new(0);
    let request = async || {
        let read = async || Ok(grant("old", Some(0)));
        gitee_credential(&rotation, read, false, None, async |_| {
            exchanges.set(exchanges.get() + 1);
            tokio::task::yield_now().await;
            Err(Diagnostic(INVALID_TOKEN).into())
        })
        .await
    };
    let (first, second) = tokio::join!(request(), request());
    assert!(first.is_err() && second.is_err());
    assert_eq!(exchanges.get(), 1);

    let revoked = async || Err(StoreError::Forbidden.into());
    let rotate = async |_| -> Result<GrantToken> { unreachable!() };
    let Err(error) = gitee_credential(&rotation, revoked, false, None, rotate).await else {
        panic!("revoked grant was accepted");
    };
    assert!(matches!(
        error.downcast_ref::<StoreError>(),
        Some(StoreError::Forbidden)
    ));
}

#[tokio::test]
async fn stale_401_cannot_resurrect_an_expired_replacement_without_refresh() {
    let rotation = Mutex::default();
    let old = AccessToken {
        value: "old".into(),
        revision: 0,
    };
    let read = async || {
        let mut replacement = grant("replacement", Some(0));
        replacement.token.refresh = None;
        Ok(replacement)
    };
    let rotate = async |_| -> Result<GrantToken> { unreachable!() };
    assert!(gitee_credential(&rotation, read, false, Some(&old), rotate)
        .await
        .is_err());
}
