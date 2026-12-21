// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    remove_fixture_files, with_request_actor, ArtifactUpload, CreateArtifactInput, ReplayReader,
    Store, StoreError,
};
use serde_json::json;
use std::path::PathBuf;

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const FOUR_GIB: i64 = 1 << 32;

async fn fixture() -> Result<(Store, PathBuf), StoreError> {
    let path = std::env::temp_dir().join(format!(
        "jewel-workflow-artifacts-{}.db",
        uuid::Uuid::now_v7()
    ));
    let store = Store::connect(&path).await?;
    sqlx::raw_sql(
        "INSERT INTO repositories(id,owner,name,default_branch,visibility)
            VALUES('repo','acme','app','main','private');
        INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
            VALUES('task','repo','App','','single','human_required',1);
        INSERT INTO runs(id,task_id,state) VALUES('run','task','Working');
        INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
            VALUES('a','first','first',22,'runner','worker','test','ready',1),
                  ('b','second','second',22,'runner','worker','test','ready',1);
        INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,runner_server_id,graph_id)
            VALUES('build','run','CI','build','presubmit','a','first'),
                  ('test','run','CI','test','presubmit','a','first'),
                  ('remote','run','CI','remote','presubmit','b','first'),
                  ('other','run','CI','other','presubmit','a','second');",
    )
    .execute(store.pool())
    .await?;
    Ok((store, path))
}

async fn cleanup(store: Store, path: PathBuf) {
    store.pool().close().await;
    remove_fixture_files(path);
}

async fn admin_reader(store: &Store) -> Result<ReplayReader, StoreError> {
    let session = crate::tests::trigger_admin(store).await?;
    with_request_actor("admin".into(), async {
        ReplayReader::capture(Some(&session))
    })
    .await
}

fn artifact(digest: &str, size: i64) -> CreateArtifactInput<'_> {
    CreateArtifactInput {
        digest,
        size,
        media_type: "application/octet-stream",
        retention_days: 1,
    }
}

async fn reserve(
    store: &Store,
    job: &str,
    input: &CreateArtifactInput<'_>,
) -> Result<ArtifactUpload, StoreError> {
    store
        .begin_artifact_upload(input, &store.job(job).await?, None)
        .await
}

async fn over_quota(
    store: &Store,
    job: &str,
    input: &CreateArtifactInput<'_>,
) -> Result<(), StoreError> {
    match reserve(store, job, input).await {
        Err(StoreError::WorkflowArtifactQuotaExceeded) => Ok(()),
        Err(error) => Err(error),
        Ok(_) => panic!("unexpected reservation for {job}: {input:?}"),
    }
}

#[tokio::test]
async fn page_lists_job_items_and_counts_graph_reservations() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store
        .with_workflow_parallelism(3)
        .with_workflow_workspace_mib(5)
        .with_workflow_artifact_bytes(20);
    let admin = admin_reader(&store).await?;
    sqlx::query("UPDATE jobs SET state='running' WHERE id IN ('test','remote','other')")
        .execute(store.pool())
        .await?;
    let input = artifact(A, 6);
    let upload = reserve(&store, "build", &input).await?;
    let saved = store
        .record_artifact_copy(&input, "build", "a", &upload, Some("bundle"))
        .await?;
    reserve(&store, "test", &input).await?;
    reserve(&store, "remote", &input).await?;
    reserve(&store, "test", &artifact(B, 4)).await?;
    reserve(&store, "other", &artifact(C, 10)).await?;
    sqlx::query("UPDATE artifact_uploads SET due=0")
        .execute(store.pool())
        .await?;

    // The same digest on worker a counts once, on b once more. Overdue reservations still count.
    let usage = json!({
        "running": 2, "parallel_limit": 3,
        "workspace_limit_bytes": 5242880, "workspace_per_slot_bytes": 1747626,
        "artifact_bytes": 16, "artifact_limit_bytes": 20,
    });
    let build = store.job_artifact_page("build", &admin).await?;
    assert_eq!(
        json!(build),
        json!({"items": [saved], "workflow_usage": usage})
    );
    let sibling = store.job_artifact_page("test", &admin).await?;
    assert_eq!(
        json!(sibling),
        json!({"items": [], "workflow_usage": usage})
    );
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn page_omits_disabled_limits_and_keeps_zero_usage() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let admin = admin_reader(&store).await?;
    let page = store.job_artifact_page("build", &admin).await?;
    assert_eq!(json!(page), json!({"items": []}));
    let store = store.with_workflow_parallelism(2);
    let page = store.job_artifact_page("build", &admin).await?;
    assert_eq!(
        json!(page),
        json!({"items": [], "workflow_usage": {"running": 0, "parallel_limit": 2}})
    );
    let store = store.with_workflow_workspace_mib(4);
    let page = store.job_artifact_page("build", &admin).await?;
    assert_eq!(
        json!(page),
        json!({"items": [], "workflow_usage": {"running": 0, "parallel_limit": 2,
        "workspace_limit_bytes": 4194304, "workspace_per_slot_bytes": 2097152}})
    );
    sqlx::query("UPDATE jobs SET graph_id=NULL WHERE id='build'")
        .execute(store.pool())
        .await?;
    let page = store.job_artifact_page("build", &admin).await?;
    assert_eq!(json!(page), json!({"items": []}));
    let store = store
        .with_workflow_workspace_mib(0)
        .with_workflow_parallelism(0)
        .with_workflow_artifact_bytes(7);
    let page = store.job_artifact_page("test", &admin).await?;
    assert_eq!(
        json!(page),
        json!({"items": [], "workflow_usage": {"artifact_bytes": 0, "artifact_limit_bytes": 7}})
    );
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn page_rechecks_admin_and_job_access_for_each_read() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store
        .with_workflow_parallelism(2)
        .with_workflow_workspace_mib(8)
        .with_workflow_artifact_bytes(10);
    let reader = admin_reader(&store).await?;
    let automation =
        with_request_actor("api-token".into(), async { ReplayReader::capture(None) }).await?;
    let input = artifact(A, 6);
    let upload = reserve(&store, "build", &input).await?;
    let saved = store
        .record_artifact_copy(&input, "build", "a", &upload, Some("bundle"))
        .await?;
    let items_only = json!({"items": [saved]});
    let page = store.job_artifact_page("build", &automation).await?;
    assert_eq!(json!(page), items_only);
    assert!(store
        .job_artifact_page("build", &reader)
        .await?
        .workflow_usage
        .is_some());
    assert!(matches!(
        store.job_artifact_page("absent", &reader).await,
        Err(StoreError::NotFound)
    ));

    sqlx::raw_sql(
        "UPDATE users SET is_superadmin=0,username='acme' WHERE id='admin';
         INSERT INTO server_grants(server_id,user_id,manage,operate,can_use,deploy) VALUES('a','admin',0,0,1,0);
         UPDATE jobs SET delegated_by='admin' WHERE id='build';",
    ).execute(store.pool()).await?;
    let page = store.job_artifact_page("build", &reader).await?;
    assert_eq!(json!(page), items_only);
    assert!(matches!(
        store.job_artifact_page("remote", &reader).await,
        Err(StoreError::Forbidden)
    ));
    sqlx::query("DELETE FROM auth_sessions WHERE user_id='admin'")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        store.job_artifact_page("build", &reader).await,
        Err(StoreError::Forbidden)
    ));
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn different_digests_compete_for_the_last_bytes_across_pools() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store.with_workflow_artifact_bytes(10);
    let peer = Store::connect(&path)
        .await?
        .with_workflow_artifact_bytes(10);
    let build = store.job("build").await?;
    let remote = peer.job("remote").await?;
    let left = artifact(A, 6);
    let right = artifact(B, 5);
    let race = tokio::join!(
        store.begin_artifact_upload(&left, &build, None),
        peer.begin_artifact_upload(&right, &remote, None),
    );
    peer.pool().close().await;
    let (winner, worker, digest, retry, input) = match race {
        (Ok(upload), Err(StoreError::WorkflowArtifactQuotaExceeded)) => {
            (upload, "a", A, "remote", right)
        }
        (Err(StoreError::WorkflowArtifactQuotaExceeded), Ok(upload)) => {
            (upload, "b", B, "build", left)
        }
        (left, right) => panic!(
            "expected one quota rejection: {:?}, {:?}",
            left.err(),
            right.err()
        ),
    };
    assert_eq!(store.activity_counts().await?.pending_artifact_uploads, 1);
    store
        .dismiss_artifact_upload(digest, worker, "wrong-receipt")
        .await?;
    over_quota(&store, retry, &input).await?;
    store
        .dismiss_artifact_upload(digest, worker, winner.receipt())
        .await?;
    reserve(&store, retry, &input).await?;
    assert_eq!(store.activity_counts().await?.pending_artifact_uploads, 1);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn lost_upload_counts_until_cleanup_after_restart() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store.with_workflow_artifact_bytes(8);
    reserve(&store, "build", &artifact(A, 8)).await?;
    store.pool().close().await;

    let store = Store::connect(&path).await?.with_workflow_artifact_bytes(8);
    let next = artifact(B, 1);
    over_quota(&store, "test", &next).await?;
    assert!(matches!(store.artifact(A).await, Err(StoreError::NotFound)));
    sqlx::query("UPDATE artifact_uploads SET due=0")
        .execute(store.pool())
        .await?;
    let expired = store.expired_copies().await?;
    assert_eq!(expired.len(), 1);
    let lost = &expired[0];
    assert!(lost.pending && store.check_abandoned_upload(lost).await?);
    over_quota(&store, "test", &next).await?;
    store
        .dismiss_artifact_upload(&lost.digest, &lost.server_id, &lost.receipt)
        .await?;
    reserve(&store, "test", &artifact(B, 8)).await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn chunks_and_siblings_share_bytes_per_graph_and_worker() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store.with_workflow_artifact_bytes(10);
    let input = artifact(A, 6);
    let first = reserve(&store, "build", &input).await?;
    let duplicate = reserve(&store, "test", &artifact(&A.to_ascii_uppercase(), 6)).await?;
    store
        .record_artifact_copy(&input, "build", "a", &first, None)
        .await?;
    store
        .dismiss_artifact_upload(A, "a", duplicate.receipt())
        .await?;
    assert!(store.artifacts_for_job("build").await?.is_empty());
    // A partial copy already consumes its entire declared length without a binding.
    over_quota(&store, "test", &artifact(B, 5)).await?;
    for job in ["build", "test"] {
        let upload = reserve(&store, job, &input).await?;
        store
            .record_artifact_copy(&input, job, "a", &upload, Some("bundle"))
            .await?;
    }
    over_quota(&store, "remote", &input).await?;
    reserve(&store, "remote", &artifact(B, 4)).await?;
    over_quota(&store, "build", &artifact(C, 1)).await?;

    // Same run, workflow name, worker and digest, but a separate graph.
    let other = reserve(&store, "other", &input).await?;
    store
        .record_artifact_copy(&input, "other", "a", &other, Some("bundle"))
        .await?;
    over_quota(&store, "other", &artifact(C, 5)).await?;
    reserve(&store, "other", &artifact(C, 4)).await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn lowered_limit_allows_finishing_a_copy_but_not_moving_it() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store.with_workflow_artifact_bytes(6);
    let input = artifact(A, 6);
    let first = reserve(&store, "build", &input).await?;
    store
        .record_artifact_copy(&input, "build", "a", &first, None)
        .await?;
    store.pool().close().await;

    let store = Store::connect(&path).await?.with_workflow_artifact_bytes(5);
    over_quota(&store, "test", &artifact(B, 1)).await?;
    let last = reserve(&store, "build", &input).await?;
    store
        .record_artifact_copy(&input, "build", "a", &last, Some("bundle"))
        .await?;
    // A retry on another runner must still charge the original source to worker a.
    sqlx::query(
        "UPDATE jobs SET runner_server_id='b', state_version=state_version+1 WHERE id='build'",
    )
    .execute(store.pool())
    .await?;
    over_quota(&store, "build", &input).await?;
    reserve(&store, "test", &input).await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn collection_releases_only_the_removed_workers_copy() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store.with_workflow_artifact_bytes(12);
    let input = artifact(A, 6);
    let local = reserve(&store, "build", &input).await?;
    store
        .record_artifact_copy(&input, "build", "a", &local, Some("bundle"))
        .await?;
    let remote = reserve(&store, "remote", &input).await?;
    store
        .record_artifact_copy(&input, "remote", "b", &remote, None)
        .await?;
    sqlx::query("UPDATE artifacts SET retention_until=CURRENT_TIMESTAMP")
        .execute(store.pool())
        .await?;
    assert!(!store.forget_expired_copy(A, "a", remote.receipt()).await?);
    over_quota(&store, "test", &artifact(B, 1)).await?;
    assert!(store.forget_expired_copy(A, "a", local.receipt()).await?);
    over_quota(&store, "test", &artifact(B, 7)).await?;
    reserve(&store, "test", &artifact(B, 6)).await?;
    assert!(store.forget_expired_copy(A, "b", remote.receipt()).await?);
    reserve(&store, "build", &artifact(C, 6)).await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn receipt_binds_the_declared_size_even_when_both_sizes_fit() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store.with_workflow_artifact_bytes(10);
    let input = artifact(A, 6);
    let receipt = reserve(&store, "build", &input).await?;
    for size in [5, 7] {
        assert!(matches!(
            store
                .record_artifact_copy(&artifact(A, size), "build", "a", &receipt, Some("bundle"))
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(store.artifact(A).await, Err(StoreError::NotFound)));
        over_quota(&store, "test", &artifact(B, 5)).await?;
    }
    let saved = store
        .record_artifact_copy(&input, "build", "a", &receipt, Some("bundle"))
        .await?;
    assert_eq!(saved.size, 6);
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn legacy_bindings_use_runner_and_count_aliases_once() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    sqlx::query(
        "INSERT INTO artifacts(digest,size,media_type,retention_until)
         VALUES(?,6,'text/plain',datetime('now','+1 day'))",
    )
    .bind(A)
    .execute(store.pool())
    .await?;
    sqlx::query(
        "INSERT INTO job_artifacts(job_id,digest,name) VALUES('build',?1,'one'),('build',?1,'two')",
    )
    .bind(A)
    .execute(store.pool())
    .await?;
    store.pool().close().await;
    let store = Store::connect(&path)
        .await?
        .with_workflow_artifact_bytes(10);
    let input = artifact(A, 6);
    over_quota(&store, "remote", &input).await?;
    over_quota(&store, "test", &artifact(B, 5)).await?;
    reserve(&store, "test", &input).await?;
    reserve(&store, "remote", &artifact(B, 4)).await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn missing_and_empty_graph_ids_each_get_a_per_job_budget() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let store = store
        .with_workflow_parallelism(2)
        .with_workflow_artifact_bytes(6);
    let admin = admin_reader(&store).await?;
    sqlx::query(
        "UPDATE jobs SET runner_server_id='a',
         graph_id=CASE WHEN id IN ('remote','other') THEN '' END",
    )
    .execute(store.pool())
    .await?;
    for (job, digest) in [("build", A), ("test", B), ("remote", A), ("other", B)] {
        reserve(&store, job, &artifact(digest, 6)).await?;
        over_quota(&store, job, &artifact(C, 1)).await?;
        let page = store.job_artifact_page(job, &admin).await?;
        assert_eq!(
            json!(page),
            json!({"items": [], "workflow_usage": {"artifact_bytes": 6, "artifact_limit_bytes": 6}})
        );
    }
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn migration_charges_exactly_four_gib_for_an_unmeasured_upload() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    sqlx::query("ALTER TABLE artifact_uploads DROP COLUMN size_bytes")
        .execute(store.pool())
        .await?;
    sqlx::query(
        "INSERT INTO artifact_uploads(receipt,digest,server_id,job_id,job_version,admin)
         VALUES('legacy',?,'a','build',0,0)",
    )
    .bind(A)
    .execute(store.pool())
    .await?;
    store.pool().close().await;

    let store = Store::connect(&path)
        .await?
        .with_workflow_artifact_bytes(FOUR_GIB + 1);
    let size: Option<i64> =
        sqlx::query_scalar("SELECT size_bytes FROM artifact_uploads WHERE receipt='legacy'")
            .fetch_one(store.pool())
            .await?;
    assert_eq!(size, None);
    over_quota(&store, "test", &artifact(B, 2)).await?;
    reserve(&store, "test", &artifact(B, 1)).await?;
    store.dismiss_artifact_upload(A, "a", "legacy").await?;
    reserve(&store, "remote", &artifact(C, FOUR_GIB)).await?;
    cleanup(store, path).await;
    Ok(())
}

#[tokio::test]
async fn default_and_zero_disable_enforcement_but_preserve_usage() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let input = artifact(A, FOUR_GIB);
    let upload = reserve(&store, "build", &input).await?;
    store
        .record_artifact_copy(&input, "build", "a", &upload, Some("bundle"))
        .await?;
    let store = store
        .with_workflow_artifact_bytes(1)
        .with_workflow_artifact_bytes(0);
    reserve(&store, "test", &artifact(B, 3)).await?;
    store.pool().close().await;
    let store = Store::connect(&path)
        .await?
        .with_workflow_artifact_bytes(FOUR_GIB + 4);
    over_quota(&store, "remote", &artifact(C, 2)).await?;
    reserve(&store, "remote", &artifact(C, 1)).await?;
    cleanup(store, path).await;
    Ok(())
}
