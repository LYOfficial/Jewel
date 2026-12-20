// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{remove_fixture_files, with_request_actor};
use std::path::PathBuf;

fn plan(user: &str, name: &str, size_kib: u64) -> Plan {
    Plan {
        source: format!("https://github.com/{user}/{name}"),
        owner: user.into(),
        name: name.into(),
        remote_id: format!("remote-{name}"),
        branch: "main".into(),
        size_kib,
        allow_readonly: false,
        history: false,
        skip: false,
    }
}

fn job(user: &str, id: &str, size_kib: u64) -> Job {
    Job {
        id: id.into(),
        user: user.into(),
        provider: "github".into(),
        account: format!("account-{user}"),
        plans: vec![plan(user, id, size_kib)],
        secret: Credential::Pat("temporary".into()),
        seconds: 600,
    }
}

fn publication(bytes: Value) -> Publication {
    Publication {
        branch: "main".into(),
        discussions: vec![],
        authors: Default::default(),
        summary: json!({
            "refs":1,"commits":1,"bytes":bytes,"lfs":false,"branch":"main",
            "history":false,"pulls":0,"issues":0,"comments":0,"missing":[]
        }),
    }
}

fn refused<T>(result: Result<T, StoreError>, expected: &str) {
    match result {
        Err(StoreError::InvalidValue(reason)) => assert_eq!(reason, expected),
        Err(error) => panic!("unexpected refusal: {error}"),
        Ok(_) => panic!("expected {expected}"),
    }
}

struct Fixture {
    store: Store,
    path: PathBuf,
    admin: ReplayReader,
    other: ReplayReader,
    key: MasterKey,
}

impl Fixture {
    async fn new() -> Result<Self, StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-quota-{}.db", Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let session = crate::tests::trigger_admin(&store).await?;
        let admin = with_request_actor("admin".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        sqlx::raw_sql(
            "INSERT INTO users(id,username,display_name) VALUES('other','other','Other');
             INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('other','unused',0);",
        )
        .execute(store.pool())
        .await?;
        let session = store.issue_password_session("other", "unused").await?;
        let other = with_request_actor("other".into(), async {
            ReplayReader::capture(Some(&session))
        })
        .await?;
        Ok(Self {
            store,
            path,
            admin,
            other,
            key: MasterKey::generate(),
        })
    }

    async fn enqueue(&self, job: Job, limit: u64) -> Result<(), StoreError> {
        let reader = if job.user == "admin" {
            &self.admin
        } else {
            &self.other
        };
        self.store
            .enqueue_import_with_quota(reader, job, &self.key, limit)
            .await
    }

    async fn prepare(&self, item: &ImportItemRecord) -> Result<(), StoreError> {
        self.store.import_progress(item, "publish").await?;
        self.store.begin_import_install(&item.id, &item.id).await?;
        self.store.prepare_import_install(&item.id, &item.id).await
    }

    async fn close(self) {
        self.store.pool.close().await;
        remove_fixture_files(self.path);
    }
}

#[tokio::test]
async fn competing_accounts_cannot_reserve_the_same_bytes() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let (left, right) = tokio::join!(
        f.enqueue(job("admin", "one", 2), 4095),
        f.enqueue(job("other", "two", 2), 4095)
    );
    match (left, right) {
        (Ok(()), err) | (err, Ok(())) => refused(err, IMPORT_QUOTA_EXCEEDED),
        pair => panic!("unexpected concurrent results: {pair:?}"),
    }
    assert_eq!(f.store.import_jobs().await?.len(), 1);
    assert_eq!(f.store.import_quota_usage().await?, (0, 2048));
    let id = f.store.next_import().await?.unwrap();
    let item = f.store.import_items(&id).await?.remove(0);
    f.store.import_progress(&item, "transfer").await?;
    assert_eq!(f.store.import_quota_usage().await?, (0, 2048));
    f.store.fail_import_item(&item.id, "failed").await?;
    assert_eq!(f.store.import_quota_usage().await?, (0, 0));
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn publish_replaces_only_its_estimate_before_install() -> Result<(), StoreError> {
    let mut f = Fixture::new().await?;
    let mut batch = job("admin", "first", 1);
    batch.plans.push(plan("admin", "second", 2));
    batch.plans.push(Plan {
        skip: true,
        ..plan("admin", "skip", u64::MAX)
    });
    f.enqueue(batch, 4097).await?;
    f.enqueue(job("other", "third", 1), 4097).await?;
    let items = f.store.import_items("first").await?;
    let item = &items[0];
    f.prepare(item).await?;
    for (bytes, reason) in [
        (json!(null), IMPORT_QUOTA_UNKNOWN),
        (json!(u64::MAX), IMPORT_QUOTA_UNKNOWN),
        (json!(1026), IMPORT_QUOTA_EXCEEDED),
    ] {
        refused(
            f.store
                .publish_import_with_quota(
                    item,
                    &item.id,
                    publication(bytes),
                    || panic!("must not install"),
                    4097,
                )
                .await,
            reason,
        );
        assert_eq!(f.store.import_quota_usage().await?, (0, 4096));
        assert_eq!(f.store.import_item(&item.id).await?.state, "running");
    }
    f.store
        .publish_import_with_quota(item, &item.id, publication(json!(1025)), || Ok(()), 4097)
        .await?;
    f.store.finish_import_install(&item.id, &item.id).await?;
    assert_eq!(f.store.import_quota_usage().await?, (1025, 3072));
    f.prepare(&items[1]).await?;
    refused(
        f.store
            .publish_import_with_quota(
                &items[1],
                &items[1].id,
                publication(json!(2049)),
                || panic!("previous success and third reservation must count"),
                4097,
            )
            .await,
        IMPORT_QUOTA_EXCEEDED,
    );
    f.store.finish_import("first", Some(&f.admin)).await?;
    f.store.pool.close().await;
    f.store = Store::connect(&f.path).await?;
    assert_eq!(f.store.import_quota_usage().await?, (1025, 1024));
    assert_eq!(f.store.import_git_bytes(&item.id).await?, 1025);
    refused(
        f.enqueue(job("other", "fourth", 1), 3072).await,
        IMPORT_QUOTA_EXCEEDED,
    );
    f.store.finish_import("third", Some(&f.other)).await?;
    assert_eq!(f.store.import_quota_usage().await?, (1025, 0));
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn rejected_retry_preserves_grant_and_receipt_slot() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    f.enqueue(job("admin", "parent", 1), 2048).await?;
    f.store.finish_import("parent", None).await?;
    let item = f.store.import_items("parent").await?.remove(0);
    f.enqueue(job("other", "busy", 1), 2048).await?;
    sqlx::raw_sql(
        "INSERT INTO oauth_clients(provider,client_id,secret,generation) VALUES('github','test',X'00','gen');
         INSERT INTO oauth_links(provider,external_id,user_id,login) VALUES('github','account-admin','admin','remote');",
    )
    .execute(f.store.pool())
    .await?;
    sqlx::query(
        "INSERT INTO import_grants(id,user_id,provider,generation,external_id,history,session_hash,expires,secret)
         VALUES('grant','admin','github','gen','account-admin',0,?,unixepoch()+600,X'00')",
    )
    .bind(f.admin.session_hash()?)
    .execute(f.store.pool())
    .await?;
    let retry = || {
        let mut next = job("admin", "parent", 2);
        next.id = "child".into();
        next.secret = Credential::Grant("grant".into());
        f.store
            .enqueue_import_retry_with_quota(&f.admin, next, &f.key, &item.id, 2048)
    };
    refused(retry().await, IMPORT_QUOTA_EXCEEDED);
    assert_eq!(f.store.import_authorizations(&f.admin).await?.len(), 1);
    assert_eq!(f.store.import_jobs().await?.len(), 2);
    f.store.import_retry_source(&f.admin, &item.id).await?;
    f.store.finish_import("busy", Some(&f.other)).await?;
    retry().await?;
    assert!(f.store.import_authorizations(&f.admin).await?.is_empty());
    assert_eq!(f.store.import_quota_usage().await?, (0, 2048));
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn malformed_or_missing_evidence_blocks_only_enabled_writes() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    f.enqueue(job("admin", "old", 1), 0).await?;
    let item = f.store.import_items("old").await?.remove(0);
    f.prepare(&item).await?;
    for change in [
        |p: &mut Plan| p.skip = true,
        |p: &mut Plan| p.name = "mismatch".into(),
    ] {
        let mut saved = plan("admin", "old", 1);
        change(&mut saved);
        sqlx::query("UPDATE import_results SET plan=?")
            .bind(json!(saved).to_string())
            .execute(f.store.pool())
            .await?;
        refused(f.store.import_quota_usage().await, IMPORT_QUOTA_UNKNOWN);
    }
    for raw in ["{", "{}", "[]", r#"{"size_kib":0,"skip":false}"#] {
        sqlx::query("UPDATE import_results SET plan=?")
            .bind(raw)
            .execute(f.store.pool())
            .await?;
        refused(f.store.import_quota_usage().await, IMPORT_QUOTA_UNKNOWN);
    }
    refused(
        f.store
            .publish_import_with_quota(
                &item,
                &item.id,
                publication(json!(1)),
                || panic!("invalid plan"),
                2048,
            )
            .await,
        IMPORT_QUOTA_UNKNOWN,
    );
    f.store
        .publish_import(&item, &item.id, publication(Value::Null), || Ok(()))
        .await?;
    f.store.finish_import("old", None).await?;
    for raw in [
        None,
        Some("{"),
        Some("{}"),
        Some("[1]"),
        Some(r#"{"bytes":-1}"#),
        Some(r#"{"bytes":1.5}"#),
        Some(r#"{"bytes":"1"}"#),
        Some(r#"{"bytes":1,"bytes":2}"#),
        Some(r#"{"bytes":18446744073709551616}"#),
    ] {
        sqlx::query("UPDATE import_results SET summary=?")
            .bind(raw)
            .execute(f.store.pool())
            .await?;
        refused(f.store.import_quota_usage().await, IMPORT_QUOTA_UNKNOWN);
    }
    sqlx::query("DELETE FROM import_results")
        .execute(f.store.pool())
        .await?;
    refused(f.store.import_quota_usage().await, IMPORT_QUOTA_UNKNOWN);
    refused(
        f.enqueue(job("other", "new", 1), 2048).await,
        IMPORT_QUOTA_UNKNOWN,
    );
    f.store
        .enqueue_import(&f.other, job("other", "new", 1), &f.key)
        .await?;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn checked_arithmetic_covers_conversion_and_cumulative_totals() -> Result<(), StoreError> {
    let f = Fixture::new().await?;
    let huge = || job("admin", "huge", u64::MAX);
    refused(f.enqueue(huge(), u64::MAX).await, IMPORT_QUOTA_UNKNOWN);
    let mut batch = job("admin", "batch", u64::MAX / 1024);
    batch.plans.push(plan("admin", "overflow", 1));
    refused(f.enqueue(batch, u64::MAX).await, IMPORT_QUOTA_UNKNOWN);
    f.enqueue(huge(), 0).await?;
    refused(f.store.import_quota_usage().await, IMPORT_QUOTA_UNKNOWN);
    let item = f.store.import_items("huge").await?.remove(0);
    f.prepare(&item).await?;
    f.store
        .publish_import(&item, &item.id, publication(json!(u64::MAX)), || Ok(()))
        .await?;
    assert_eq!(f.store.import_quota_usage().await?, (u64::MAX, 0));
    refused(
        f.enqueue(job("other", "extra", 1), u64::MAX).await,
        IMPORT_QUOTA_UNKNOWN,
    );
    f.enqueue(job("other", "extra", 1), 0).await?;
    refused(f.store.import_quota_usage().await, IMPORT_QUOTA_UNKNOWN);
    let extra = f.store.import_items("extra").await?.remove(0);
    f.prepare(&extra).await?;
    f.store
        .publish_import(&extra, &extra.id, publication(json!(1)), || Ok(()))
        .await?;
    refused(f.store.import_quota_usage().await, IMPORT_QUOTA_UNKNOWN);
    f.close().await;
    Ok(())
}
