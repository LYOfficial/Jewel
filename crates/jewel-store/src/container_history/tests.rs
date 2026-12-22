// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{remove_fixture_files, with_request_actor};
use std::path::Path;

const ID: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

fn stats(rx: u64) -> ContainerStats {
    ContainerStats {
        cpu: Some(200.25),
        memory: Some(u64::MAX - 1),
        limit: Some(u64::MAX),
        rx,
        tx: u64::MAX,
        read: u64::MAX,
        write: u64::MAX,
    }
}

async fn fixture(
    test: impl std::ops::AsyncFnOnce(&Store, &Path, &ServerRecord, &str) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("container-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&path).await?;
    sqlx::raw_sql(
        "INSERT INTO users(id,username,display_name,is_superadmin) VALUES
            ('a','admin','Admin',1),('m','member','Member',0);
         INSERT INTO auth_accounts(user_id,password_hash,must_change_password)
            VALUES('a','unused',0),('m','unused',0);
         INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
            VALUES('s','first','host',22,'runner','deploy','east','ready',1,'pin'),
                  ('t','other','other',22,'runner','deploy','east','ready',1,'other-pin');
         INSERT INTO server_grants VALUES('s','m',0,1,0,0),('t','m',0,1,0,0);",
    )
    .execute(store.pool())
    .await?;
    let server = store.server("s").await?;
    let session = store.issue_password_session("m", "unused").await?;
    let result = with_request_actor("m".into(), test(&store, &path, &server, &session)).await;
    store.pool.close().await;
    remove_fixture_files(path);
    result
}

#[tokio::test]
async fn same_second_order_and_full_counters_survive_restart_and_restore() -> Result<(), StoreError>
{
    fixture(async |store, path, server, session| {
        let full = stats(u64::MAX);
        let missing = ContainerStats {
            cpu: None,
            memory: None,
            limit: None,
            ..stats(0)
        };
        for value in [&full, &missing] {
            store
                .record_container_stats(session, server, ID, value)
                .await?;
        }
        // Make the tie deterministic even if the writes crossed a clock tick.
        sqlx::query("UPDATE container_history SET sampled_at='2026-12-21 01:02:03'")
            .execute(store.pool())
            .await?;
        store.pool.close().await;
        let backup = path.with_extension("snapshot");
        Store::offline_snapshot(path, Some(&backup)).await?;
        for db in [path, backup.as_path()] {
            let reopened = Store::connect(db).await?;
            let items = reopened.container_history(session, server, ID).await?;
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].sampled_at, "2026-12-21 01:02:03");
            assert_eq!(items[0].stats, missing);
            assert_eq!(items[1].stats, full);
            reopened.pool.close().await;
        }
        remove_fixture_files(backup);
        Ok(())
    })
    .await
}

async fn denied(store: &Store, session: &str, server: &ServerRecord) {
    assert!(matches!(
        store.container_history(session, server, ID).await,
        Err(StoreError::Forbidden)
    ));
    assert!(matches!(
        store
            .record_container_stats(session, server, ID, &stats(0))
            .await,
        Err(StoreError::Forbidden)
    ));
}

#[tokio::test]
async fn exact_session_and_operate_are_rechecked_after_waiting_for_the_writer(
) -> Result<(), StoreError> {
    fixture(async |store, _, server, session| {
        let admin = store.issue_password_session("a", "unused").await?;
        let other = store.issue_password_session("m", "unused").await?;
        denied(store, &admin, server).await;
        store.revoke_session(session).await?;
        denied(store, session, server).await;
        store
            .record_container_stats(&other, server, ID, &stats(1))
            .await?;

        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "UPDATE server_grants SET manage=1,operate=0,deploy=1,can_use=1 WHERE server_id='s'",
        )
        .execute(&mut *tx)
        .await?;
        let sample = stats(2);
        let pending = store.record_container_stats(&other, server, ID, &sample);
        tokio::pin!(pending);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                .await
                .is_err()
        );
        tx.commit().await?;
        assert!(matches!(pending.await, Err(StoreError::Forbidden)));
        denied(store, &other, server).await;

        with_request_actor("a".into(), async {
            let items = store.container_history(&admin, server, ID).await?;
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].stats, stats(1));
            store
                .record_container_stats(&admin, server, ID, &stats(3))
                .await?;
            sqlx::query("UPDATE users SET kind='agent' WHERE id='a'")
                .execute(store.pool())
                .await?;
            denied(store, &admin, server).await;
            Ok(())
        })
        .await
    })
    .await
}

#[tokio::test]
async fn history_is_bound_to_server_container_and_pinned_endpoint() -> Result<(), StoreError> {
    fixture(async |store, _, server, session| {
        store
            .record_container_stats(session, server, ID, &stats(1))
            .await?;
        let other = store.server("t").await?;
        assert!(store
            .container_history(session, &other, ID)
            .await?
            .is_empty());
        assert!(store
            .container_history(session, server, &"a".repeat(64))
            .await?
            .is_empty());
        for update in [
            "UPDATE servers SET status='offline' WHERE id='s'",
            "UPDATE servers SET status='ready',role='worker' WHERE id='s'",
            "UPDATE servers SET role='deploy',host_key_confirmed=0 WHERE id='s'",
        ] {
            sqlx::query(update).execute(store.pool()).await?;
            denied(store, session, server).await;
            denied(store, session, &store.server("s").await?).await;
        }
        sqlx::query("UPDATE servers SET host_key_confirmed=1,name='renamed' WHERE id='s'")
            .execute(store.pool())
            .await?;
        assert_eq!(store.container_history(session, server, ID).await?.len(), 1);
        let mut previous = server.clone();
        for update in [
            "UPDATE servers SET port=2222 WHERE id='s'",
            "UPDATE servers SET user='changed' WHERE id='s'",
            "UPDATE servers SET host='replacement' WHERE id='s'",
            "UPDATE servers SET host_key_fingerprint='new-pin' WHERE id='s'",
        ] {
            sqlx::query(update).execute(store.pool()).await?;
            denied(store, session, &previous).await;
            previous = store.server("s").await?;
            assert!(store
                .container_history(session, &previous, ID)
                .await?
                .is_empty());
            store
                .record_container_stats(session, &previous, ID, &stats(2))
                .await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn malformed_samples_and_container_ids_fail_closed() -> Result<(), StoreError> {
    fixture(async |store, _, server, session| {
        for id in [
            ID[..63].to_string(),
            format!("{ID}0"),
            ID.to_uppercase(),
            "g".repeat(64),
        ] {
            assert!(store
                .record_container_stats(session, server, &id, &stats(0))
                .await
                .is_err());
            assert!(store.container_history(session, server, &id).await.is_err());
        }
        for cpu in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
            let sample = ContainerStats {
                cpu: Some(cpu),
                ..stats(0)
            };
            assert!(store
                .record_container_stats(session, server, ID, &sample)
                .await
                .is_err());
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM container_history")
            .fetch_one(store.pool())
            .await?;
        assert_eq!(count, 0);
        let mut sample = stats(0);
        sample.cpu = Some(f64::MAX);
        store
            .record_container_stats(session, server, ID, &sample)
            .await?;
        assert_eq!(
            store.container_history(session, server, ID).await?[0].stats,
            sample
        );
        sqlx::query("UPDATE container_history SET rx='18446744073709551616'")
            .execute(store.pool())
            .await?;
        assert!(store.container_history(session, server, ID).await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn both_bounds_are_physical_and_pruning_is_atomic() -> Result<(), StoreError> {
    fixture(async |store, _, server, session| {
        let other = store.server("t").await?;
        store.record_container_stats(session, &other, ID, &stats(1)).await?;
        let oldest = "0".repeat(64);
        store.record_container_stats(session, server, &oldest, &stats(2)).await?;
        // Seed distinct containers in one transaction to avoid hundreds of fsyncs.
        sqlx::query(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<487)
             INSERT INTO container_history(server_id,target_pin,container_id,rx,tx,read,write)
             SELECT server_id,target_pin,printf('%064x',i),rx,tx,read,write FROM n
             CROSS JOIN container_history WHERE server_id='s'",
        ).execute(store.pool()).await?;
        for rx in 0..25 {
            store.record_container_stats(session, server, ID, &stats(rx)).await?;
        }
        let items = store.container_history(session, server, ID).await?;
        assert_eq!(items.len(), 24);
        assert_eq!((items[0].stats.rx, items[23].stats.rx), (24, 1));
        assert_eq!(store.container_history(session, server, &oldest).await?.len(), 1);
        let next = "f".repeat(64);
        sqlx::query("CREATE TRIGGER fail_prune BEFORE DELETE ON container_history
            BEGIN SELECT RAISE(ABORT,'prune failed'); END")
            .execute(store.pool()).await?;
        assert!(store.record_container_stats(session, server, &next, &stats(3)).await.is_err());
        assert!(store.container_history(session, server, &next).await?.is_empty());
        sqlx::query("DROP TRIGGER fail_prune").execute(store.pool()).await?;
        store.record_container_stats(session, server, &next, &stats(3)).await?;
        assert!(store.container_history(session, server, &oldest).await?.is_empty());
        assert_eq!(store.container_history(session, &other, ID).await?.len(), 1);
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT count(*),count(*) FILTER(WHERE container_id=?) FROM container_history WHERE server_id='s'",
        ).bind(ID).fetch_one(store.pool()).await?;
        assert_eq!(counts, (512, 24));
        Ok(())
    }).await
}
