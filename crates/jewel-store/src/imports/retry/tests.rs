// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{remove_fixture_files, with_request_actor};
use std::path::PathBuf;

fn job(id: &str) -> Job {
    Job {
        id: id.into(),
        user: "admin".into(),
        provider: "github".into(),
        account: "account-314159".into(),
        plans: vec![Plan {
            source: "https://github.com/writer/one".into(),
            owner: "team".into(),
            name: "one".into(),
            remote_id: "repo-11".into(),
            branch: "main".into(),
            size_kib: 12,
            allow_readonly: false,
            history: true,
            skip: false,
        }],
        secret: Credential::Pat(format!("temporary-{id}")),
        seconds: 600,
    }
}

struct Fixture {
    store: Store,
    path: PathBuf,
    reader: ReplayReader,
    key: MasterKey,
    item: String,
}

impl Fixture {
    async fn new() -> Result<Self, StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-retry-{}.db", Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let session = crate::tests::trigger_admin(&store).await?;
        let reader = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES('org','Team','team')")
            .execute(store.pool())
            .await?;
        let key = MasterKey::generate();
        let mut parent = job("parent");
        for name in ["two", "three"] {
            parent.plans.push(Plan {
                name: name.into(),
                source: format!("https://github.com/writer/{name}"),
                remote_id: format!("repo-{name}"),
                skip: name == "three",
                ..parent.plans[0].clone()
            });
        }
        store.enqueue_import(&reader, parent, &key).await?;
        let items = store.import_items("parent").await?;
        store
            .fail_import_item(&items[0].id, "original error")
            .await?;
        store
            .update_import_item_state(&items[1].id, "succeeded", None)
            .await?;
        store.finish_import("parent", None).await?;
        Ok(Self {
            store,
            path,
            reader,
            key,
            item: items[0].id.clone(),
        })
    }

    async fn retry(&self, job: Job) -> Result<(), StoreError> {
        self.store
            .enqueue_import_retry(&self.reader, job, &self.key, &self.item)
            .await
    }

    async fn report(&self) -> Result<Value, StoreError> {
        Ok(json!(
            self.store.import_report(&self.reader, "parent").await?.1
        ))
    }

    async fn blocked(&self) -> Result<(), StoreError> {
        assert!(self.report().await?[0].get("retry").is_none());
        assert!(matches!(
            self.store
                .import_retry_source(&self.reader, &self.item)
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            self.retry(job("next")).await,
            Err(StoreError::Conflict)
        ));
        Ok(())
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

#[tokio::test]
async fn one_receipt_survives_restart_and_only_the_child_can_retry_again() -> Result<(), StoreError>
{
    let mut f = Fixture::new().await?;
    let parent = f.store.import_job("parent").await?;
    let items = f.store.import_items("parent").await?;
    let original = f.report().await?;
    assert_eq!(
        original[0]["retry"],
        json!({"history":true,"remote_id":"repo-11","job_id":null})
    );
    assert!(!original.to_string().contains("account-314159"));
    for (i, item) in items.iter().enumerate().skip(1) {
        assert!(original[i].get("retry").is_none());
        assert!(matches!(
            f.store.import_retry_source(&f.reader, &item.id).await,
            Err(StoreError::Conflict)
        ));
    }
    let (provider, account, plan) = f.store.import_retry_source(&f.reader, &f.item).await?;
    assert_eq!(
        (provider.as_str(), account.as_str()),
        ("github", "account-314159")
    );
    assert_eq!(json!(plan), json!(job("parent").plans[0]));
    let (a, b) = tokio::join!(f.retry(job("left")), f.retry(job("right")));
    let child = match (a, b) {
        (Ok(()), Err(StoreError::Conflict)) => "left",
        (Err(StoreError::Conflict), Ok(())) => "right",
        pair => panic!("unexpected concurrent results: {pair:?}"),
    };
    f.reopen().await?;
    assert_eq!(f.store.import_jobs().await?.len(), 2);
    assert_eq!(f.store.import_job("parent").await?, parent);
    assert_eq!(f.store.import_items("parent").await?, items);
    assert_eq!(f.store.import_items(child).await?.len(), 1);
    assert_eq!(f.report().await?[0]["retry"]["job_id"], child);
    assert_eq!(
        f.store.import_access(child, &f.key).await?.0,
        Some(format!("temporary-{child}"))
    );
    assert!(matches!(
        f.store.import_access("parent", &f.key).await,
        Err(StoreError::NotFound)
    ));
    let events: Vec<String> =
        sqlx::query_scalar("SELECT event FROM audit_log WHERE event->>'$.job'=? ORDER BY id")
            .bind(child)
            .fetch_all(f.store.pool())
            .await?;
    assert_eq!(events.len(), 2);
    assert_eq!(
        serde_json::from_str::<Value>(&events[0]).unwrap()["event"],
        "import.queued"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&events[1]).unwrap(),
        json!({
            "event":"import.retry", "actor":"admin", "job":child, "item":f.item, "parent_job":"parent"
        })
    );
    f.store.finish_import(child, None).await?;
    assert!(matches!(
        f.retry(job("again")).await,
        Err(StoreError::Conflict)
    ));
    let failed = f.store.import_items(child).await?.remove(0);
    f.store
        .enqueue_import_retry(&f.reader, job("again"), &f.key, &failed.id)
        .await?;
    sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
        .execute(f.store.pool())
        .await?;
    assert_eq!(f.report().await?[0]["retry"]["job_id"], child);
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn failed_audit_rolls_back_queue_account_items_and_receipt() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let before = f.report().await?;
    sqlx::query(
        "CREATE TRIGGER stop_retry BEFORE INSERT ON audit_log
        WHEN NEW.event->>'$.event'='import.retry' BEGIN SELECT RAISE(ABORT,'fault'); END",
    )
    .execute(f.store.pool())
    .await?;
    assert!(matches!(
        f.retry(job("next")).await,
        Err(StoreError::Database(_))
    ));
    assert_eq!(f.report().await?, before);
    assert!(f.store.next_import().await?.is_none());
    assert_eq!(f.store.import_jobs().await?.len(), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE event->>'$.job'='next'")
            .fetch_one(f.store.pool())
            .await?,
        0
    );
    sqlx::query("DROP TRIGGER stop_retry")
        .execute(f.store.pool())
        .await?;
    let mut next = job("next");
    next.plans[0].allow_readonly = true;
    next.plans[0].branch = "new-main".into();
    next.plans[0].size_kib = 300;
    let updated = json!(next.plans[0]);
    f.retry(next).await?;
    let item = f.store.import_items("next").await?.remove(0);
    assert_eq!(json!(f.store.import_plan(&item.id).await?), updated);
    assert_eq!(
        json!(f.store.import_plan(&f.item).await?),
        json!(job("parent").plans[0])
    );
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn pending_install_and_stale_queue_block_retry_until_recovered() -> Result<(), StoreError> {
    let mut f = Fixture::new().await?;
    sqlx::query("INSERT INTO import_installs(item_id,nonce,prepared) VALUES(?,'nonce',1)")
        .bind(&f.item)
        .execute(f.store.pool())
        .await?;
    f.reopen().await?;
    f.blocked().await?;
    f.store
        .resolve_import_install(&f.item, |item, nonce, state| {
            assert_eq!(item.id, f.item);
            assert_eq!(nonce, "nonce");
            assert!(state == InstallState::Unpublished);
            Ok(())
        })
        .await?;
    f.store.finish_import_install(&f.item, "nonce").await?;
    sqlx::query("INSERT INTO import_queue VALUES('parent',X'',0,'account-314159')")
        .execute(f.store.pool())
        .await?;
    f.blocked().await?;
    sqlx::query("DELETE FROM import_queue WHERE job_id='parent'")
        .execute(f.store.pool())
        .await?;
    f.retry(job("next")).await?;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn legacy_batches_and_inconsistent_plans_remain_readable_only() -> Result<(), StoreError> {
    let mut f = Fixture::new().await?;
    for state in ["running", "cancelled", "succeeded"] {
        f.store
            .update_import_job_state("parent", state, None)
            .await?;
        f.blocked().await?;
    }
    f.store
        .update_import_job_state("parent", "failed", None)
        .await?;
    for sql in [
        "UPDATE import_results SET plan=json_set(plan,'$.name','other') WHERE item_id=?",
        "UPDATE import_results SET plan=json_remove(json_set(plan,'$.name','one'),'$.allow_readonly') WHERE item_id=?",
        "UPDATE import_results SET plan='{' WHERE item_id=?",
    ] {
        sqlx::query(sql).bind(&f.item).execute(f.store.pool()).await?;
        f.blocked().await?;
    }
    sqlx::query("UPDATE import_results SET plan=? WHERE item_id=?")
        .bind(json!(job("parent").plans[0]).to_string())
        .bind(&f.item)
        .execute(f.store.pool())
        .await?;
    f.store.import_retry_source(&f.reader, &f.item).await?;
    sqlx::query("DROP TABLE import_source_accounts")
        .execute(f.store.pool())
        .await?;
    f.reopen().await?;
    f.blocked().await?;
    assert_eq!(f.report().await?[0]["item"]["error"], "original error");
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn retry_rejects_substitution_or_another_users_item() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let changes: &[fn(&mut Job)] = &[
        |j| j.id = "parent".into(),
        |j| j.account = "other".into(),
        |j| j.provider = "gitee".into(),
        |j| j.plans.clear(),
        |j| j.plans.push(j.plans[0].clone()),
        |j| j.plans[0].source.push('x'),
        |j| j.plans[0].owner = "admin".into(),
        |j| j.plans[0].name = "ONE".into(),
        |j| j.plans[0].remote_id = "repo-12".into(),
        |j| j.plans[0].history = false,
        |j| j.plans[0].skip = true,
    ];
    for change in changes {
        let mut next = job("next");
        change(&mut next);
        assert!(matches!(f.retry(next).await, Err(StoreError::Conflict)));
    }
    sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('other','other','Other',1);
        INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('other','unused',0);")
        .execute(f.store.pool()).await?;
    let session = f.store.issue_password_session("other", "unused").await?;
    let other = with_request_actor("other".into(), async {
        ReplayReader::capture(Some(&session))
    })
    .await?;
    for id in [&f.item[..], "missing"] {
        assert!(matches!(
            f.store.import_retry_source(&other, id).await,
            Err(StoreError::NotFound)
        ));
        let mut next = job("next");
        next.user = "other".into();
        assert!(matches!(
            f.store.enqueue_import_retry(&other, next, &f.key, id).await,
            Err(StoreError::NotFound)
        ));
    }
    assert!(f.store.next_import().await?.is_none());
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn retry_rechecks_destination_and_access_after_preview() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    f.store.import_retry_source(&f.reader, &f.item).await?;
    for (setup, clear) in [
        ("INSERT INTO retired_repository_names VALUES('TEAM','ONE')", "DELETE FROM retired_repository_names"),
        ("INSERT INTO repository_creations VALUES('r','TEAM','ONE','main','private','nonce')", "DELETE FROM repository_creations"),
        ("INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('r','TEAM','ONE','main','private');
          INSERT INTO repository_trash(repository_id,revision) VALUES('r','v1')",
         "DELETE FROM repository_trash; DELETE FROM repositories"),
    ] {
        sqlx::raw_sql(setup).execute(f.store.pool()).await?;
        assert!(f.report().await?[0].get("retry").is_none());
        assert!(matches!(
            f.store.import_retry_source(&f.reader, &f.item).await,
            Err(StoreError::InvalidValue(reason)) if reason == "occupied import destination"
        ));
        assert!(matches!(
            f.retry(job("next")).await,
            Err(StoreError::InvalidValue(reason)) if reason == "occupied import destination"
        ));
        sqlx::raw_sql(clear).execute(f.store.pool()).await?;
    }
    f.store
        .enqueue_import(&f.reader, job("competing"), &f.key)
        .await?;
    assert!(f.report().await?[0].get("retry").is_none());
    assert!(matches!(
        f.retry(job("next")).await,
        Err(StoreError::InvalidValue(reason)) if reason == "occupied import destination"
    ));
    f.store.finish_import("competing", Some(&f.reader)).await?;
    f.store.import_retry_source(&f.reader, &f.item).await?;
    sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
        .execute(f.store.pool())
        .await?;
    assert!(matches!(
        f.store.import_retry_source(&f.reader, &f.item).await,
        Err(StoreError::Forbidden)
    ));
    assert!(matches!(
        f.retry(job("next")).await,
        Err(StoreError::Forbidden)
    ));
    assert!(f.report().await?[0].get("retry").is_none());
    sqlx::query("INSERT INTO organization_memberships VALUES('org','admin','owner')")
        .execute(f.store.pool())
        .await?;
    f.store.import_retry_source(&f.reader, &f.item).await?;
    let mut lock = f.store.pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
        .bind(f.reader.session_hash()?)
        .execute(&mut *lock)
        .await?;
    {
        let pending = f.retry(job("next"));
        tokio::pin!(pending);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                .await
                .is_err()
        );
        lock.commit().await?;
        assert!(matches!(pending.await, Err(StoreError::Forbidden)));
    }
    assert!(f.store.next_import().await?.is_none());
    f.close().await;
    Ok(())
}
