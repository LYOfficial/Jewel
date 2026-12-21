// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    remove_fixture_files, with_request_actor, CreateJobInput, ReplayReader, Store, StoreError,
};
use std::{path::PathBuf, sync::Arc};
use tokio::{sync::Barrier, task::JoinSet};

async fn fixture(limit: u16) -> Result<(Store, PathBuf), StoreError> {
    let path = std::env::temp_dir().join(format!("jewel-parallelism-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&path)
        .await?
        .with_workflow_parallelism(limit);
    sqlx::raw_sql(
        r#"INSERT INTO repositories(id,owner,name,default_branch,visibility)
            VALUES('repo','acme','app','main','private');
        INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
            VALUES('task','repo','App','','single','human_required',1);
        INSERT INTO runs(id,task_id,state) VALUES('run','task','Working');
        INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,capacity)
            VALUES('a','first','first',22,'runner','worker','test','ready',1,1),
                  ('b','second','second',22,'runner','worker','test','ready',1,3);
        INSERT INTO server_probes(server_id,last_probe)
            SELECT id,'{"node":{"job_sandbox":1,"job_deadline":1}}' FROM servers;"#,
    )
    .execute(store.pool())
    .await?;
    Ok((store, path))
}

async fn cleanup(store: Store, path: PathBuf) {
    store.pool().close().await;
    remove_fixture_files(path);
}

fn job(key: &str) -> CreateJobInput<'_> {
    CreateJobInput {
        run_id: "run",
        workflow_name: "CI",
        job_key: key,
        needs: "[]",
        matrix: "{}",
        commands: r#"[["true"]]"#,
        env: "{}",
        step_env: "[]",
        required_labels: "[]",
        trust_level: "presubmit",
        runner_server_id: None,
        skipped: false,
        max_attempts: 2,
        timeout_minutes: 30,
        workflow_timeout_minutes: 360,
    }
}

async fn enqueue(store: &Store, ids: &[&str]) -> Result<(), StoreError> {
    let jobs: Vec<_> = ids.iter().map(|&id| (id, job(id))).collect();
    store.create_jobs_for(&jobs, None).await?;
    Ok(())
}

async fn queued(store: &Store, limit: i64) -> Result<Vec<String>, StoreError> {
    Ok(store
        .queued_jobs(limit)
        .await?
        .into_iter()
        .map(|j| j.id)
        .collect())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_claims_share_two_slots_across_pools_and_workers() -> Result<(), StoreError> {
    let (store, path) = fixture(2).await?;
    let peer = Store::connect(&path).await?.with_workflow_parallelism(2);
    let ids = ["one", "two", "three", "four"];
    enqueue(&store, &ids).await?;
    let before = store.jobs_for_run("run").await?;
    assert_eq!(before.len(), ids.len());
    let start = Arc::new(Barrier::new(ids.len()));
    let mut claims = JoinSet::new();
    for (index, job) in before.into_iter().enumerate() {
        let client = if index % 2 == 0 {
            store.clone()
        } else {
            peer.clone()
        };
        let start = start.clone();
        claims.spawn(async move {
            start.wait().await;
            let result = client.claim_job(&job.id).await;
            (job, result)
        });
    }
    let mut winners = 0;
    while let Some(task) = claims.join_next().await {
        let (before, result) = task.unwrap();
        let persisted = store.job(&before.id).await?;
        match result {
            Ok(running) => {
                assert_eq!(persisted, running);
                assert_eq!(running.state, "running");
                assert_eq!(running.attempts, 1);
                assert_eq!(running.state_version, before.state_version + 1);
                winners += 1;
            }
            Err(StoreError::Conflict) => assert_eq!(persisted, before),
            Err(error) => return Err(error),
        }
    }
    assert_eq!(winners, 2);
    assert!(store.queued_jobs(10).await?.is_empty());
    peer.pool().close().await;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn full_graph_rejects_both_claims_and_is_filtered_before_limit() -> Result<(), StoreError> {
    let (store, path) = fixture(1).await?;
    let store = store.with_workflow_workspace_mib(5);
    let session = crate::tests::trigger_admin(&store).await?;
    let reader = with_request_actor("admin".into(), async {
        ReplayReader::capture(Some(&session))
    })
    .await?;
    enqueue(&store, &["first", "waiting"]).await?;
    // Same run and workflow name, but a separate enqueue gets its own graph_id.
    enqueue(&store, &["other"]).await?;
    assert_eq!(queued(&store, 2).await?, ["first", "other"]);
    let waiting = store.job("waiting").await?;
    let manual = || store.claim_manual_job("waiting", Some(waiting.state_version), &reader);
    let first = store.claim_job("first").await?;
    let server = first.runner_server_id.as_deref().unwrap();
    let policy = store.attempt_policy("first", 1, server).await?;
    assert!(!policy.trusted);
    assert_eq!(policy.workspace_limit_bytes, Some(5 << 20));
    assert!(store.attempt_policy("first", 2, server).await.is_err());
    assert!(store.attempt_policy("first", 1, "wrong").await.is_err());
    assert!(matches!(manual().await, Err(StoreError::Conflict)));
    assert_eq!(store.job("waiting").await?, waiting);
    assert!(matches!(
        store.claim_job("waiting").await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(store.job("waiting").await?, waiting);
    assert_eq!(queued(&store, 1).await?, ["other"]);
    store.claim_job("other").await?;
    store.finish_job_attempt("first", 1, true, None).await?;
    assert!(store.attempt_policy("first", 1, server).await.is_err());
    assert_eq!(queued(&store, 1).await?, ["waiting"]);
    let running = manual().await?;
    let policy = store
        .attempt_policy("waiting", 1, running.runner_server_id.as_deref().unwrap())
        .await?;
    assert_eq!(policy.workspace_limit_bytes, Some(5 << 20));
    assert_eq!(running.attempts, 1);
    assert_eq!(running.state_version, waiting.state_version + 1);
    let executions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE event->>'$.kind'='job.execute' AND event->>'$.job_id'='waiting'",
    ).fetch_one(store.pool()).await?;
    assert_eq!(executions, 1);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn lower_limit_after_restart_preserves_running_attempts() -> Result<(), StoreError> {
    let (store, path) = fixture(2).await?;
    enqueue(&store, &["one", "two", "next"]).await?;
    let one = store.claim_job("one").await?;
    assert_eq!(queued(&store, 10).await?, ["two"]);
    let two = store.claim_job("two").await?;
    let next = store.job("next").await?;
    store.pool().close().await;

    let store = Store::connect(&path).await?.with_workflow_parallelism(1);
    for running in [one, two] {
        assert_eq!(store.job(&running.id).await?, running);
        assert!(
            store
                .job_attempt_active(&running.id, running.attempts)
                .await?
        );
        assert!(store.queued_jobs(1).await?.is_empty());
        assert!(matches!(
            store.claim_job("next").await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.job("next").await?, next);
        store
            .finish_job_attempt(&running.id, running.attempts, true, None)
            .await?;
    }
    assert_eq!(queued(&store, 1).await?, ["next"]);
    store.claim_job("next").await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn zero_and_default_allow_siblings_of_running_jobs_after_restart() -> Result<(), StoreError> {
    let (store, path) = fixture(1).await?;
    enqueue(&store, &["one", "two", "three"]).await?;
    store.claim_job("one").await?;
    assert!(store.queued_jobs(1).await?.is_empty());
    store.pool().close().await;

    let store = Store::connect(&path).await?.with_workflow_parallelism(0);
    assert_eq!(queued(&store, 1).await?, ["two"]);
    store.claim_job("two").await?;
    store.pool().close().await;

    let store = Store::connect(&path).await?;
    assert_eq!(queued(&store, 1).await?, ["three"]);
    store.claim_job("three").await?;
    assert!(store.job_attempt_active("one", 1).await?);
    assert!(store.job_attempt_active("two", 1).await?);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn legacy_null_and_empty_graph_ids_do_not_share_slots() -> Result<(), StoreError> {
    let (store, path) = fixture(1).await?;
    let store = store.with_workflow_workspace_mib(10);
    enqueue(&store, &["old1", "old2", "empty1", "empty2"]).await?;
    sqlx::query("UPDATE jobs SET graph_id=CASE WHEN id LIKE 'empty%' THEN '' END")
        .execute(store.pool())
        .await?;
    assert_eq!(
        queued(&store, 10).await?,
        ["old1", "old2", "empty1", "empty2"]
    );
    for id in ["old1", "empty1"] {
        let job = store.claim_job(id).await?;
        let policy = store
            .attempt_policy(id, 1, job.runner_server_id.as_deref().unwrap())
            .await?;
        assert_eq!(policy.workspace_limit_bytes, None);
    }
    assert_eq!(queued(&store, 10).await?, ["old2", "empty2"]);
    store.claim_job("old2").await?;
    store.claim_job("empty2").await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn expired_attempt_counts_until_its_running_state_is_reconciled() -> Result<(), StoreError> {
    let (store, path) = fixture(1).await?;
    enqueue(&store, &["late", "next"]).await?;
    store.claim_job("late").await?;
    sqlx::query("UPDATE jobs SET attempt_deadline=unixepoch()-1 WHERE id='late'")
        .execute(store.pool())
        .await?;
    assert!(!store.job_attempt_active("late", 1).await?);
    assert_eq!(store.job("late").await?.state, "running");
    assert!(store.queued_jobs(1).await?.is_empty());
    assert!(matches!(
        store.claim_job("next").await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(store.expire_jobs().await?, 1);
    assert_eq!(queued(&store, 1).await?, ["next"]);
    store.claim_job("next").await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn spare_slots_preserve_dependencies_and_worker_capacity() -> Result<(), StoreError> {
    let (store, path) = fixture(2).await?;
    let pinned = |key| CreateJobInput {
        runner_server_id: Some("a"),
        ..job(key)
    };
    let jobs = [
        ("build", pinned("build")),
        (
            "test",
            CreateJobInput {
                needs: r#"["build"]"#,
                ..pinned("test")
            },
        ),
        ("lint", pinned("lint")),
    ];
    store.create_jobs_for(&jobs, None).await?;
    assert_eq!(queued(&store, 10).await?, ["build", "lint"]);
    assert!(matches!(
        store.claim_job("test").await,
        Err(StoreError::InvalidTransition(_))
    ));
    store.claim_job("build").await?;
    assert!(store.queued_jobs(10).await?.is_empty());
    assert!(matches!(
        store.claim_job("lint").await,
        Err(StoreError::Conflict)
    ));
    store.finish_job_attempt("build", 1, true, None).await?;
    assert_eq!(queued(&store, 10).await?, ["test", "lint"]);
    assert_eq!(
        store.claim_job("test").await?.runner_server_id.as_deref(),
        Some("a")
    );
    cleanup(store, path).await;
    Ok(())
}
