// SPDX-License-Identifier: GPL-3.0-or-later
use super::{JobAttempts, Store, StoreError};
use crate::{remove_fixture_files, tests::trigger_admin, with_request_actor, ReplayReader};
use serde_json::json;
use std::path::PathBuf;

async fn fixture() -> Result<(Store, PathBuf, String), StoreError> {
    let path = std::env::temp_dir().join(format!("jewel-attempts-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&path).await?;
    let session = trigger_admin(&store).await?;
    sqlx::raw_sql(
        r#"INSERT INTO repositories(id,owner,name,default_branch,visibility)
             VALUES('repo','acme','app','main','private');
           INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
             VALUES('task','repo','App','','single','human_required',1);
           INSERT INTO runs(id,task_id,state) VALUES('run','task','Working');
           INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
             VALUES('a','first','private-a',22,'runner','worker','test','ready',1,'pin-a'),
                   ('b','second','private-b',22,'runner','worker','test','ready',1,'pin-b');
           INSERT INTO server_probes(server_id,last_probe)
             SELECT id,'{"node":{"job_sandbox":1,"job_deadline":1,"job_env_pipe":1}}' FROM servers;
           INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,env,trust_level,max_attempts,workflow_deadline,auto_assign)
             VALUES('j','run','CI','build','[["private-command"]]','{"PRIVATE":"value"}','presubmit',4,unixepoch()+3600,1);"#,
    )
    .execute(store.pool())
    .await?;
    Ok((store, path, session))
}

async fn cleanup(store: Store, path: PathBuf) {
    store.pool().close().await;
    remove_fixture_files(path);
}

async fn bind_target(store: &Store) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
         VALUES('target','deployment','private-target',22,'runner','deploy',' East ','ready',1)",
    )
    .execute(store.pool())
    .await?;
    store.bind_release("run", "target", "digest", "admin").await
}

async fn history(store: &Store, session: &str) -> Result<JobAttempts, StoreError> {
    with_request_actor("admin".into(), store.job_attempts(session, "j")).await
}

async fn reader(session: &str) -> Result<ReplayReader, StoreError> {
    with_request_actor("admin".into(), async {
        ReplayReader::capture(Some(session))
    })
    .await
}

#[test]
fn cross_region_schema_is_optional_and_non_nullable() {
    use utoipa::PartialSchema;

    let schema = json!(super::JobAttempt::schema());
    assert_eq!(schema["properties"]["cross_region"]["type"], "boolean");
    assert!(!schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .any(|key| key == "cross_region"));
}

#[tokio::test]
async fn claim_regions_survive_changes_manual_retry_and_restart() -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    bind_target(&store).await?;
    sqlx::query("UPDATE servers SET region='  eAsT' WHERE id='b'")
        .execute(store.pool())
        .await?;
    let first = store.claim_job("j").await?;
    assert_eq!(first.runner_server_id.as_deref(), Some("b"));
    let original = history(&store, &session).await?;
    let item = &original.items[0];
    assert_eq!(
        json!(item),
        json!({"attempt":1,"server_id":"b","name":"second","role":"worker","cross_region":false,
               "claimed_at":item.claimed_at,"ended_at":null,"state":"running"})
    );

    // SQLite NOCASE folds ASCII only. Both workers now rank equally, so 'a' wins.
    sqlx::raw_sql(
        "UPDATE servers SET region='Öst' WHERE id='target';
         UPDATE servers SET region='öst' WHERE id='a';",
    )
    .execute(store.pool())
    .await?;
    assert_eq!(history(&store, &session).await?, original);
    let queued = store.finish_job_attempt("j", 1, false, None).await?;
    let reader = reader(&session).await?;
    let second = store
        .claim_manual_job("j", Some(queued.state_version), &reader)
        .await?;
    assert_eq!(second.runner_server_id.as_deref(), Some("a"));
    let running = history(&store, &session).await?;
    assert_eq!(running.items[0].cross_region, Some(false));
    assert_eq!(running.items[1].cross_region, Some(true));
    assert_eq!(json!(running.items[1])["cross_region"], true);
    sqlx::query("UPDATE servers SET region='Öst' WHERE id='a'")
        .execute(store.pool())
        .await?;
    store.pool().close().await;
    let store = Store::connect(&path).await?;
    assert_eq!(history(&store, &session).await?, running);
    store.finish_job_attempt("j", 2, true, None).await?;
    for change in [
        "UPDATE job_attempt_regions SET cross_region=1 WHERE attempt=1",
        "DELETE FROM job_attempt_regions WHERE attempt=2",
        "INSERT OR REPLACE INTO job_attempt_regions VALUES('j',2,0)",
        "INSERT INTO job_attempt_regions VALUES('j',3,1)",
    ] {
        assert!(sqlx::query(change).execute(store.pool()).await.is_err());
    }
    let done = history(&store, &session).await?;
    assert_eq!(done.items[0], running.items[0]);
    assert_eq!(done.items[1].cross_region, Some(true));
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn missing_binding_or_blank_region_stays_unknown_after_configuration(
) -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    store.claim_job("j").await?;
    store.finish_job_attempt("j", 1, false, None).await?;
    bind_target(&store).await?;
    sqlx::query("UPDATE servers SET region='   ' WHERE id='target'")
        .execute(store.pool())
        .await?;
    store.claim_job("j").await?;
    store.finish_job_attempt("j", 2, false, None).await?;
    sqlx::raw_sql(
        "UPDATE servers SET region='East' WHERE id='target';
         UPDATE servers SET region='' WHERE role='worker';",
    )
    .execute(store.pool())
    .await?;
    store.claim_job("j").await?;
    store.finish_job_attempt("j", 3, false, None).await?;
    // SQLite trim() leaves tabs in place.
    sqlx::query("UPDATE servers SET region='East' || char(9) WHERE role='worker'")
        .execute(store.pool())
        .await?;
    store.claim_job("j").await?;
    let attempts = history(&store, &session).await?;
    for item in &attempts.items[..3] {
        assert_eq!(item.cross_region, None);
        assert!(json!(item).get("cross_region").is_none());
    }
    assert_eq!(attempts.items[3].cross_region, Some(true));
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn upgrade_never_backfills_region_for_a_running_assignment() -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    bind_target(&store).await?;
    sqlx::raw_sql(
        "DROP TABLE job_attempt_regions;
         UPDATE jobs SET attempts=1,runner_server_id='a',state='running',started_at=CURRENT_TIMESTAMP,
             heartbeat_at=CURRENT_TIMESTAMP,attempt_deadline=unixepoch()+600 WHERE id='j';
         INSERT INTO job_attempts VALUES('j',1,'a','first','worker',unixepoch(),NULL,'running');",
    )
    .execute(store.pool())
    .await?;
    store.pool().close().await;
    let store = Store::connect(&path).await?;
    assert!(
        sqlx::query("INSERT INTO job_attempt_regions VALUES('j',1,1)")
            .execute(store.pool())
            .await
            .is_err()
    );
    let legacy = history(&store, &session).await?;
    assert!(json!(legacy.items[0]).get("cross_region").is_none());
    store.finish_job_attempt("j", 1, false, None).await?;
    store.claim_job("j").await?;
    let retried = history(&store, &session).await?;
    assert_eq!(retried.items[0].cross_region, None);
    assert_eq!(retried.items[1].cross_region, Some(true));
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn automatic_then_manual_claim_preserves_assignment_across_retry_and_restart(
) -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    let before = history(&store, &session).await?;
    assert_eq!(before.attempts, 0);
    assert!(before.items.is_empty());
    let first = store.claim_job("j").await?;
    let claimed: i64 = sqlx::query_scalar("SELECT unixepoch(heartbeat_at) FROM jobs WHERE id='j'")
        .fetch_one(store.pool())
        .await?;
    assert!(claimed > 0);
    assert_eq!(
        serde_json::to_value(history(&store, &session).await?).unwrap(),
        json!({"job_id":"j", "run_id":"run", "attempts":1, "state_version":first.state_version,
            "items":[{"attempt":1,"server_id":"a","name":"first","role":"worker",
                      "claimed_at":claimed,"ended_at":null,"state":"running"}]})
    );
    sqlx::raw_sql(
        "UPDATE servers SET name='renamed',status='offline' WHERE id='a';
                   UPDATE jobs SET started_at=datetime('now','-1 day') WHERE id='j';",
    )
    .execute(store.pool())
    .await?;
    let queued = store
        .finish_job_attempt("j", 1, false, Some("private error"))
        .await?;
    assert_eq!(queued.state, "queued");
    let old = history(&store, &session).await?;
    assert_eq!(old.items[0].state, "requeued");
    assert!(old.items[0].ended_at.unwrap() >= claimed);
    assert_eq!(old.items[0].name, "first");
    let reader = reader(&session).await?;
    assert!(matches!(
        store
            .claim_manual_job("j", Some(first.state_version), &reader)
            .await,
        Err(StoreError::InvalidTransition(_))
    ));
    assert_eq!(history(&store, &session).await?, old);
    let second = store
        .claim_manual_job("j", Some(queued.state_version), &reader)
        .await?;
    assert_eq!(second.runner_server_id.as_deref(), Some("b"));
    assert!(matches!(
        store.finish_job_attempt("j", 1, true, None).await,
        Err(StoreError::Conflict)
    ));
    let running = history(&store, &session).await?;
    assert_eq!(running.attempts, 2);
    assert_eq!(running.items.len(), 2);
    assert_eq!(running.items[0], old.items[0]);
    let last = &running.items[1];
    assert_eq!(last.attempt, 2);
    assert_eq!(last.server_id, "b");
    assert_eq!(last.name, "second");
    assert!(last.claimed_at >= claimed);
    assert_eq!(last.state, "running");
    assert_eq!(last.ended_at, None);
    store.pool().close().await;
    let store = Store::connect(&path).await?;
    assert_eq!(history(&store, &session).await?, running);
    let done = store.finish_job_attempt("j", 2, true, None).await?;
    let final_history = history(&store, &session).await?;
    assert_eq!(final_history.state_version, done.state_version);
    assert_eq!(final_history.items[0], old.items[0]);
    assert_eq!(final_history.items[1].state, "succeeded");
    assert!(final_history.items[1].ended_at.unwrap() >= last.claimed_at);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn trusted_assignment_survives_grant_revocation_and_server_changes() -> Result<(), StoreError>
{
    let (store, path, session) = fixture().await?;
    sqlx::raw_sql(
        "UPDATE servers SET role='trusted' WHERE id='b';
         INSERT INTO server_keys(server_id,ciphertext) VALUES('b',x'01');
         INSERT INTO trusted_workers(server_id,fingerprint,enrolled_by) VALUES('b','pin-b','admin');
         INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch,state)
            VALUES('pr','repo','PR','','agent/run','main','merged');
         INSERT INTO merge_revisions(pr_id,source_oid,target_oid,merge_oid) VALUES('pr','src','base','merged');
         INSERT INTO agent_dispatch(run_id,phase,pr_id) VALUES('run','done','pr');
         INSERT INTO merge_check_subscriptions(run_id,actor,attempt,pr_id) VALUES('run','admin','check','pr');
         UPDATE jobs SET trust_level='postsubmit',graph_id='graph' WHERE id='j';
         INSERT INTO merge_check_jobs(job_id,pr_id,path,instance) VALUES('j','pr','CI','build');
         INSERT INTO workflow_grants(run_id,actor,repository_id,branch,revision,path)
            VALUES('run','admin','repo','main','base','CI');
         INSERT INTO workflow_values(scope,kind,name,revision,wrapped_key,ciphertext)
            VALUES('instance','secret','PRIVATE','v1',x'01',x'02');
         INSERT INTO workflow_bindings(run_id,job,env,scope,kind,name,revision)
            VALUES('run','build','PRIVATE','instance','secret','PRIVATE','v1');
         INSERT INTO trusted_jobs(job_id,run_id,job,attempt,source_oid,merge_oid)
            VALUES('j','run','build','check','src','merged');",
    )
    .execute(store.pool()).await?;
    store.claim_job("j").await?;
    assert!(store.trusted_attempt("j", 1, "b").await?);
    assert_eq!(
        store
            .attempt_policy("j", 1, "b")
            .await?
            .workspace_limit_bytes,
        None
    );
    let store = store
        .with_workflow_parallelism(3)
        .with_workflow_workspace_mib(5);
    let policy = store.attempt_policy("j", 1, "b").await?;
    assert!(policy.trusted);
    assert_eq!(policy.workspace_limit_bytes, Some(1747626));
    assert_eq!(history(&store, &session).await?.items[0].role, "trusted");
    with_request_actor(
        "admin".into(),
        store.revoke_workflow_grant("run", &session, "main", "base", "CI"),
    )
    .await?;
    assert!(store.attempt_policy("j", 1, "b").await.is_err());
    sqlx::query("UPDATE servers SET role='worker',name='changed' WHERE id='b'")
        .execute(store.pool())
        .await?;
    let closed = history(&store, &session).await?;
    assert_eq!(closed.items.len(), 1);
    let item = &closed.items[0];
    assert_eq!(item.server_id, "b");
    assert_eq!(item.role, "trusted");
    assert_eq!(item.name, "second");
    assert_eq!(item.state, "cancelled");
    assert!(item.ended_at.unwrap() >= item.claimed_at);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn failed_history_or_audit_write_rolls_back_the_claim() -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    bind_target(&store).await?;
    let reader = reader(&session).await?;
    let before = store.job("j").await?;
    let manual = || store.claim_manual_job("j", Some(before.state_version), &reader);
    sqlx::query(
        "CREATE TRIGGER ignore_region BEFORE INSERT ON job_attempt_regions BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(store.pool())
    .await?;
    assert!(matches!(
        store.claim_job("j").await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(manual().await, Err(StoreError::Conflict)));
    assert_eq!(store.job("j").await?, before);
    assert!(history(&store, &session).await?.items.is_empty());
    sqlx::query("DROP TRIGGER ignore_region")
        .execute(store.pool())
        .await?;
    sqlx::query(
        "CREATE TRIGGER reject_record BEFORE INSERT ON job_attempts
                 BEGIN SELECT RAISE(ABORT,'interrupted'); END",
    )
    .execute(store.pool())
    .await?;
    assert!(matches!(
        store.claim_job("j").await,
        Err(StoreError::Database(_))
    ));
    assert!(matches!(manual().await, Err(StoreError::Database(_))));
    assert_eq!(store.job("j").await?, before);
    assert!(history(&store, &session).await?.items.is_empty());
    sqlx::raw_sql("DROP TRIGGER reject_record;
                   CREATE TRIGGER ignore_record BEFORE INSERT ON job_attempts BEGIN SELECT RAISE(IGNORE); END;")
        .execute(store.pool()).await?;
    assert!(matches!(
        store.claim_job("j").await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(store.job("j").await?, before);
    sqlx::raw_sql("DROP TRIGGER ignore_record;
                   CREATE TRIGGER reject_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'interrupted'); END;")
        .execute(store.pool()).await?;
    assert!(matches!(manual().await, Err(StoreError::Database(_))));
    assert_eq!(store.job("j").await?, before);
    assert!(history(&store, &session).await?.items.is_empty());
    sqlx::query("DROP TRIGGER reject_audit")
        .execute(store.pool())
        .await?;
    manual().await?;
    let committed = history(&store, &session).await?;
    assert_eq!(committed.items.len(), 1);
    assert_eq!(committed.items[0].cross_region, Some(true));
    let audits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE event->>'$.kind'='job.execute'")
            .fetch_one(store.pool())
            .await?;
    assert_eq!(audits, 1);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn orphan_recovery_timeout_and_cancellation_close_only_the_running_attempt(
) -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    store.claim_job("j").await?;
    sqlx::query("UPDATE jobs SET heartbeat_at=datetime('now','-1 hour')")
        .execute(store.pool())
        .await?;
    assert_eq!(store.recover_orphaned_jobs(60).await?, 1);
    store.claim_job("j").await?;
    sqlx::query("UPDATE jobs SET attempt_deadline=unixepoch()")
        .execute(store.pool())
        .await?;
    assert_eq!(store.expire_jobs().await?, 1);
    store.retry_job("j").await?;
    let prior = history(&store, &session).await?;
    store.cancel_job("j").await?;
    assert_eq!(history(&store, &session).await?.items, prior.items);
    store.retry_job("j").await?;
    store.claim_job("j").await?;
    store.cancel_job("j").await?;
    let closed = history(&store, &session).await?;
    assert_eq!(closed.attempts, 3);
    assert_eq!(
        closed
            .items
            .iter()
            .map(|i| i.state.as_str())
            .collect::<Vec<_>>(),
        ["requeued", "failed", "cancelled"]
    );
    assert!(closed
        .items
        .iter()
        .all(|i| i.ended_at.is_some_and(|end| end >= i.claimed_at)));
    for change in [
        "UPDATE job_attempts SET state='succeeded' WHERE attempt=2",
        "UPDATE job_attempts SET name='other' WHERE attempt=1",
        "DELETE FROM job_attempts WHERE attempt=3",
        "INSERT OR REPLACE INTO job_attempts SELECT * FROM job_attempts WHERE attempt=1",
    ] {
        assert!(sqlx::query(change).execute(store.pool()).await.is_err());
    }
    assert_eq!(history(&store, &session).await?, closed);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn upgrade_never_attributes_legacy_claims_even_when_the_runner_is_known(
) -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    sqlx::raw_sql("DROP TRIGGER end_job_attempt; DROP TABLE job_attempt_regions; DROP TABLE job_attempts;
                   UPDATE jobs SET attempts=2,runner_server_id='a',state='running',
                       started_at=CURRENT_TIMESTAMP,heartbeat_at=CURRENT_TIMESTAMP,attempt_deadline=unixepoch()+600;")
        .execute(store.pool()).await?;
    store.pool().close().await;
    let store = Store::connect(&path).await?;
    let legacy = history(&store, &session).await?;
    assert_eq!(legacy.attempts, 2);
    assert!(legacy.items.is_empty());
    store.cancel_job("j").await?;
    assert!(history(&store, &session).await?.items.is_empty());
    store.retry_job("j").await?;
    store.claim_job("j").await?;
    store.finish_job_attempt("j", 3, true, None).await?;
    store.pool().close().await;
    let store = Store::connect(&path).await?;
    let upgraded = history(&store, &session).await?;
    assert_eq!(upgraded.attempts, 3);
    assert_eq!(upgraded.items.len(), 1);
    assert_eq!(upgraded.items[0].attempt, 3);
    assert_eq!(upgraded.items[0].state, "succeeded");
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn checks_current_human_admin_before_job_existence() -> Result<(), StoreError> {
    let (store, path, session) = fixture().await?;
    store.claim_job("j").await?;
    assert!(matches!(
        with_request_actor("api-token".into(), store.job_attempts(&session, "j")).await,
        Err(StoreError::Forbidden)
    ));
    let missing = || with_request_actor("admin".into(), store.job_attempts(&session, "missing"));
    assert!(matches!(missing().await, Err(StoreError::NotFound)));
    assert_eq!(history(&store, &session).await?.items.len(), 1);
    for change in [
        "UPDATE users SET is_superadmin=0",
        "UPDATE users SET is_superadmin=1,kind='bot'",
        "UPDATE users SET kind='human'; UPDATE auth_accounts SET must_change_password=1",
        "UPDATE auth_accounts SET must_change_password=0; UPDATE auth_sessions SET expires_at=CURRENT_TIMESTAMP",
    ] {
        sqlx::raw_sql(change).execute(store.pool()).await?;
        assert!(matches!(history(&store, &session).await, Err(StoreError::Forbidden)));
        assert!(matches!(missing().await, Err(StoreError::Forbidden)));
    }
    let fresh = store.issue_password_session("admin", "unused").await?;
    assert_eq!(history(&store, &fresh).await?.items.len(), 1);
    store.revoke_session(&fresh).await?;
    assert!(matches!(
        history(&store, &fresh).await,
        Err(StoreError::Forbidden)
    ));
    cleanup(store, path).await;
    Ok(())
}
