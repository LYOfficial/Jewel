// SPDX-License-Identifier: GPL-3.0-or-later
use super::{DeliveryPage, Store, StoreError};
use crate::{remove_fixture_files, tests::trigger_admin, with_request_actor};
use serde_json::json;
use std::path::PathBuf;
use utoipa::PartialSchema;

async fn fixture() -> Result<(Store, PathBuf, String), StoreError> {
    let path = std::env::temp_dir().join(format!("jewel-hook-history-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&path).await?;
    let session = trigger_admin(&store).await?;
    sqlx::raw_sql(
        r#"INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES
             ('repo','acme','app','main','private'),('other','acme','lib','main','private');
           INSERT INTO webhooks(id,repository_id,host,sealed,events) VALUES
             ('hook','repo','private.example',x'01','["push"]'),
             ('sibling','repo','another.example',x'02','["push"]'),
             ('foreign','other','other.example',x'03','["push"]');"#,
    )
    .execute(store.pool())
    .await?;
    Ok((store, path, session))
}

async fn cleanup(store: Store, path: PathBuf) {
    store.pool().close().await;
    remove_fixture_files(path);
}

async fn history(
    store: &Store,
    session: &str,
    failed: bool,
    before: Option<&str>,
) -> Result<DeliveryPage, StoreError> {
    with_request_actor(
        "admin".into(),
        store.webhook_history(session, "repo", "hook", failed, before),
    )
    .await
}

#[test]
fn next_before_is_optional_and_non_nullable() {
    let schema = json!(DeliveryPage::schema());
    assert_eq!(schema["properties"]["next_before"]["type"], "string");
    assert!(!schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .any(|field| field == "next_before"));
}

#[tokio::test]
async fn pages_survive_inserts_and_reject_trimmed_cursors() -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    assert_eq!(
        json!(history(&store, &session, false, None).await?),
        json!({"hook_id":"hook","failed":false,"items":[]})
    );
    // Same time, IDs in reverse order, and exactly two full pages of failures.
    sqlx::raw_sql(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<80)
         INSERT INTO webhook_deliveries(id,hook,event,payload,created_at,state)
         SELECT printf('%032x',100-i),'hook','push','{}','2026-01-01',
                CASE i%2 WHEN 0 THEN 'failed' ELSE 'delivered' END FROM n ORDER BY i",
    )
    .execute(store.pool())
    .await?;
    let all = history(&store, &session, false, None).await?;
    let failed = history(&store, &session, true, None).await?;
    let ids = |page: &DeliveryPage| {
        page.items
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>()
    };
    let id = |i: i32| format!("{:032x}", 100 - i);
    assert_eq!(ids(&all), (61..=80).rev().map(id).collect::<Vec<_>>());
    assert_eq!(all.next_before, Some(id(61)));
    assert!(failed.failed);
    assert_eq!(
        ids(&failed),
        (42..=80).rev().step_by(2).map(id).collect::<Vec<_>>()
    );
    assert_eq!(failed.next_before, Some(id(42)));

    let new_id: String = sqlx::query_scalar(
        "INSERT INTO webhook_deliveries(hook,event,payload,state)
         VALUES('hook','ping','{}','failed') RETURNING id",
    )
    .fetch_one(store.pool())
    .await?;
    let refreshed = history(&store, &session, true, None).await?;
    assert_eq!(refreshed.items[0].id, new_id);
    assert_eq!(refreshed.items[1].id, failed.items[0].id);
    let older = history(&store, &session, false, all.next_before.as_deref()).await?;
    assert_eq!(ids(&older), (41..=60).rev().map(id).collect::<Vec<_>>());
    let last = history(&store, &session, true, failed.next_before.as_deref()).await?;
    assert_eq!(
        ids(&last),
        (2..=40).rev().step_by(2).map(id).collect::<Vec<_>>()
    );
    assert!(json!(last).get("next_before").is_none());
    let end = history(&store, &session, true, Some(&id(2))).await?;
    assert!(end.items.is_empty() && end.next_before.is_none());

    // Exercise webhook_trim via state transitions, as the worker does.
    sqlx::raw_sql(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100)
         INSERT INTO webhook_deliveries(hook,event,payload) SELECT 'hook','push','{}' FROM n;
         UPDATE webhook_deliveries SET state='delivered' WHERE state='pending';",
    )
    .execute(store.pool())
    .await?;
    for page in [all, failed] {
        assert!(matches!(
            history(&store, &session, page.failed, page.next_before.as_deref()).await,
            Err(StoreError::NotFound)
        ));
    }
    assert!(history(&store, &session, true, None)
        .await?
        .items
        .is_empty());
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn history_is_read_only_and_scopes_rows_and_cursors() -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    sqlx::raw_sql(
        "UPDATE webhooks SET paused=1,dropped=7,last_claim=9 WHERE id='hook';
         INSERT INTO webhook_deliveries(id,hook,event,payload,created_at,state,attempts,leased,status,error) VALUES
           (printf('%032x',1),'hook','push','private','t1','failed',5,0,NULL,'timeout'),
           (printf('%032x',2),'hook','ping','private','t2','pending',2,1,503,'http'),
           (printf('%032x',3),'hook','push','private','t3','delivered',1,0,204,NULL),
           (printf('%032x',4),'sibling','push','private','t4','failed',5,0,500,'http'),
           (printf('%032x',5),'foreign','push','private','t5','failed',5,0,500,'http');",
    )
    .execute(store.pool())
    .await?;
    // Hold a separate connection so data_version detects commits by any reader connection.
    let mut observer = store.pool().acquire().await?;
    let version: i64 = sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(&mut *observer)
        .await?;
    let failure = json!({"id":format!("{:032x}",1),"event":"push","created_at":"t1","state":"failed",
                         "attempts":5,"status":null,"error":"timeout"});
    assert_eq!(
        json!(history(&store, &session, false, None).await?),
        json!({"hook_id":"hook","failed":false,"items":[
            {"id":format!("{:032x}",3),"event":"push","created_at":"t3","state":"delivered",
             "attempts":1,"status":204,"error":null},
            {"id":format!("{:032x}",2),"event":"ping","created_at":"t2","state":"pending",
             "attempts":2,"status":503,"error":"http"},
            failure
        ]})
    );
    assert_eq!(
        json!(history(&store, &session, true, None).await?),
        json!({"hook_id":"hook","failed":true,"items":[failure]})
    );
    for (failed, cursor) in [(true, 2), (true, 3), (true, 4), (false, 5), (false, 6)] {
        assert!(matches!(
            history(&store, &session, failed, Some(&format!("{cursor:032x}"))).await,
            Err(StoreError::NotFound)
        ));
    }
    for (repo, hook) in [("repo", "missing"), ("repo", "foreign"), ("other", "hook")] {
        assert!(matches!(
            with_request_actor(
                "admin".into(),
                store.webhook_history(&session, repo, hook, false, None)
            )
            .await,
            Err(StoreError::NotFound)
        ));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA data_version")
            .fetch_one(&mut *observer)
            .await?,
        version
    );
    drop(observer);
    sqlx::query("INSERT INTO repository_trash(repository_id,revision) VALUES('repo','rev')")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        history(&store, &session, false, None).await,
        Err(StoreError::NotFound)
    ));
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn history_requires_the_original_live_human_admin_session() -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    history(&store, &session, false, None).await?;
    for (actor, change) in [
        ("other", "SELECT 1"),
        ("admin", "UPDATE users SET is_superadmin=0 WHERE id='admin'"),
        (
            "admin",
            "UPDATE users SET is_superadmin=1,kind='agent' WHERE id='admin'",
        ),
        (
            "admin",
            "UPDATE users SET kind='human' WHERE id='admin'; DELETE FROM auth_sessions",
        ),
    ] {
        sqlx::raw_sql(change).execute(store.pool()).await?;
        for hook in ["hook", "missing"] {
            assert!(matches!(
                with_request_actor(
                    actor.into(),
                    store.webhook_history(&session, "repo", hook, true, None)
                )
                .await,
                Err(StoreError::Forbidden)
            ));
        }
    }
    cleanup(store, path).await;
    Ok(())
}
