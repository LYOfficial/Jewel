// SPDX-License-Identifier: GPL-3.0-or-later
use super::{tests, RollbackComparison, Store, StoreError};
use crate::{with_request_actor, ReleaseOutcome};
use std::path::PathBuf;

const OLD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn queue(store: &Store, id: &str, revision: &str, held: bool) -> Result<(), StoreError> {
    let phase = if held { "awaiting_approval" } else { "queued" };
    sqlx::query("INSERT INTO runs(id,task_id,state) VALUES('run-'||?,'source','Merged')")
        .bind(id)
        .execute(store.pool())
        .await?;
    sqlx::query(
        "INSERT INTO deployments(id,run_id,server_id,revision,state,health)
         VALUES(?1,'run-'||?1,'s',?2,?3,'pending')",
    )
    .bind(id)
    .bind(revision)
    .bind(phase)
    .execute(store.pool())
    .await?;
    sqlx::query("INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase,require_approval)
                 VALUES('run-'||?1,'s',?1,'digest',?2,?3)")
        .bind(id).bind(phase).bind(held).execute(store.pool()).await?;
    Ok(())
}

async fn deliver(store: &Store, id: &str, outcome: ReleaseOutcome) -> Result<(), StoreError> {
    let claimed = store.claim_deployment(id).await?;
    if outcome == ReleaseOutcome::RolledBack {
        assert_eq!(claimed.rollback_revision.as_deref(), Some(OLD));
    }
    store.start_release_plan(id, &[], false).await?;
    store
        .finish_release(id, outcome, "private diagnostic")
        .await
}

async fn pair() -> Result<(Store, PathBuf, String), StoreError> {
    let (store, path) = tests::setup().await?;
    queue(&store, "old", OLD, false).await?;
    deliver(&store, "old", ReleaseOutcome::Healthy).await?;
    queue(&store, "bad", BAD, false).await?;
    deliver(&store, "bad", ReleaseOutcome::RolledBack).await?;
    let session = store.issue_password_session("admin", "test").await?;
    Ok((store, path, session))
}

async fn compare(store: &Store, session: &str) -> Result<RollbackComparison, StoreError> {
    with_request_actor("admin".into(), store.rollback_comparison("bad", session)).await
}

#[tokio::test]
async fn approval_order_and_later_success_do_not_move_the_comparison() -> Result<(), StoreError> {
    let (store, path) = tests::setup().await?;
    let session = store.issue_password_session("admin", "test").await?;
    sqlx::query("UPDATE servers SET status='ready',host_key_confirmed=1")
        .execute(store.pool())
        .await?;
    // Approve in creation order, then claim the second release first.
    let held = [("bad", BAD), ("old", OLD), ("later", OLD)];
    for (id, revision) in held {
        queue(&store, id, revision, true).await?;
    }
    for (id, revision) in held {
        with_request_actor(
            "admin".into(),
            store.decide_release(id, &session, "s", revision, true),
        )
        .await?;
    }
    deliver(&store, "old", ReleaseOutcome::Healthy).await?;
    deliver(&store, "bad", ReleaseOutcome::RolledBack).await?;
    let expected = RollbackComparison {
        deployment_id: "bad".into(),
        run_id: "run-bad".into(),
        server_id: "s".into(),
        revision: BAD.into(),
        rollback_revision: OLD.into(),
        previous_deployment_id: "old".into(),
        repository_id: "repo".into(),
        repository_owner: "team".into(),
        repository_name: "app".into(),
        task_id: store.release("run-bad").await?.follow_up_task_id.unwrap(),
    };
    assert_eq!(compare(&store, &session).await?, expected);
    deliver(&store, "later", ReleaseOutcome::Healthy).await?;
    sqlx::raw_sql(
        "UPDATE deployments SET updated_at=CURRENT_TIMESTAMP;
         UPDATE repositories SET default_branch='next' WHERE id='repo'",
    )
    .execute(store.pool())
    .await?;
    let audits: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
        .fetch_one(store.pool())
        .await?;
    assert_eq!(compare(&store, &session).await?, expected);
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT (SELECT count(*) FROM runs)=3
             AND (SELECT count(*) FROM audit_log)=? AND NOT EXISTS(SELECT 1 FROM agent_dispatch)"
        )
        .bind(audits)
        .fetch_one(store.pool())
        .await?
    );
    sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        compare(&store, &session).await,
        Err(StoreError::Forbidden)
    ));
    sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
        .execute(store.pool())
        .await?;
    store.revoke_session(&session).await?;
    assert!(matches!(
        compare(&store, &session).await,
        Err(StoreError::Forbidden)
    ));
    store.pool().close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn previous_release_must_be_healthy_managed_and_exactly_linked() -> Result<(), StoreError> {
    let (store, path, session) = pair().await?;
    sqlx::raw_sql("INSERT INTO servers(id,name,host,port,user,role,region)
                       VALUES('alt','alt','localhost',22,'user','deploy','local');
                   INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                       VALUES('another','other','Publish','','group','auto',2);
                   INSERT INTO runs(id,task_id,state) VALUES('unrelated','source','Succeeded');
                   INSERT INTO deployments(id,run_id,server_id,revision,state,health,updated_at)
                       SELECT 'manual','unrelated','s',revision,'succeeded','healthy',updated_at
                       FROM deployments WHERE id='old'")
        .execute(store.pool()).await?;
    assert_eq!(
        compare(&store, &session).await?.previous_deployment_id,
        "old"
    );
    for sql in [
        "UPDATE deployments SET health='failed' WHERE id='old'",
        "UPDATE deployments SET health='healthy',state='failed' WHERE id='old'",
        "UPDATE deployments SET state='succeeded' WHERE id='old'; UPDATE runs SET state='NeedsHuman' WHERE id='run-old'",
        "UPDATE runs SET state='Succeeded',task_id='another' WHERE id='run-old'",
        "UPDATE runs SET task_id='source' WHERE id='run-old'; UPDATE run_releases SET phase='inspection' WHERE deployment_id='old'",
        "UPDATE run_releases SET phase='finished',run_id='unrelated' WHERE deployment_id='old'",
        "UPDATE run_releases SET run_id='run-old',server_id='alt' WHERE deployment_id='old'",
        "UPDATE deployments SET server_id='alt' WHERE id='old'",
        "UPDATE deployments SET server_id='s' WHERE id='old'; UPDATE run_releases SET server_id='s',follow_up_task_id='another' WHERE deployment_id='old'",
        "UPDATE run_releases SET follow_up_task_id=NULL WHERE deployment_id='old'; INSERT INTO manual_deployment_claims VALUES('old','hash',1,'steps','undo')",
        "DELETE FROM manual_deployment_claims; DELETE FROM run_releases WHERE deployment_id='old'",
    ] {
        sqlx::raw_sql(sql).execute(store.pool()).await?;
        assert!(matches!(compare(&store, &session).await, Err(StoreError::Conflict)), "{sql}");
    }
    store.pool().close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn claim_winner_cannot_be_replaced_by_an_older_matching_revision() -> Result<(), StoreError> {
    let (store, path) = tests::setup().await?;
    let session = store.issue_password_session("admin", "test").await?;
    for id in ["first", "old"] {
        queue(&store, id, OLD, false).await?;
    }
    deliver(&store, "old", ReleaseOutcome::Healthy).await?;
    deliver(&store, "first", ReleaseOutcome::Healthy).await?;
    queue(&store, "bad", BAD, false).await?;
    deliver(&store, "bad", ReleaseOutcome::RolledBack).await?;
    assert_eq!(
        compare(&store, &session).await?.previous_deployment_id,
        "old"
    );
    sqlx::query("UPDATE deployments SET revision=? WHERE id='old'")
        .bind("c".repeat(40))
        .execute(store.pool())
        .await?;
    assert!(matches!(
        compare(&store, &session).await,
        Err(StoreError::Conflict)
    ));
    store.pool().close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn legacy_history_still_requires_two_distinct_full_commit_ids() -> Result<(), StoreError> {
    let (store, path, session) = pair().await?;
    sqlx::raw_sql("DELETE FROM run_events; UPDATE deployments SET updated_at=CURRENT_TIMESTAMP")
        .execute(store.pool())
        .await?;
    assert_eq!(
        compare(&store, &session).await?.previous_deployment_id,
        "old"
    );
    sqlx::query("UPDATE deployments SET updated_at=datetime('now','+1 day') WHERE id='old'")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        compare(&store, &session).await,
        Err(StoreError::Conflict)
    ));
    sqlx::query("UPDATE deployments SET updated_at=CURRENT_TIMESTAMP")
        .execute(store.pool())
        .await?;
    for (revision, rollback, valid) in [
        (BAD.to_owned(), OLD.to_uppercase(), false),
        (BAD.to_uppercase(), OLD.to_owned(), false),
        ("g".repeat(40), OLD.to_owned(), false),
        (BAD.to_owned(), "0".repeat(40), false),
        (BAD.to_owned(), BAD.to_owned(), false),
        ("a".repeat(39), "b".repeat(39), false),
        (BAD.to_owned(), "a".repeat(64), false),
        ("b".repeat(64), "a".repeat(64), true),
    ] {
        sqlx::query(
            "UPDATE deployments SET revision=CASE id WHEN 'bad' THEN ?1 ELSE ?2 END,
            rollback_revision=CASE id WHEN 'bad' THEN ?2 END",
        )
        .bind(&revision)
        .bind(&rollback)
        .execute(store.pool())
        .await?;
        sqlx::query("UPDATE tasks SET description=json_set(description,'$.revision',?,'$.rollback_revision',?) WHERE id<>'source'")
            .bind(&revision).bind(&rollback).execute(store.pool()).await?;
        let result = compare(&store, &session).await;
        if valid {
            assert_eq!(result?.rollback_revision, rollback);
        } else {
            assert!(
                matches!(result, Err(StoreError::Conflict)),
                "{revision} {rollback}"
            );
        }
    }
    sqlx::query("UPDATE tasks SET description=json_set(description,'$.server_id','wrong') WHERE id<>'source'")
        .execute(store.pool()).await?;
    assert!(matches!(
        compare(&store, &session).await,
        Err(StoreError::Conflict)
    ));
    sqlx::raw_sql("UPDATE deployments SET rollback_revision=NULL WHERE id='bad';
        UPDATE tasks SET description=json_set(description,'$.server_id','s','$.rollback_revision',NULL)
        WHERE id<>'source'").execute(store.pool()).await?;
    assert!(matches!(
        compare(&store, &session).await,
        Err(StoreError::Conflict)
    ));
    store.pool().close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn only_a_completed_rollback_is_applicable() -> Result<(), StoreError> {
    for outcome in [ReleaseOutcome::Failed, ReleaseOutcome::RollbackFailed] {
        let (store, path, session, _) = tests::fixture(outcome).await?;
        for id in ["d", "missing"] {
            let result =
                with_request_actor("admin".into(), store.rollback_comparison(id, &session)).await;
            assert!(matches!(result, Err(StoreError::NotFound)));
        }
        store.pool().close().await;
        crate::remove_fixture_files(path);
    }
    Ok(())
}
