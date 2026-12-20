// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::with_request_actor;
use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};
use std::path::Path;

const ZONE: &str = "0123456789abcdef0123456789abcdef";
const OP: &str = "77bda05c-84b6-4eb5-873d-48999a9ebcd2";
const OTHER: &str = "f49072cc-a558-4e28-9847-72031da834cc";
const TXT: &str = "abcdefghijklmnopqrstuvwxyz0123456789ABCDE-_";

async fn fixture(path: &Path) -> Result<(Store, String), StoreError> {
    let store = Store::connect(path).await?;
    sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('a','admin','Admin',1);
        INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','test',0);
        INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('repo','admin','app','main','private');
        INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
            VALUES('task','repo','App','','single','human_required',2);
        INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
            VALUES('s','deploy','localhost',22,'user','deploy','local','ready',1);
        INSERT INTO runs(id,task_id,state) VALUES('run','task','Succeeded');
        INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES('d','run','s','a','succeeded','healthy');
        INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase) VALUES('run','s','d','digest','finished');")
        .execute(store.pool()).await?;
    let session = store.issue_password_session("a", "test").await?;
    for host in ["app.test", "other.test"] {
        with_request_actor(
            "a".into(),
            store.approve_proxy(&session, host, "d", 8080, "acme-dns01", None),
        )
        .await?;
    }
    Ok((store, session))
}

async fn reader_fixture(path: &Path) -> Result<(Store, String, String), StoreError> {
    let (store, admin) = fixture(path).await?;
    sqlx::raw_sql(
        "INSERT INTO users(id,username,display_name) VALUES('m','member','Member'),('o','other','Other');
         INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('m','test',0),('o','test',0);
         UPDATE repositories SET owner='member';
         INSERT INTO server_grants(server_id,user_id,manage,operate,can_use,deploy)
             VALUES('s','m',0,0,0,1),('s','o',0,1,0,1);
         UPDATE proxy_hosts SET certificate=x'01',expires=unixepoch()+3600,
             generation=CASE hostname WHEN 'app.test' THEN 'app-gen' ELSE 'other-gen' END;",
    )
    .execute(store.pool())
    .await?;
    let member = store.issue_password_session("m", "test").await?;
    Ok((store, admin, member))
}

const READERS: &[(&str, &str)] = &[("app.test", "app-gen")];

fn loaded(host: &str, _: &str, server: &str, port: u16) -> bool {
    host == "app.test" && server == "s" && port == 8080
}

// For a visible deployment, the detail hint and the explicit read must agree.
async fn check_reader(
    store: &Store,
    session: &str,
    readers: &[(&str, &str)],
    allowed: bool,
) -> Result<(), StoreError> {
    let detail = store
        .visible_deployment_with_readers("d", Some(session), readers, loaded)
        .await?;
    assert_eq!(detail.site_reader, allowed);
    let json = serde_json::to_value(detail).unwrap();
    assert_eq!(
        json.get("site_reader"),
        allowed.then_some(&serde_json::Value::Bool(true))
    );
    let result = store
        .deployment_sites_with_readers(session, "d", readers)
        .await;
    if allowed {
        let (target, routes) = result?;
        assert_eq!(target.id, "d");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].hostname, "app.test");
        assert_eq!(routes[0].generation, readers[0].1);
    } else {
        assert!(matches!(result, Err(StoreError::Forbidden)));
    }
    Ok(())
}

async fn check_invalid_session(store: &Store, token: &str) {
    assert!(matches!(
        store
            .visible_deployment_with_readers("d", Some(token), READERS, loaded)
            .await,
        Err(StoreError::Forbidden)
    ));
    assert!(matches!(
        store
            .deployment_sites_with_readers(token, "d", READERS)
            .await,
        Err(StoreError::Forbidden)
    ));
}

#[tokio::test]
async fn deployment_sites_binds_reader_to_actor_and_personal_run() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, admin, member) = reader_fixture(&path).await?;
    let other = store.issue_password_session("o", "test").await?;
    with_request_actor("m".into(), async {
        check_reader(&store, &member, READERS, true).await?;
        let unavailable = store
            .visible_deployment_with_readers("d", Some(&member), READERS, |_, _, _, _| false)
            .await?;
        assert!(!unavailable.site_reader);
        assert!(
            !store
                .visible_deployment("d", Some(&member))
                .await?
                .site_reader
        );
        assert!(matches!(
            store.deployment_sites(&member, "d").await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.proxy_snapshot(&member).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store
                .deployment_sites_with_readers(&member, "missing", READERS)
                .await,
            Err(StoreError::Forbidden)
        ));
        Ok::<_, StoreError>(())
    })
    .await?;
    // The other operator can see the deployment but does not own its run.
    with_request_actor("o".into(), check_reader(&store, &other, READERS, false)).await?;
    for (actor, session) in [("a", Some(admin.as_str())), ("api-token", None)] {
        let detail = with_request_actor(
            actor.into(),
            store.visible_deployment_with_readers("d", session, READERS, loaded),
        )
        .await?;
        assert!(serde_json::to_value(detail)
            .unwrap()
            .get("site_reader")
            .is_none());
    }
    let (_, routes) = with_request_actor(
        "a".into(),
        store.deployment_sites_with_readers(&admin, "d", READERS),
    )
    .await?;
    assert_eq!(routes.len(), 2);
    for (actor, token) in [
        ("o", &member),
        ("m", &other),
        ("m", &admin),
        ("api-token", &member),
    ] {
        with_request_actor(actor.into(), check_invalid_session(&store, token)).await;
    }
    for change in [
        "UPDATE auth_accounts SET must_change_password=1 WHERE user_id='m'",
        "UPDATE auth_accounts SET must_change_password=0; UPDATE auth_sessions SET expires_at=CURRENT_TIMESTAMP WHERE user_id='m'",
        "DELETE FROM auth_sessions WHERE user_id='m'",
    ] {
        sqlx::raw_sql(change).execute(store.pool()).await?;
        with_request_actor("m".into(), check_invalid_session(&store, &member)).await;
    }
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn deployment_sites_rechecks_reader_grants_and_target() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, _, member) = reader_fixture(&path).await?;
    let check =
        |allowed| with_request_actor("m".into(), check_reader(&store, &member, READERS, allowed));
    check(true).await?;
    for change in [
        "UPDATE server_grants SET deploy=0,operate=1 WHERE user_id='m'",
        "UPDATE server_grants SET operate=0,manage=1 WHERE user_id='m'",
        "INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
             VALUES('s2','other','localhost',23,'user','deploy','local','ready',1);
         INSERT INTO server_grants(server_id,user_id,manage,operate,can_use,deploy) VALUES('s2','m',0,0,0,1)",
        "UPDATE server_grants SET deploy=1; UPDATE repositories SET owner='other'",
        "UPDATE repositories SET owner='member'; UPDATE servers SET status='degraded'",
        "UPDATE servers SET status='ready'; UPDATE run_releases SET server_id='s2'",
        "UPDATE run_releases SET server_id='s'; UPDATE runs SET state='NeedsHuman'",
        "UPDATE runs SET state='Succeeded'; INSERT INTO deployments(id,run_id,server_id,revision,state,health)
             VALUES('new','run','s','b','verifying','pending')",
        "UPDATE deployments SET state='rolled_back',rollback_revision='wrong' WHERE id='new'",
    ] {
        sqlx::raw_sql(change).execute(store.pool()).await?;
        check(false).await?;
    }
    sqlx::query("UPDATE deployments SET rollback_revision='a' WHERE id='new'")
        .execute(store.pool())
        .await?;
    check(true).await?;
    sqlx::query("DELETE FROM server_grants WHERE user_id='m'")
        .execute(store.pool())
        .await?;
    assert!(matches!(
        with_request_actor(
            "m".into(),
            store.visible_deployment_with_readers("d", Some(&member), READERS, loaded)
        )
        .await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        with_request_actor(
            "m".into(),
            store.deployment_sites_with_readers(&member, "d", READERS)
        )
        .await,
        Err(StoreError::Forbidden)
    ));
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn deployment_sites_requires_exact_reader_pair_and_live_tls() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, admin, member) = reader_fixture(&path).await?;
    for readers in [
        &[][..],
        &[("APP.test", "app-gen")][..],
        &[("app.test", "APP-gen")][..],
        &[("app.test", "other-gen"), ("other.test", "app-gen")][..],
    ] {
        with_request_actor("m".into(), check_reader(&store, &member, readers, false)).await?;
    }
    for change in [
        "UPDATE proxy_hosts SET certificate=NULL WHERE hostname='app.test'",
        "UPDATE proxy_hosts SET certificate=x'' WHERE hostname='app.test'",
        "UPDATE proxy_hosts SET certificate=x'01',expires=unixepoch() WHERE hostname='app.test'",
        "UPDATE proxy_hosts SET expires=unixepoch()+3600,source='none' WHERE hostname='app.test'",
    ] {
        sqlx::query(change).execute(store.pool()).await?;
        with_request_actor("m".into(), check_reader(&store, &member, READERS, false)).await?;
    }
    sqlx::query("UPDATE proxy_hosts SET source='custom' WHERE hostname='app.test'")
        .execute(store.pool())
        .await?;
    with_request_actor("m".into(), check_reader(&store, &member, READERS, true)).await?;
    let mut generation = "app-gen".to_string();
    for action in ["disable", "enable"] {
        with_request_actor(
            "a".into(),
            store.change_proxy(&admin, "app.test", &generation, action),
        )
        .await?;
        with_request_actor("m".into(), check_reader(&store, &member, READERS, false)).await?;
        generation = store.proxy_routes().await?.remove(0).generation;
        let updated = [("app.test", generation.as_str())];
        with_request_actor(
            "m".into(),
            check_reader(&store, &member, &updated, action == "enable"),
        )
        .await?;
    }
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn deployment_sites_requires_new_approval_after_advance() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, _, member) = reader_fixture(&path).await?;
    with_request_actor("m".into(), check_reader(&store, &member, READERS, true)).await?;
    let mut tx = store.pool.begin().await?;
    sqlx::raw_sql(
        "INSERT INTO runs(id,task_id,state) VALUES('next','task','Succeeded');
         INSERT INTO deployments(id,run_id,server_id,revision,state,health)
             VALUES('new','next','s','b','succeeded','healthy');
         INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase)
             VALUES('next','s','new','digest','finished');",
    )
    .execute(&mut *tx)
    .await?;
    advance(&mut tx, "new", "s").await?;
    tx.commit().await?;
    let route = store.proxy_routes().await?.remove(0);
    let updated = [(route.hostname.as_str(), route.generation.as_str())];
    with_request_actor("m".into(), async {
        check_reader(&store, &member, READERS, false).await?;
        for (readers, allowed) in [(READERS, false), (&updated[..], true)] {
            let detail = store
                .visible_deployment_with_readers("new", Some(&member), readers, loaded)
                .await?;
            assert_eq!(detail.site_reader, allowed);
            let result = store
                .deployment_sites_with_readers(&member, "new", readers)
                .await;
            if allowed {
                assert_eq!(result?.1.len(), 1);
            } else {
                assert!(matches!(result, Err(StoreError::Forbidden)));
            }
        }
        Ok::<_, StoreError>(())
    })
    .await?;
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn deployment_sites_filters_tls_routes_by_deployment() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, session) = fixture(&path).await?;
    let sites = || with_request_actor("a".into(), store.deployment_sites(&session, "d"));
    let (deployment, empty) = sites().await?;
    assert_eq!(deployment, store.deployment("d").await?);
    assert!(empty.is_empty());

    sqlx::raw_sql(
        "INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
             VALUES('s2','other','localhost',23,'user','deploy','local','ready',1);
         INSERT INTO runs(id,task_id,state) VALUES('run2','task','Succeeded');
         INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES
             ('d2','run2','s2','b','succeeded','healthy'),('busy','run2','s2','c','deploying','pending');
         INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase)
             VALUES('run2','s2','d2','digest','finished');
         UPDATE proxy_hosts SET certificate=x'01',expires=unixepoch()+3600 WHERE hostname='app.test';
         INSERT INTO proxy_hosts(hostname,deployment_id,port,source,generation,enabled,certificate,expires) VALUES
             ('z.test','d',8080,'custom','z',1,x'02',unixepoch()+3600),
             ('a.test','d',8080,'acme-http01','a',1,x'03',unixepoch()+3600),
             ('off.test','d',8080,'custom','off',0,x'04',unixepoch()+3600),
             ('http.test','d',8080,'none','http',1,x'05',unixepoch()+3600),
             ('empty.test','d',8080,'custom','empty',1,x'',unixepoch()+3600),
             ('pending.test','d',8080,'acme-http01','pending',1,NULL,unixepoch()+3600),
             ('old.test','d',8080,'custom','old',1,x'06',unixepoch()),
             ('unknown.test','d',8080,'custom','unknown',1,x'07',NULL),
             ('foreign.test','d2',8080,'custom','foreign',1,x'08',unixepoch()+3600);",
    )
    .execute(store.pool())
    .await?;
    let (_, routes) = sites().await?;
    assert_eq!(
        routes
            .iter()
            .map(|r| r.hostname.as_str())
            .collect::<Vec<_>>(),
        ["a.test", "app.test", "z.test"]
    );
    assert!(routes
        .iter()
        .all(|r| r.current && r.deployment_id == "d" && r.server_id == "s"));
    assert_eq!(routes[0].generation, "a");
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn deployment_sites_rechecks_admin_and_current_release_binding() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, session) = fixture(&path).await?;
    let sites = || with_request_actor("a".into(), store.deployment_sites(&session, "d"));
    assert!(matches!(
        with_request_actor("a".into(), store.deployment_sites(&session, "missing")).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        with_request_actor("other".into(), store.deployment_sites(&session, "d")).await,
        Err(StoreError::Forbidden)
    ));
    for change in [
        "INSERT INTO runs(id,task_id,state) VALUES('other','task','Succeeded'); UPDATE run_releases SET run_id='other'",
        "INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
             VALUES('s2','other','localhost',23,'user','deploy','local','ready',1);
         UPDATE run_releases SET run_id='run',server_id='s2'",
        "UPDATE run_releases SET server_id='s'; UPDATE runs SET state='NeedsHuman' WHERE id='run'",
        "UPDATE runs SET state='Succeeded'; UPDATE servers SET status='degraded'",
        "UPDATE servers SET status='ready'; UPDATE deployments SET health='failed'",
        "UPDATE deployments SET health='healthy'; UPDATE run_releases SET phase='inspection'",
        "UPDATE run_releases SET phase='finished'; DELETE FROM run_releases",
    ] {
        sqlx::raw_sql(change).execute(store.pool()).await?;
        assert!(matches!(sites().await, Err(StoreError::NotFound)), "{change}");
    }
    sqlx::query("UPDATE users SET is_superadmin=0")
        .execute(store.pool())
        .await?;
    assert!(matches!(sites().await, Err(StoreError::Forbidden)));
    sqlx::raw_sql("UPDATE users SET is_superadmin=1; DELETE FROM auth_sessions;")
        .execute(store.pool())
        .await?;
    assert!(matches!(sites().await, Err(StoreError::Forbidden)));
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn deployment_sites_checks_target_history_and_rollback() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, session) = fixture(&path).await?;
    let sites = || with_request_actor("a".into(), store.deployment_sites(&session, "d"));
    sqlx::raw_sql(
        "UPDATE proxy_hosts SET certificate=x'01',expires=unixepoch()+3600;
         INSERT INTO deployments(rowid,id,run_id,server_id,revision,state,health)
             VALUES(0,'older','run','s','old','deploying','pending');
         INSERT INTO runs(id,task_id,state) VALUES('next','task','Deploying');
         INSERT INTO deployments(id,run_id,server_id,revision,state,health,rollback_revision)
             VALUES('new','next','s','b','queued','pending',NULL);
         INSERT INTO deployments(id,run_id,server_id,revision,state,health)
             VALUES('later','run','s','c','awaiting_approval','pending');",
    )
    .execute(store.pool())
    .await?;
    assert!(matches!(sites().await, Err(StoreError::NotFound)));
    sqlx::query("UPDATE deployments SET state='failed' WHERE id='older'")
        .execute(store.pool())
        .await?;
    assert_eq!(sites().await?.1.len(), 2);
    sqlx::query("UPDATE deployments SET state='rejected' WHERE id='later'")
        .execute(store.pool())
        .await?;
    assert_eq!(sites().await?.1.len(), 2);
    for state in [
        "deploying",
        "verifying",
        "failed",
        "rollback_failed",
        "unknown",
        "succeeded",
        "rolled_back",
    ] {
        sqlx::query("UPDATE deployments SET state=? WHERE id='new'")
            .bind(state)
            .execute(store.pool())
            .await?;
        assert!(
            matches!(sites().await, Err(StoreError::NotFound)),
            "{state}"
        );
    }
    sqlx::raw_sql(
        "UPDATE deployments SET state='deploying',rollback_revision='a' WHERE id='new';
         INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase)
             VALUES('next','s','new','digest','executing');",
    )
    .execute(store.pool())
    .await?;
    store
        .finish_release("new", crate::ReleaseOutcome::RolledBack, "test")
        .await?;
    assert_eq!(sites().await?.1.len(), 2);
    sqlx::query("UPDATE deployments SET state='failed' WHERE id='new'")
        .execute(store.pool())
        .await?;
    assert!(matches!(sites().await, Err(StoreError::NotFound)));
    sqlx::query(
        "UPDATE deployments SET state='rolled_back',rollback_revision='other' WHERE id='new'",
    )
    .execute(store.pool())
    .await?;
    assert!(matches!(sites().await, Err(StoreError::NotFound)));
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn dns_intent_is_global_and_survives_replacement_and_restart() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, session) = fixture(&path).await?;
    let routes = store.proxy_routes().await?;
    let (winner, op, stale) = match tokio::join!(
        store.begin_dns_challenge(&routes[0], ZONE, OP, TXT),
        store.begin_dns_challenge(&routes[1], ZONE, OTHER, TXT),
    ) {
        (Ok(()), Err(StoreError::Conflict)) => (&routes[0], OP, OTHER),
        (Err(StoreError::Conflict), Ok(())) => (&routes[1], OTHER, OP),
        result => panic!("expected exactly one DNS reservation: {result:?}"),
    };
    with_request_actor(
        "a".into(),
        store.change_proxy(&session, &winner.hostname, &winner.generation, "delete"),
    )
    .await?;
    with_request_actor(
        "a".into(),
        store.approve_proxy(&session, &winner.hostname, "d", 8080, "acme-http01", None),
    )
    .await?;
    store.pool.close().await;
    let store = Store::connect(&path).await?;
    assert!(matches!(
        store.finish_dns_challenge(stale).await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        store.dns_challenge().await?,
        Some((winner.hostname.clone(), ZONE.into(), op.into(), TXT.into()))
    );
    assert!(!store.dns_cleanup_due(op).await?);
    sqlx::query("UPDATE acme_dns_challenge SET started=unixepoch()-61")
        .execute(store.pool())
        .await?;
    assert!(store.dns_cleanup_due(op).await?);
    store.finish_dns_challenge(op).await?;
    assert!(store.dns_challenge().await?.is_none());
    assert!(store.finish_dns_challenge(op).await.is_err());
    assert!(store
        .begin_dns_challenge(winner, ZONE, stale, TXT)
        .await
        .is_err());
    assert!(store
        .finish_certificate(winner, Ok((b"late", 123)))
        .await
        .is_err());
    let events: Vec<String> = sqlx::query_scalar("SELECT event FROM audit_log WHERE event->>'$.action' IN ('dns_begin','dns_finish') ORDER BY id")
        .fetch_all(store.pool()).await?;
    assert_eq!(events.len(), 2);
    for (event, action) in events.iter().zip(["dns_begin", "dns_finish"]) {
        assert!(event.contains(&winner.hostname) && event.contains(action));
        assert!(!event.contains(op) && !event.contains(ZONE) && !event.contains(TXT));
    }
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn dns_validation_and_audit_failures_leave_intent_unchanged() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, _) = fixture(&path).await?;
    let route = store.proxy_routes().await?.remove(0);
    for (zone, op, txt) in [
        ("bad", OP, TXT),
        (ZONE, "77bda05c-84b6-7eb5-873d-48999a9ebcd2", TXT),
        (ZONE, "77bda05c-84b6-4eb5-073d-48999a9ebcd2", TXT),
        (ZONE, OP, &TXT[1..]),
        (ZONE, OP, "abcdefghijklmnopqrstuvwxyz0123456789ABCDE-="),
    ] {
        assert!(matches!(
            store.begin_dns_challenge(&route, zone, op, txt).await,
            Err(StoreError::InvalidValue(_))
        ));
    }
    let reject = "CREATE TRIGGER reject_dns BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'audit'); END";
    sqlx::query(reject).execute(store.pool()).await?;
    assert!(store
        .begin_dns_challenge(&route, ZONE, OP, TXT)
        .await
        .is_err());
    assert!(store.dns_challenge().await?.is_none());
    sqlx::query("DROP TRIGGER reject_dns")
        .execute(store.pool())
        .await?;
    store.begin_dns_challenge(&route, ZONE, OP, TXT).await?;
    sqlx::query(reject).execute(store.pool()).await?;
    assert!(store.finish_dns_challenge(OP).await.is_err());
    assert_eq!(store.dns_challenge().await?.unwrap().2, OP);
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

#[tokio::test]
async fn both_acme_sources_recheck_approval_and_preserve_certificates() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let (store, _) = fixture(&path).await?;
    let route = store.proxy_routes().await?.remove(0);
    assert!(route.due(1));
    store
        .finish_certificate(&route, Ok((b"sealed", 4_000_000_000)))
        .await?;
    store.finish_certificate(&route, Err("offline")).await?;
    let retry = store.proxy_routes().await?.remove(0);
    assert_eq!(retry.certificate.unwrap(), b"sealed");
    assert_eq!((retry.expires, retry.failures), (Some(4_000_000_000), 1));
    assert!(retry.retry_at > 0);
    for change in [
        "UPDATE servers SET status='degraded'",
        "UPDATE proxy_hosts SET enabled=0",
        "UPDATE proxy_hosts SET generation='new' WHERE hostname='app.test'",
        "UPDATE proxy_hosts SET source='acme-http01'",
    ] {
        sqlx::query(change).execute(store.pool()).await?;
        assert!(matches!(
            store.begin_dns_challenge(&route, ZONE, OP, TXT).await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.finish_certificate(&route, Ok((b"late", 1))).await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.finish_certificate(&route, Err("late")).await,
            Err(StoreError::Conflict)
        ));
        sqlx::query("UPDATE servers SET status='ready'")
            .execute(store.pool())
            .await?;
        sqlx::query("UPDATE proxy_hosts SET enabled=1,generation=? WHERE hostname='app.test'")
            .bind(&route.generation)
            .execute(store.pool())
            .await?;
    }
    let http = store.proxy_routes().await?.remove(0);
    assert!(http.due(4_000_000_000));
    assert!(store
        .begin_dns_challenge(&http, ZONE, OP, TXT)
        .await
        .is_err());
    store
        .finish_certificate(&http, Ok((b"renewed", 5_000_000_000)))
        .await?;
    let renewed = store.proxy_routes().await?.remove(0);
    assert_eq!(renewed.certificate.unwrap(), b"renewed");
    assert_eq!(renewed.failures, 0);
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}

const OLD: &str = "CREATE TABLE IF NOT EXISTS proxy_hosts (
    hostname TEXT PRIMARY KEY COLLATE NOCASE, deployment_id TEXT NOT NULL REFERENCES deployments(id),
    port INTEGER NOT NULL CHECK(port BETWEEN 1024 AND 65535), source TEXT NOT NULL CHECK(source IN ('none','acme-http01','custom')),
    enabled INTEGER NOT NULL DEFAULT 1, expires INTEGER, certificate BLOB,
    retry_at INTEGER NOT NULL DEFAULT 0, failures INTEGER NOT NULL DEFAULT 0,
    last_error TEXT, generation TEXT NOT NULL UNIQUE)";

#[tokio::test]
async fn migrate_legacy_check_atomically_and_preserve_dependencies() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("proxy-{}.db", uuid::Uuid::now_v7()));
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true),
    )
    .await?;
    sqlx::raw_sql(
        "CREATE TABLE deployments(id TEXT PRIMARY KEY); INSERT INTO deployments VALUES('d');",
    )
    .execute(&pool)
    .await?;
    sqlx::query(OLD).execute(&pool).await?;
    sqlx::raw_sql("INSERT INTO proxy_hosts VALUES('app.test','d',8080,'acme-http01',0,99,x'0102',88,2,'retry','g');
        CREATE INDEX hosts_by_port ON proxy_hosts(port);
        CREATE TABLE refs(host TEXT REFERENCES proxy_hosts(hostname) ON DELETE CASCADE);
        INSERT INTO refs VALUES('APP.TEST');
        CREATE VIEW inventory AS SELECT * FROM proxy_hosts;
        CREATE TABLE changes(host TEXT);
        CREATE TRIGGER changed AFTER UPDATE ON proxy_hosts BEGIN INSERT INTO changes VALUES(NEW.hostname); END;
        CREATE TRIGGER read_proxy AFTER INSERT ON refs BEGIN INSERT INTO changes SELECT hostname FROM proxy_hosts; END;
        CREATE TABLE broken(id TEXT REFERENCES deployments(id));
        PRAGMA foreign_keys=OFF; INSERT INTO broken VALUES('missing'); PRAGMA foreign_keys=ON;")
        .execute(&pool).await?;
    assert!(
        matches!(migrate(&pool).await,Err(StoreError::InvalidValue(code)) if code=="proxy migration foreign keys")
    );
    assert!(sqlx::query("UPDATE proxy_hosts SET source='acme-dns01'")
        .execute(&pool)
        .await
        .is_err());
    sqlx::query("DELETE FROM broken").execute(&pool).await?;
    migrate(&pool).await?;
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM inventory WHERE hostname='app.test' AND deployment_id='d'
        AND port=8080 AND source='acme-http01' AND enabled=0 AND expires=99 AND certificate=x'0102'
        AND retry_at=88 AND failures=2 AND last_error='retry' AND generation='g')
        AND EXISTS(SELECT 1 FROM refs) AND NOT EXISTS(SELECT 1 FROM changes)
        AND EXISTS(SELECT 1 FROM pragma_index_list('proxy_hosts') WHERE name='hosts_by_port')"
        )
        .fetch_one(&pool)
        .await?
    );
    sqlx::raw_sql(
        "UPDATE proxy_hosts SET source='acme-dns01'; INSERT INTO refs VALUES('app.test');",
    )
    .execute(&pool)
    .await?;
    sqlx::query(OLD).execute(&pool).await?;
    migrate(&pool).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM changes WHERE host='app.test'")
            .fetch_one(&pool)
            .await?,
        2
    );
    assert!(sqlx::query("INSERT INTO refs VALUES('missing')")
        .execute(&pool)
        .await
        .is_err());
    assert!(sqlx::query("UPDATE proxy_hosts SET source='unknown'")
        .execute(&pool)
        .await
        .is_err());
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_optional(&pool)
        .await?
        .is_none());
    pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}
