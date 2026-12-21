// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{remove_fixture_files, with_request_actor};
use std::path::PathBuf;

struct Fixture {
    path: PathBuf,
    store: Store,
    reader: ReplayReader,
    items: Vec<ImportItemRecord>,
}

impl Fixture {
    async fn new() -> Result<Self, StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-rate-{}.db", Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let session = crate::tests::trigger_admin(&store).await?;
        let reader = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        let job = Job {
            id: "job".into(),
            user: "admin".into(),
            provider: "github".into(),
            account: "31".into(),
            secret: Credential::Pat("temporary".into()),
            seconds: 600,
            plans: ["two", "one"]
                .into_iter()
                .map(|name| Plan {
                    source: format!("https://github.com/writer/{name}"),
                    owner: "admin".into(),
                    name: name.into(),
                    remote_id: format!("repo-{name}"),
                    branch: "main".into(),
                    size_kib: 1,
                    allow_readonly: false,
                    history: true,
                    skip: false,
                })
                .collect(),
        };
        store
            .enqueue_import(&reader, job, &MasterKey::generate())
            .await?;
        let items = store.import_items("job").await?;
        Ok(Self {
            path,
            store,
            reader,
            items,
        })
    }

    async fn snapshot(&self) -> Result<ImportJobRecord, StoreError> {
        let job = self.store.own_import(&self.reader, "job").await?;
        assert_eq!(
            self.store.user_imports(&self.reader).await?,
            std::slice::from_ref(&job)
        );
        assert_eq!(self.store.import_report(&self.reader, "job").await?.0, job);
        if job.rate_limits.is_empty() {
            assert!(json!(job).get("rate_limits").is_none());
        }
        Ok(job)
    }

    async fn count(&self) -> Result<i64, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM import_rate_limits")
                .fetch_one(self.store.pool())
                .await?,
        )
    }

    async fn reopen(&mut self) -> Result<(), StoreError> {
        self.store.pool.close().await;
        self.store = Store::connect(&self.path).await?;
        Ok(())
    }

    async fn close(self) {
        self.store.pool.close().await;
        remove_fixture_files(self.path);
    }
}

async fn inactive(store: &Store, item: &ImportItemRecord) {
    assert!(matches!(
        store.import_history_retry_at(item).await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store.defer_import_history(item, 10).await,
        Err(StoreError::Conflict)
    ));
}

#[test]
fn openapi_exposes_optional_waits_and_positive_unix_seconds() {
    use utoipa::PartialSchema;

    let job = json!(ImportJobRecord::schema());
    assert_eq!(job["properties"]["rate_limits"]["type"], "array");
    assert!(!job["required"]
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name == "rate_limits"));
    let rate = json!(ImportRateLimit::schema());
    assert_eq!(
        rate["properties"]["retry_at"]["minimum"].as_f64(),
        Some(1.0)
    );
}

#[tokio::test]
async fn parallel_waits_survive_progress_and_expire_independently_in_sse() -> Result<(), StoreError>
{
    let f = Fixture::new().await?;
    let (a, b) = (&f.items[0], &f.items[1]);
    for item in &f.items {
        f.store.import_progress(item, "读取历史").await?;
    }
    let (second, first) = tokio::try_join!(
        f.store.defer_import_history(b, 60),
        f.store.defer_import_history(a, 120),
    )?;
    assert_eq!(f.store.import_history_retry_at(a).await?, Some(first));
    assert_eq!(f.store.import_history_retry_at(b).await?, Some(second));
    assert_eq!(
        json!(f.snapshot().await?.rate_limits),
        json!([
            {"item_id":a.id,"retry_at":first}, {"item_id":b.id,"retry_at":second}
        ])
    );
    // Make the tie deterministic even if the two writers crossed a second.
    sqlx::query("UPDATE import_rate_limits SET retry_at=?")
        .bind(first)
        .execute(f.store.pool())
        .await?;
    f.store.import_progress(b, "其他进度").await?;
    let before = f.snapshot().await?;
    assert_eq!(before.cursor.as_deref(), Some("admin/one: 其他进度"));
    assert_eq!(
        json!(before.rate_limits),
        json!([
            {"item_id":a.id,"retry_at":first}, {"item_id":b.id,"retry_at":first}
        ])
    );
    sqlx::query("UPDATE import_rate_limits SET retry_at=unixepoch() WHERE item_id=?")
        .bind(&a.id)
        .execute(f.store.pool())
        .await?;
    assert_eq!(f.count().await?, 2);
    assert_eq!(f.store.import_history_retry_at(a).await?, None);
    assert_eq!(f.store.import_history_retry_at(b).await?, Some(first));
    let after = f.snapshot().await?;
    assert_eq!(after.rate_limits, before.rate_limits[1..]);
    assert_eq!(after.cursor, before.cursor);
    assert_eq!(after.updated_at, before.updated_at);
    assert_ne!(json!(before), json!(after));
    f.store.fail_import_item(&b.id, "stopped").await?;
    assert_eq!(f.count().await?, 1);
    inactive(&f.store, b).await;
    assert!(f.snapshot().await?.rate_limits.is_empty());
    f.store
        .update_import_item_state(&a.id, "succeeded", None)
        .await?;
    assert_eq!(f.count().await?, 0);
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn queued_items_keep_the_resume_time_but_only_running_pairs_report_it(
) -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let item = &f.items[0];
    f.store.import_progress(item, "读取历史").await?;
    let at = f.store.defer_import_history(item, 120).await?;
    f.store
        .update_import_item_state(&item.id, "queued", None)
        .await?;
    assert!(f.snapshot().await?.rate_limits.is_empty());
    assert_eq!(f.store.import_history_retry_at(item).await?, Some(at));
    f.store
        .update_import_item_state(&item.id, "running", None)
        .await?;
    f.store
        .update_import_job_state("job", "queued", None)
        .await?;
    assert!(f.snapshot().await?.rate_limits.is_empty());
    assert_eq!(f.store.import_history_retry_at(item).await?, Some(at));
    f.store
        .update_import_job_state("job", "paused", None)
        .await?;
    inactive(&f.store, item).await;
    f.store
        .update_import_job_state("job", "running", None)
        .await?;
    assert_eq!(f.snapshot().await?.rate_limits[0].retry_at, at);
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn only_the_live_owner_can_read_or_cancel_a_wait() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let item = &f.items[0];
    f.store.import_progress(item, "读取历史").await?;
    f.store.defer_import_history(item, 80).await?;
    sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('other','other','Other',1);
        INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('other','unused',0);")
        .execute(f.store.pool()).await?;
    let session = f.store.issue_password_session("other", "unused").await?;
    let other = with_request_actor("other".into(), async {
        ReplayReader::capture(Some(&session))
    })
    .await?;
    assert!(f.store.user_imports(&other).await?.is_empty());
    assert!(matches!(
        f.store.own_import(&other, "job").await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        f.store.import_report(&other, "job").await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        f.store.finish_import("job", Some(&other)).await,
        Err(StoreError::NotFound)
    ));
    let session = f.store.issue_password_session("admin", "unused").await?;
    let revoked = with_request_actor("admin".into(), async {
        ReplayReader::capture(Some(&session))
    })
    .await?;
    assert_eq!(
        f.store.own_import(&revoked, "job").await?.rate_limits.len(),
        1
    );
    f.store.revoke_session(&session).await?;
    let automation =
        with_request_actor("api-token".into(), async { ReplayReader::capture(None) }).await?;
    for reader in [revoked, automation] {
        assert!(matches!(
            f.store.user_imports(&reader).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            f.store.own_import(&reader, "job").await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            f.store.import_report(&reader, "job").await,
            Err(StoreError::Forbidden)
        ));
    }
    assert_eq!(f.snapshot().await?.rate_limits.len(), 1);
    assert!(f.store.import_job("job").await?.rate_limits.is_empty());
    f.store.finish_import("job", Some(&f.reader)).await?;
    assert_eq!(f.count().await?, 0);
    assert_eq!(f.snapshot().await?.state, "cancelled");
    inactive(&f.store, item).await;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn old_queue_migrates_and_restart_preserves_wait_and_history() -> Result<(), StoreError> {
    let mut f = Fixture::new().await?;
    let item = f.items[0].clone();
    f.store.import_progress(&item, "读取历史").await?;
    f.store.save_import_page(&item.id, "issues", "[]").await?;
    let legacy = json!(f.snapshot().await?);
    sqlx::raw_sql(
        "DROP TRIGGER import_rate_item_finished;
        DROP TRIGGER import_rate_job_finished; DROP TRIGGER import_rate_queue_removed;
        DROP TRIGGER import_rate_queue_revoked; DROP TABLE import_rate_limits;",
    )
    .execute(f.store.pool())
    .await?;
    f.reopen().await?;
    assert_eq!(
        serde_json::from_value::<ImportJobRecord>(legacy).unwrap(),
        f.snapshot().await?
    );
    assert_eq!(f.store.import_history_retry_at(&item).await?, None);
    let retry_at = f.store.defer_import_history(&item, 120).await?;
    let before = f.snapshot().await?;
    assert_eq!(
        before.cursor.as_deref(),
        Some("admin/two: 等待限流恢复，预计 120 秒")
    );
    f.reopen().await?;
    assert_eq!(f.snapshot().await?, before);
    assert_eq!(
        f.store.import_history_retry_at(&item).await?,
        Some(retry_at)
    );
    assert_eq!(
        f.store.import_page(&item.id, "issues").await?.as_deref(),
        Some("[]")
    );
    f.store.finish_import("job", None).await?;
    assert_eq!(f.count().await?, 0);
    inactive(&f.store, &item).await;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn bounds_identity_rollback_and_overlaps_preserve_the_deadline() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let item = &f.items[0];
    assert_eq!(f.store.import_history_retry_at(item).await?, None);
    assert!(matches!(
        f.store.defer_import_history(item, 1).await,
        Err(StoreError::Conflict)
    ));
    f.store.import_progress(item, "读取历史").await?;
    let before = f.snapshot().await?;
    for delay in [0, 86_401, u64::MAX] {
        assert!(matches!(
            f.store.defer_import_history(item, delay).await,
            Err(StoreError::InvalidValue(_))
        ));
    }
    sqlx::raw_sql(
        "INSERT INTO import_jobs(id,user_id,provider,state) VALUES('other','admin','github','running');
         INSERT INTO import_queue VALUES('other',X'01',unixepoch()+600,'31');",
    ).execute(f.store.pool()).await?;
    let mut wrong = item.clone();
    wrong.job_id = "other".into();
    inactive(&f.store, &wrong).await;
    sqlx::query(
        "CREATE TRIGGER reject_progress BEFORE UPDATE OF cursor ON import_jobs
        BEGIN SELECT RAISE(ABORT,'fault'); END",
    )
    .execute(f.store.pool())
    .await?;
    assert!(matches!(
        f.store.defer_import_history(item, 20).await,
        Err(StoreError::Database(_))
    ));
    sqlx::query("DROP TRIGGER reject_progress")
        .execute(f.store.pool())
        .await?;
    assert_eq!(before, f.snapshot().await?);
    assert_eq!(f.count().await?, 0);
    let (now, deadline): (i64, i64) =
        sqlx::query_as("SELECT unixepoch(),deadline FROM import_queue WHERE job_id='job'")
            .fetch_one(f.store.pool())
            .await?;
    assert!(f.store.defer_import_history(item, 1).await? >= now + 2);
    let at = f.store.defer_import_history(item, 86_400).await?;
    assert!(at >= now + 86_401);
    assert_eq!(f.store.defer_import_history(item, 5).await?, at);
    assert_eq!(f.store.import_history_retry_at(item).await?, Some(at));
    assert_eq!(f.store.import_history_retry_at(&f.items[1]).await?, None);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT deadline FROM import_queue WHERE job_id='job'")
            .fetch_one(f.store.pool())
            .await?,
        deadline
    );
    assert_eq!(f.count().await?, 1);
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn grant_revocation_invalidates_both_readers_and_cleans_waits() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let item = &f.items[0];
    sqlx::raw_sql(
        "INSERT INTO oauth_clients(provider,client_id,secret,generation) VALUES('github','test',X'00','gen');
         INSERT INTO oauth_links(provider,external_id,user_id,login) VALUES('github','31','admin','remote');
         UPDATE import_queue SET secret=X'';
         INSERT INTO import_grants(id,user_id,provider,generation,external_id,history,job_id,expires,secret)
            VALUES('grant','admin','github','gen','31',1,'job',unixepoch()+600,X'00');",
    ).execute(f.store.pool()).await?;
    f.store.import_progress(item, "读取历史").await?;
    f.store.defer_import_history(item, 60).await?;
    assert_eq!(f.snapshot().await?.rate_limits.len(), 1);
    sqlx::query("DELETE FROM oauth_links WHERE provider='github'")
        .execute(f.store.pool())
        .await?;
    assert!(!f.store.import_active("job").await?);
    assert_eq!(f.count().await?, 0);
    let job = f.snapshot().await?;
    assert!(job.rate_limits.is_empty() && job.cursor.is_none());
    // Simulate natural deadline expiry, which does not fire an UPDATE trigger.
    sqlx::query("INSERT INTO import_rate_limits VALUES(?,unixepoch()+60)")
        .bind(&item.id)
        .execute(f.store.pool())
        .await?;
    assert!(f.snapshot().await?.rate_limits.is_empty());
    inactive(&f.store, item).await;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn removing_queue_or_finishing_job_cleans_running_items() -> Result<(), StoreError> {
    for sql in [
        "DELETE FROM import_queue",
        "UPDATE import_jobs SET state='failed'",
    ] {
        let f = Fixture::new().await?;
        let item = &f.items[0];
        f.store.import_progress(item, "读取历史").await?;
        f.store.defer_import_history(item, 60).await?;
        sqlx::query(sql).execute(f.store.pool()).await?;
        assert_eq!(f.count().await?, 0);
        let job = f.snapshot().await?;
        assert!(job.rate_limits.is_empty() && job.cursor.is_none());
        inactive(&f.store, item).await;
        f.close().await;
    }
    Ok(())
}
