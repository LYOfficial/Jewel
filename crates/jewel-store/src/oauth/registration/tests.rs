// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{remove_fixture_files, with_request_actor};
use std::path::PathBuf;

const EXPIRY: i64 = 4_102_444_800;

fn profile(id: &str) -> ProviderProfile {
    ProviderProfile {
        external_id: id.into(),
        login: "remote".into(),
        verified_emails: vec!["Dev@example.org".into(), "dev@EXAMPLE.org".into()],
    }
}

async fn fixture() -> Result<(Store, PathBuf), StoreError> {
    let path = std::env::temp_dir().join(format!("oauth-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&path).await?;
    sqlx::query(
        "INSERT INTO oauth_clients(provider,client_id,secret,generation)
                 VALUES('github','test',X'00','current'),('gitee','test',X'00','second')",
    )
    .execute(store.pool())
    .await?;
    Ok((store, path))
}

async fn register(store: &Store, id: &str, name: &str) -> Result<String, StoreError> {
    store
        .register_oauth("github", "current", profile(id), name, EXPIRY)
        .await
}

#[test]
fn username_boundaries() {
    for name in [
        "", "aa", "admin", "root", "Aaa", "aAa", "0aa", "_aa", "a.b", "aé", "abc\0",
    ] {
        assert!(!allowed_username(name));
    }
    assert!(allowed_username("a_0"));
    assert!(allowed_username(&format!("a{}", "-".repeat(38))));
    assert!(!allowed_username(&"a".repeat(40)));
}

#[tokio::test]
async fn concurrent_callbacks_redeem_once_until_password_change() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    let (a, b) = tokio::join!(
        register(&store, "42", "alice"),
        register(&store, "42", "alice")
    );
    let (a, b) = (a?, b?);
    assert_ne!(a, b);
    let actor = store.session_auth_user(&a).await?.unwrap();
    assert_eq!(store.session_auth_user(&b).await?, Some(actor.clone()));
    assert!(actor.must_change_password && !actor.is_superadmin);
    assert_eq!(actor.user.username, "alice");
    assert_eq!(actor.user.kind, "human");
    assert!(matches!(
        store.oauth_link_pin(&a, "github").await,
        Err(StoreError::Forbidden)
    ));
    assert!(matches!(
        store
            .finish_oauth("github", "current", profile("42"), None)
            .await,
        Err(StoreError::Forbidden)
    ));
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT event->>'$.kind' FROM audit_log
        WHERE event->>'$.actor'=? ORDER BY id",
    )
    .bind(&actor.user.id)
    .fetch_all(store.pool())
    .await?;
    assert_eq!(events, ["oauth.register", "oauth.resume"]);
    let aliases: Vec<String> = sqlx::query_scalar("SELECT email FROM contributor_aliases")
        .fetch_all(store.pool())
        .await?;
    assert_eq!(aliases, ["dev@example.org"]);
    store
        .change_credentials(&actor.user.id, "alice", "first password", Some(&b))
        .await?;
    assert!(store.session_user(&a).await?.is_none());
    assert!(matches!(
        register(&store, "42", "alice").await,
        Err(StoreError::Conflict)
    ));
    assert!(store
        .finish_oauth("github", "current", profile("42"), None)
        .await?
        .is_some());
    with_request_actor(actor.user.id, async {
        let link = store.oauth_links(&b).await?.remove(0);
        store.unlink_oauth(&b, "github", &link.revision).await
    })
    .await?;
    assert!(matches!(
        register(&store, "42", "fresh").await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store
            .finish_oauth("github", "current", profile("42"), None)
            .await,
        Err(StoreError::NotFound)
    ));
    store.pool().close().await;
    remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn audit_failure_rolls_back_redemption_and_resume() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    sqlx::query(
        "CREATE TRIGGER reject_oauth BEFORE INSERT ON audit_log
        WHEN NEW.event->>'$.kind' IN ('oauth.register','oauth.resume')
        BEGIN SELECT RAISE(ABORT,'audit unavailable'); END",
    )
    .execute(store.pool())
    .await?;
    assert!(matches!(
        register(&store, "42", "alice").await,
        Err(StoreError::Database(_))
    ));
    let empty: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM users)
        AND NOT EXISTS(SELECT 1 FROM auth_accounts) AND NOT EXISTS(SELECT 1 FROM auth_sessions)
        AND NOT EXISTS(SELECT 1 FROM oauth_links) AND NOT EXISTS(SELECT 1 FROM contributor_aliases)
        AND NOT EXISTS(SELECT 1 FROM oauth_link_versions) AND NOT EXISTS(SELECT 1 FROM oauth_registrations)")
        .fetch_one(store.pool()).await?;
    assert!(empty);
    sqlx::query("DROP TRIGGER reject_oauth")
        .execute(store.pool())
        .await?;
    let token = register(&store, "42", "alice").await?;
    store.revoke_session(&token).await?;
    store.pool().close().await;
    let store = Store::connect(&path).await?;
    sqlx::query(
        "CREATE TRIGGER ignore_resume BEFORE INSERT ON audit_log
        WHEN NEW.event->>'$.kind'='oauth.resume' BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(store.pool())
    .await?;
    let changed = ProviderProfile {
        login: "renamed".into(),
        verified_emails: vec![],
        ..profile("42")
    };
    assert!(store
        .register_oauth("github", "current", changed, "alice", EXPIRY)
        .await
        .is_err());
    let unchanged: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM auth_sessions)
        AND EXISTS(SELECT 1 FROM oauth_links WHERE login='remote')
        AND EXISTS(SELECT 1 FROM contributor_aliases WHERE email='dev@example.org')",
    )
    .fetch_one(store.pool())
    .await?;
    assert!(unchanged);
    sqlx::query("DROP TRIGGER ignore_resume")
        .execute(store.pool())
        .await?;
    let resumed = register(&store, "42", "alice").await?;
    assert!(
        store
            .session_auth_user(&resumed)
            .await?
            .unwrap()
            .must_change_password
    );
    store.pool().close().await;
    remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn namespace_includes_pending_and_recycled_destinations() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    sqlx::raw_sql(
        "INSERT INTO users(id,username,display_name) VALUES('u','Existing','Existing');
         INSERT INTO organizations(id,name,slug) VALUES('o','Team','Team');
         INSERT INTO repositories(id,owner,name,default_branch,visibility)
             VALUES('r','Trash','code','main','private'),('s','Live','code','main','private');
         INSERT INTO repository_trash(repository_id,revision) VALUES('r','rev');
         INSERT INTO retired_repository_names VALUES('Old','code');
         INSERT INTO repository_creations VALUES('c','Building','code','main','private','nonce');
         INSERT INTO import_jobs(id,user_id,provider,state) VALUES('j','u','github','running');
         INSERT INTO import_items(id,job_id,source_url,target_owner,target_name,state) VALUES
             ('i','j','one','Queued','code','queued'),('p','j','two','Staged','code','failed');
         INSERT INTO import_installs(item_id,nonce) VALUES('p','nonce');
         INSERT INTO oauth_links(provider,external_id,user_id,login) VALUES('github','42','u','remote');",
    ).execute(store.pool()).await?;
    let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await?;
    for name in [
        "existing", "team", "trash", "live", "old", "building", "queued", "staged",
    ] {
        assert!(
            matches!(
                check_namespace(&mut tx, name, None).await,
                Err(StoreError::Conflict)
            ),
            "{name}"
        );
    }
    tx.commit().await?;
    assert!(matches!(
        register(&store, "42", "alice").await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        register(&store, "43", "team").await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store
            .register_oauth("github", "stale", profile("43"), "alice", EXPIRY)
            .await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store
            .register_oauth("github", "current", profile("43"), "alice", 0)
            .await,
        Err(StoreError::Forbidden)
    ));
    assert!(matches!(
        store.user_by_username("alice").await,
        Err(StoreError::NotFound)
    ));
    let contenders = tokio::join!(
        register(&store, "43", "alice"),
        register(&store, "44", "alice")
    );
    assert!(matches!(
        contenders,
        (Ok(_), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(_))
    ));
    store.pool().close().await;
    remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn resume_requires_the_original_invitation_account_and_link() -> Result<(), StoreError> {
    let (store, path) = fixture().await?;
    register(&store, "42", "alice").await?;
    store
        .register_oauth("gitee", "second", profile("42"), "carol", EXPIRY)
        .await?;
    assert!(matches!(
        register(&store, "42", "other").await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        store
            .register_oauth("github", "current", profile("42"), "alice", EXPIRY + 1)
            .await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        register(&store, "43", "alice").await,
        Err(StoreError::Conflict)
    ));
    sqlx::query("UPDATE oauth_registrations SET expires_at=1 WHERE username='alice'")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        register(&store, "42", "other").await,
        Err(StoreError::Conflict)
    ));
    register(&store, "42", "alice").await?;
    let pinned: i64 =
        sqlx::query_scalar("SELECT expires_at FROM oauth_registrations WHERE username='alice'")
            .fetch_one(store.pool())
            .await?;
    assert_eq!(pinned, EXPIRY);
    for change in [
        "UPDATE users SET is_superadmin=1; UPDATE users SET is_superadmin=0;",
        "UPDATE users SET kind='agent'; UPDATE users SET kind='human';",
        "UPDATE users SET username='other' WHERE username='alice'; UPDATE users SET username='alice' WHERE username='other';",
        "UPDATE auth_accounts SET must_change_password=0; UPDATE auth_accounts SET must_change_password=1;",
        "UPDATE auth_accounts SET password_hash='replacement';",
        "DELETE FROM contributor_aliases; UPDATE oauth_links SET external_id='43'; UPDATE oauth_links SET external_id='42';",
        "DELETE FROM oauth_links WHERE provider='github';
         INSERT INTO oauth_links(provider,external_id,user_id,login) SELECT 'github','42',id,'remote' FROM users WHERE username='alice';",
    ] {
        let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await?;
        sqlx::raw_sql(change).execute(&mut *tx).await?;
        assert!(matches!(resume_user(&mut tx, "github", "42", "alice", EXPIRY).await, Err(StoreError::Conflict)), "{change}");
        tx.rollback().await?;
    }
    store.pool().close().await;
    remove_fixture_files(path);
    Ok(())
}
