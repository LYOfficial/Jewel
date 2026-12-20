// SPDX-License-Identifier: GPL-3.0-or-later
//! Freeze scheduling before removing a dedicated public key. Keep the server
//! row for historical references and the envelope until SSH rejects it.
use super::{schedules, ServerRecord, Store, StoreError};
use serde_json::json;
use sqlx::{Connection, SqlitePool};

const SERVERS: &str = "CREATE TABLE IF NOT EXISTS servers (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, host TEXT NOT NULL, port INTEGER NOT NULL,
    user TEXT NOT NULL, role TEXT NOT NULL, region TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending', host_key_confirmed INTEGER NOT NULL DEFAULT 0,
    host_key_fingerprint TEXT NOT NULL DEFAULT '', labels TEXT NOT NULL DEFAULT '[]',
    capacity INTEGER NOT NULL DEFAULT 1)";
const LIVE_NAMES: &str =
    "CREATE UNIQUE INDEX IF NOT EXISTS live_server_names ON servers(name) WHERE status!='revoked'";

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // The original inline UNIQUE cannot be dropped separately. Never return
    // a connection with relaxed FK/rename settings to the shared pool.
    let legacy = "SELECT EXISTS(SELECT 1 FROM pragma_index_list('servers') i
        WHERE origin='u' AND (SELECT group_concat(name) FROM pragma_index_info(i.name))='name')";
    if !sqlx::query_scalar::<_, bool>(legacy)
        .fetch_one(pool)
        .await?
    {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(SERVERS).execute(&mut *tx).await?;
        sqlx::query(LIVE_NAMES).execute(&mut *tx).await?;
        tx.commit().await?;
        return Ok(());
    }
    let mut db = pool.acquire().await?.detach();
    // Keep existing views, triggers on other tables and child FKs pointing at
    // `servers`. DROP must not cascade to keys, probes or historical evidence.
    sqlx::raw_sql("PRAGMA foreign_keys=OFF; PRAGMA legacy_alter_table=ON;")
        .execute(&mut db)
        .await?;
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    if sqlx::query_scalar::<_, bool>(legacy)
        .fetch_one(&mut *tx)
        .await?
    {
        // Only the three storage retirement triggers belong to this table.
        // notifications::migrate reinstalls them before serving any traffic.
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
            WHERE tbl_name='servers' AND type IN ('index','trigger') AND sql IS NOT NULL
            AND NOT (type='trigger' AND name IN ('retire_storage_v1','retire_artifacts_v1','retire_build_cache_v1')))
            OR EXISTS(SELECT 1 FROM pragma_table_xinfo('servers') WHERE name NOT IN
                ('id','name','host','port','user','role','region','status','host_key_confirmed',
                 'host_key_fingerprint','labels','capacity'))",
        )
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::InvalidValue("unexpected server schema".into()));
        }
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('servers')")
                .fetch_all(&mut *tx)
                .await?;
        for (column, migration) in [
            (
                "host_key_fingerprint",
                "ALTER TABLE servers ADD COLUMN host_key_fingerprint TEXT NOT NULL DEFAULT ''",
            ),
            (
                "labels",
                "ALTER TABLE servers ADD COLUMN labels TEXT NOT NULL DEFAULT '[]'",
            ),
            (
                "capacity",
                "ALTER TABLE servers ADD COLUMN capacity INTEGER NOT NULL DEFAULT 1",
            ),
        ] {
            if !columns.iter().any(|name| name == column) {
                sqlx::query(migration).execute(&mut *tx).await?;
            }
        }
        sqlx::query("ALTER TABLE servers RENAME TO servers_before_name_reuse")
            .execute(&mut *tx)
            .await?;
        sqlx::query(SERVERS).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO servers SELECT id,name,host,port,user,role,region,status,
            host_key_confirmed,host_key_fingerprint,labels,capacity FROM servers_before_name_reuse",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("DROP TABLE servers_before_name_reuse")
            .execute(&mut *tx)
            .await?;
        sqlx::query(LIVE_NAMES).execute(&mut *tx).await?;
        if sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(&mut *tx)
            .await?
            .is_some()
        {
            return Err(StoreError::InvalidValue(
                "server migration foreign keys".into(),
            ));
        }
    }
    tx.commit().await?;
    db.close().await?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    Check,
    Start { archives: i64 },
    Disable { archives: i64 },
    Retry,
    Finish,
}

impl Store {
    // No SSH while holding this transaction. Check and apply see the same
    // blockers, including grants that could still dispatch queued work.
    pub async fn revoke_server(
        &self,
        session: &str,
        server: &ServerRecord,
        ciphertext: &[u8],
        fingerprint: &str,
        action: Revocation,
    ) -> Result<i64, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let id = &server.id;
        let status: String = sqlx::query_scalar("SELECT s.status FROM servers s JOIN server_keys k ON k.server_id=s.id
            WHERE s.id=? AND s.name=? AND s.host=? AND s.port=? AND s.user=? AND s.role=?
              AND s.host_key_confirmed=1 AND s.host_key_fingerprint=? AND s.host_key_fingerprint<>'' AND k.ciphertext=?")
            .bind(id).bind(&server.name).bind(&server.host).bind(server.port).bind(&server.user).bind(&server.role)
            .bind(&server.host_key_fingerprint).bind(ciphertext).fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        let pending = status == "revoking";
        if status == "revoked"
            || fingerprint.is_empty()
            || match action {
                Revocation::Check => status != server.status,
                Revocation::Start { .. } | Revocation::Disable { .. } => {
                    pending || status != server.status
                }
                Revocation::Retry | Revocation::Finish => !pending,
            }
        {
            return Err(StoreError::Conflict);
        }
        // A lost pull receipt must still be reconciled through this ready host.
        // Registrations already revoking before upgrade can only finish removal.
        let blocked: Option<String> = sqlx::query_scalar("SELECT CASE
            WHEN EXISTS(SELECT 1 FROM server_rotations WHERE server_id=?1) THEN 'revoke_rotation'
            WHEN EXISTS(SELECT 1 FROM server_grants WHERE server_id=?1) THEN 'revoke_grants'
            WHEN NOT ?2 AND EXISTS(SELECT 1 FROM registry_pulls WHERE server_id=?1 AND state='pending') THEN 'revoke_pull'
            WHEN EXISTS(SELECT 1 FROM worker_slots WHERE worker=?1)
              OR EXISTS(SELECT 1 FROM live_workspaces WHERE worker=?1)
              OR EXISTS(SELECT 1 FROM jobs WHERE runner_server_id=?1 AND (state='running' OR (state='queued' AND NOT auto_assign))) THEN 'revoke_jobs'
            WHEN EXISTS(SELECT 1 FROM run_releases b WHERE b.server_id=?1 AND b.phase!='finished'
                AND NOT (b.phase='bound' AND b.deployment_id IS NULL AND EXISTS(
                    SELECT 1 FROM runs r WHERE r.id=b.run_id AND r.state='Cancelled'
                    AND NOT EXISTS(SELECT 1 FROM merge_intents WHERE run_id=r.id))))
              OR EXISTS(SELECT 1 FROM deployments WHERE server_id=?1 AND state NOT IN ('succeeded','failed','rolled_back','rejected')) THEN 'revoke_releases'
            WHEN EXISTS(SELECT 1 FROM proxy_hosts p JOIN deployments d ON d.id=p.deployment_id WHERE d.server_id=?1) THEN 'revoke_proxy'
            WHEN EXISTS(SELECT 1 FROM artifact_uploads WHERE server_id=?1)
              OR EXISTS(SELECT 1 FROM artifact_copies WHERE server_id=?1)
              OR EXISTS(SELECT 1 FROM job_artifacts a JOIN jobs j ON j.id=a.job_id
                LEFT JOIN artifact_sources x ON x.job_id=a.job_id AND x.digest=a.digest
                WHERE x.server_id IS NULL AND j.runner_server_id=?1) THEN 'revoke_artifacts' END")
            .bind(id).bind(pending).fetch_one(&mut *tx).await?;
        if let Some(code) = blocked {
            return Err(StoreError::InvalidTransition(code));
        }
        let archives: i64 = sqlx::query_scalar("SELECT count(a.receipt) FROM release_archives a JOIN deployments d ON d.id=a.deployment_id WHERE d.server_id=?")
            .bind(id).fetch_one(&mut *tx).await?;
        let phase = match action {
            Revocation::Check => {
                tx.commit().await?;
                return Ok(archives);
            }
            Revocation::Start { archives: expected }
            | Revocation::Disable { archives: expected } => {
                if archives != expected {
                    return Err(StoreError::Conflict);
                }
                sqlx::query("UPDATE servers SET status='revoking' WHERE id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                if matches!(action, Revocation::Disable { .. }) {
                    "disabled_local"
                } else {
                    "revoking"
                }
            }
            Revocation::Retry => "retry",
            Revocation::Finish => {
                // Drop the trusted registration via its FK. Keep the historical
                // name, host pin and archive evidence; no remote data is deleted.
                sqlx::query("DELETE FROM server_keys WHERE server_id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE servers SET status='revoked',host_key_confirmed=0 WHERE id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM notification_items WHERE resource=? AND kind IN
                    ('disk_low','disk_critical','cleanup_error','artifact_low','artifact_full','cache_high')")
                    .bind(id).execute(&mut *tx).await?;
                "revoked"
            }
        };
        schedules::audit(&mut tx, json!({"event":"server.revoke","actor":actor,"server_id":id,
            "phase":phase,"key":fingerprint,"host_key":server.host_key_fingerprint,"archives":archives})).await?;
        tx.commit().await?;
        Ok(archives)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{with_request_actor, CreateDeploymentInput, CreateServerInput, ProbeFailure};

    fn machine() -> CreateServerInput<'static> {
        CreateServerInput {
            name: "machine",
            host: "host",
            port: 22,
            user: "runner",
            role: "worker",
            region: "east",
            host_key_confirmed: true,
            host_key_fingerprint: "pin",
            labels: "[]",
            capacity: 1,
        }
    }

    #[tokio::test]
    async fn enrollment_requires_the_original_session_and_bootstrap_key_at_commit(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("enroll-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('a','admin','Admin',1);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0);")
            .execute(store.pool()).await?;
        let first = store.issue_password_session("a", "unused").await?;
        let other = store.issue_password_session("a", "unused").await?;
        let master = crate::MasterKey::generate();
        let input = machine();
        with_request_actor("a".into(), async {
            let save = || store.save_personal_key(&first, "test", "fp", "public", b"key", &master);
            let key = save().await?;
            store.check_enrollment(&first, &input, Some(&key.id)).await?;
            store.remove_personal_key(&other, &key.id).await?;
            let replacement = save().await?;
            assert!(matches!(store.enroll_server(&first, "s", &input, Some(b"managed"), Some(&key.id)).await, Err(StoreError::NotFound)));
            let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?").bind(crate::hash_token(&first)).execute(&mut *tx).await?;
            store.check_enrollment(&first, &input, Some(&replacement.id)).await?;
            let pending = store.enroll_server(&first, "s", &input, Some(b"managed"), Some(&replacement.id));
            tokio::pin!(pending);
            assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending).await.is_err());
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            assert!(matches!(store.enroll_server(&first, "s", &input, None, None).await, Err(StoreError::Forbidden)));
            assert!(matches!(store.personal_keys(&first).await, Err(StoreError::Forbidden)));
            assert!(matches!(save().await, Err(StoreError::Forbidden)));
            assert!(matches!(store.remove_personal_key(&first, &replacement.id).await, Err(StoreError::Forbidden)));
            assert!(matches!(store.personal_key(&first, &replacement.id, &master).await, Err(StoreError::Forbidden)));
            sqlx::query("UPDATE users SET is_superadmin=0").execute(store.pool()).await?;
            assert_eq!(store.personal_keys(&other).await?.len(), 1);
            assert!(matches!(store.personal_key(&other, &replacement.id, &master).await, Err(StoreError::Forbidden)));
            assert!(matches!(store.check_enrollment(&other, &input, None).await, Err(StoreError::Forbidden)));
            assert!(store.servers().await?.is_empty());
            assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE event->>'$.kind'='ssh.key.use' OR event->>'$.event'='server.enrolled'").fetch_one(store.pool()).await?, 0);
            Ok::<_, StoreError>(())
        }).await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn legacy_migration_fails_closed_and_rolls_back_rebuild() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("revoke-{}.db", uuid::Uuid::now_v7()));
        let pool = SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await?;
        sqlx::raw_sql("CREATE TABLE servers(id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE,
            host TEXT, port INTEGER, user TEXT, role TEXT, region TEXT, status TEXT,
            host_key_confirmed INTEGER, custom TEXT);
            INSERT INTO servers VALUES('s','machine','host',22,'runner','worker','west','ready',1,'keep');
            CREATE TABLE child(id TEXT REFERENCES servers(id));
            INSERT INTO child VALUES('s');")
            .execute(&pool).await?;
        assert!(
            matches!(migrate(&pool).await, Err(StoreError::InvalidValue(code)) if code == "unexpected server schema")
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT custom FROM servers")
                .fetch_one(&pool)
                .await?,
            "keep"
        );
        // Inject a pre-existing orphan. The FK check is after DROP TABLE, so
        // this exercises rollback of the copy, rename, added columns and index.
        let mut db = pool.acquire().await?.detach();
        sqlx::raw_sql(
            "ALTER TABLE servers DROP COLUMN custom;
            PRAGMA foreign_keys=OFF; INSERT INTO child VALUES('missing');",
        )
        .execute(&mut db)
        .await?;
        db.close().await?;
        assert!(
            matches!(migrate(&pool).await, Err(StoreError::InvalidValue(code)) if code == "server migration foreign keys")
        );
        assert!(sqlx::query_scalar::<_, bool>("SELECT (SELECT name FROM servers WHERE id='s')='machine'
            AND (SELECT count(*) FROM pragma_table_info('servers'))=9
            AND EXISTS(SELECT 1 FROM pragma_index_list('servers') WHERE origin='u')
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name IN ('servers_before_name_reuse','live_server_names'))
            AND (SELECT count(*) FROM child)=2").fetch_one(&pool).await?);
        sqlx::query("DELETE FROM child WHERE id='missing'")
            .execute(&pool)
            .await?;
        migrate(&pool).await?;
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT host_key_fingerprint FROM servers JOIN child USING(id)"
            )
            .fetch_one(&pool)
            .await?,
            ""
        );
        pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn legacy_names_migrate_without_detaching_keys_or_history() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("revoke-{}.db", uuid::Uuid::now_v7()));
        let mut db = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await?;
        sqlx::raw_sql("CREATE TABLE servers(id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE,
            host TEXT NOT NULL, port INTEGER NOT NULL, user TEXT NOT NULL, role TEXT NOT NULL,
            region TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending', host_key_confirmed INTEGER NOT NULL DEFAULT 0,
            host_key_fingerprint TEXT NOT NULL DEFAULT '');
            INSERT INTO servers VALUES('old','machine','host',22,'runner','worker','east','revoked',0,'pin'),
            ('active','other','other',22,'runner','worker','west','ready',1,'other-pin');
            CREATE TABLE server_keys(server_id TEXT PRIMARY KEY REFERENCES servers(id) ON DELETE CASCADE,ciphertext BLOB NOT NULL);
            INSERT INTO server_keys VALUES('active',x'03');
            CREATE TABLE server_probes(server_id TEXT PRIMARY KEY REFERENCES servers(id) ON DELETE CASCADE,last_probe TEXT NOT NULL,probed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
            INSERT INTO server_probes(server_id,last_probe) VALUES('old','{}');
            CREATE VIEW old_inventory AS SELECT id,name FROM servers;
            CREATE TRIGGER retire_storage_v1 AFTER DELETE ON servers BEGIN SELECT 1; END;")
            .execute(&mut db).await?;
        db.close().await?;
        Store::preflight_migrations(&path).await?;
        let store = Store::connect(&path).await?;
        assert_eq!(store.server_key("active").await?, Some(vec![3]));
        assert_eq!(store.server("active").await?.capacity, 1);
        let old = store.server("old").await?;
        assert_eq!(old.name, "machine");
        store.check_server_name(&old.name).await?;
        assert!(matches!(
            store.check_server_name("other").await,
            Err(StoreError::ServerNameTaken)
        ));
        assert!(matches!(
            store.check_server_name("..").await,
            Err(StoreError::InvalidValue(_))
        ));
        assert_eq!(old.last_probe, Some(json!({})));
        assert_eq!(old.host_key_fingerprint, "pin");
        assert!(
            matches!(store.check_server_isolation(&CreateServerInput {role:"trusted",..machine()}).await,
            Err(StoreError::InvalidTransition(code)) if code=="dedicated_worker_required")
        );
        let input = machine();
        let enroll = |id| store.register_server(id, &input, Some((&[2], "admin")));
        let new = match tokio::join!(enroll("left"), enroll("right")) {
            (Ok(row), Err(StoreError::ServerNameTaken))
            | (Err(StoreError::ServerNameTaken), Ok(row)) => row,
            other => panic!("expected exactly one registration: {other:?}"),
        };
        assert_eq!(new.status, "pending");
        assert_eq!(new.last_probe, None);
        assert!(store.server_key("old").await.is_err());
        assert_eq!(store.server_key(&new.id).await?, Some(vec![2]));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM old_inventory WHERE name='machine'")
                .fetch_one(store.pool())
                .await?,
            2
        );
        assert!(
            sqlx::query("UPDATE servers SET status='ready' WHERE id='old'")
                .execute(store.pool())
                .await
                .is_err()
        );
        assert!(
            sqlx::query("INSERT INTO server_keys VALUES('missing',x'01')")
                .execute(store.pool())
                .await
                .is_err()
        );
        store.pool.close().await;
        Store::preflight_migrations(&path).await?;
        crate::remove_fixture_files(path);
        Ok(())
    }

    async fn worker_fixture() -> Result<(std::path::PathBuf, Store, String), StoreError> {
        let path = std::env::temp_dir().join(format!("revoke-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('a','admin','Admin',1),('m','member','Member',0);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0),('m','unused',0);
            INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
            VALUES('s','machine','host',22,'runner','worker','east','ready',1,'pin');
            INSERT INTO server_keys VALUES('s',x'01');
            INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('repo','admin','app','main','private');
            INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework) VALUES('t','repo','App','','single','human_required',2);
            INSERT INTO runs(id,task_id,state) VALUES('run','t','Working');
            INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,runner_server_id,max_attempts,auto_assign)
            VALUES('j','run','ci','build','[[\"true\"]]','presubmit','s',3,0);")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("a", "unused").await?;
        Ok((path, store, session))
    }

    #[tokio::test]
    async fn disable_rechecks_preview_and_rolls_back_on_audit_failure() -> Result<(), StoreError> {
        let (path, store, session) = worker_fixture().await?;
        let row = store.update_server_status("s", "offline").await?;
        let disable = Revocation::Disable { archives: 0 };
        let revoke = |step| {
            with_request_actor(
                "a".into(),
                store.revoke_server(&session, &row, &[1], "key", step),
            )
        };
        assert!(
            matches!(revoke(disable).await, Err(StoreError::InvalidTransition(code)) if code == "revoke_jobs")
        );
        sqlx::query("UPDATE jobs SET state='failed'")
            .execute(store.pool())
            .await?;
        let other = store.issue_password_session("a", "unused").await?;
        let preview = store.revoke_server(&other, &row, &[1], "key", Revocation::Check);
        assert_eq!(with_request_actor("a".into(), preview).await?, 0);
        store.revoke_session(&other).await?;
        assert!(matches!(
            with_request_actor(
                "a".into(),
                store.revoke_server(&other, &row, &[1], "key", disable)
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        for sql in [
            "UPDATE servers SET host_key_fingerprint='new-pin'",
            "UPDATE servers SET host_key_fingerprint='pin'; UPDATE server_keys SET ciphertext=x'02'",
        ] {
            sqlx::raw_sql(sql).execute(store.pool()).await?;
            assert!(matches!(revoke(disable).await, Err(StoreError::Conflict)));
        }
        sqlx::raw_sql(
            "UPDATE server_keys SET ciphertext=x'01';
            CREATE TRIGGER fail_disable BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='server.revoke' AND NEW.event->>'$.phase'='disabled_local'
            BEGIN SELECT RAISE(ABORT,'failed'); END",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            revoke(disable).await,
            Err(StoreError::Database(_))
        ));
        assert_eq!(store.server("s").await?, row);
        assert_eq!(store.server_key("s").await?, Some(vec![1]));
        sqlx::query("DROP TRIGGER fail_disable")
            .execute(store.pool())
            .await?;
        assert_eq!(revoke(disable).await?, 0);
        assert!(matches!(revoke(disable).await, Err(StoreError::Conflict)));
        let events: Vec<sqlx::types::Json<serde_json::Value>> = sqlx::query_scalar(
            "SELECT event FROM audit_log WHERE event->>'$.event'='server.revoke'",
        )
        .fetch_all(store.pool())
        .await?;
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].0,
            json!({
                "event": "server.revoke", "actor": "a", "server_id": "s",
                "phase": "disabled_local", "key": "key", "host_key": "pin", "archives": 0
            })
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn disable_fences_work_after_restart_and_allows_revocation() -> Result<(), StoreError> {
        let (path, store, session) = worker_fixture().await?;
        let row = store.server("s").await?;
        sqlx::query("UPDATE jobs SET auto_assign=1,runner_server_id=NULL,workflow_deadline=unixepoch()+3600")
            .execute(store.pool()).await?;
        let node = json!({"job_sandbox":1,"job_deadline":1});
        let ready = store
            .record_server_probe(&row, None, Ok((&node, &serde_json::Value::Null)))
            .await?;
        assert_eq!(store.queued_jobs(1).await?.len(), 1);
        let disable = Revocation::Disable { archives: 0 };
        with_request_actor(
            "a".into(),
            store.revoke_server(&session, &ready, &[1], "key", disable),
        )
        .await?;
        store.pool.close().await;

        let store = Store::connect(&path).await?;
        let pending = store.server("s").await?;
        assert_eq!(pending.status, "revoking");
        assert_eq!(store.activity_counts().await?.pending_revocations, 1);
        assert!(matches!(
            store.check_server_name("machine").await,
            Err(StoreError::ServerNameTaken)
        ));
        assert!(matches!(
            store.server_key("s").await,
            Err(StoreError::Conflict)
        ));
        assert!(store.queued_jobs(1).await?.is_empty());
        assert!(matches!(
            store.claim_job("j").await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.job("j").await?.state, "queued");
        assert!(matches!(
            store
                .record_server_probe(&pending, None, Ok((&node, &serde_json::Value::Null)))
                .await,
            Err(StoreError::Conflict)
        ));
        for access in [crate::ServerAccess::Operate, crate::ServerAccess::Probe] {
            let action = store.admit_server_action(&session, &ready, access, "{}");
            assert!(matches!(
                with_request_actor("a".into(), action).await,
                Err(StoreError::Forbidden)
            ));
        }
        let key = with_request_actor("a".into(), store.server_rotation("s", &session, true))
            .await?
            .current;
        assert_eq!(key, [1]);
        let resume = |step| {
            with_request_actor(
                "a".into(),
                store.revoke_server(&session, &pending, &key, "key", step),
            )
        };
        assert_eq!(resume(Revocation::Check).await?, 0);
        for step in [disable, Revocation::Start { archives: 0 }] {
            assert!(matches!(resume(step).await, Err(StoreError::Conflict)));
        }
        resume(Revocation::Retry).await?;
        resume(Revocation::Finish).await?;
        assert_eq!(store.server("s").await?.status, "revoked");
        store.check_server_name("machine").await?;
        assert!(matches!(
            with_request_actor("a".into(), store.server_rotation("s", &session, true)).await,
            Err(StoreError::NotFound)
        ));
        let phases: Vec<String> = sqlx::query_scalar(
            "SELECT event->>'$.phase' FROM audit_log WHERE event->>'$.event'='server.revoke' ORDER BY rowid",
        ).fetch_all(store.pool()).await?;
        assert_eq!(phases, ["disabled_local", "retry", "revoked"]);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn revocation_survives_interruption_and_fences_late_operations() -> Result<(), StoreError>
    {
        let (path, store, session) = worker_fixture().await?;
        let row = store.server("s").await?;
        let start = || {
            store.revoke_server(
                &session,
                &row,
                &[1],
                "key",
                Revocation::Start { archives: 0 },
            )
        };
        assert!(matches!(
            with_request_actor("m".into(), start()).await,
            Err(StoreError::Forbidden)
        ));
        for (sql, expected) in [
            ("SELECT 1", "revoke_jobs"),
            ("UPDATE jobs SET state='failed'; INSERT INTO agent_dispatch(run_id,phase,worker) VALUES('run','running','s')", "revoke_jobs"),
            ("DELETE FROM agent_dispatch; INSERT INTO server_grants VALUES('s','m',1,0,0,0)","revoke_grants"),
            ("DELETE FROM server_grants; INSERT INTO artifact_uploads(receipt,digest,server_id,job_id,job_version,admin) VALUES('r','d','s','j',1,1)","revoke_artifacts"),
            ("DELETE FROM artifact_uploads; INSERT INTO artifacts(digest,size,media_type,retention_until) VALUES('d',1,'bin',CURRENT_TIMESTAMP); INSERT INTO artifact_copies(digest,server_id,receipt) VALUES('d','s','r')", "revoke_artifacts"),
            ("DELETE FROM artifact_copies; INSERT INTO registry_pulls(operation_id,server_id,target_pin,repository,digest,version) VALUES('op','s','pin','repo','digest','version')", "revoke_pull"),
            ("UPDATE registry_pulls SET state='failed'; INSERT INTO server_rotations VALUES('s',x'02',0)","revoke_rotation"),
        ] {
            sqlx::raw_sql(sql).execute(store.pool()).await?;
            assert!(matches!(with_request_actor("a".into(),start()).await,Err(StoreError::InvalidTransition(code)) if code==expected));
        }
        sqlx::raw_sql(
            "DELETE FROM server_rotations; UPDATE auth_accounts SET must_change_password=1",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            with_request_actor("a".into(), start()).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("UPDATE auth_accounts SET must_change_password=0")
            .execute(store.pool())
            .await?;
        let original =
            with_request_actor("a".into(), store.server_rotation("s", &session, true)).await?;
        let stale = store.revoke_server(
            &session,
            &row,
            &[2],
            "other",
            Revocation::Start { archives: 0 },
        );
        assert!(matches!(
            with_request_actor("a".into(), stale).await,
            Err(StoreError::Conflict)
        ));
        with_request_actor("a".into(), start()).await?;
        assert!(matches!(
            with_request_actor("a".into(), start()).await,
            Err(StoreError::Conflict)
        ));
        assert!(store
            .record_server_probe(&row, None, Err(ProbeFailure::Connection))
            .await
            .is_err());
        assert!(matches!(
            store.retry_job("j").await,
            Err(StoreError::InvalidTransition(_))
        ));
        sqlx::query("INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,runner_server_id,max_attempts,auto_assign,state)
            VALUES('auto','run','ci','lint','[[\"true\"]]','presubmit','s',3,1,'failed')").execute(store.pool()).await?;
        assert_eq!(store.retry_job("auto").await?.state, "queued");
        assert!(store.queued_jobs(5).await?.is_empty());
        let rotate = store.advance_rotation(&session, &row, &original, Some(&[2]), "key", "other");
        assert!(with_request_actor("a".into(), rotate).await.is_err());
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.activity_counts().await?.pending_revocations, 1);
        let pending = store.server("s").await?;
        assert_eq!(pending.status, "revoking");
        assert!(matches!(
            store.check_server_name("machine").await,
            Err(StoreError::ServerNameTaken)
        ));
        assert!(store.server_key("s").await.is_err());
        assert!(store.update_server_status("s", "offline").await.is_err());
        let recovery = store.issue_password_session("a", "unused").await?;
        store.revoke_session(&session).await?;
        for step in [Revocation::Check, Revocation::Retry, Revocation::Finish] {
            assert!(matches!(
                with_request_actor(
                    "a".into(),
                    store.revoke_server(&session, &pending, &[1], "key", step)
                )
                .await,
                Err(StoreError::Forbidden)
            ));
        }
        let resume = |step| {
            with_request_actor(
                "a".into(),
                store.revoke_server(&recovery, &pending, &[1], "key", step),
            )
        };
        resume(Revocation::Retry).await?;
        sqlx::query("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'failed'); END").execute(store.pool()).await?;
        assert!(matches!(
            resume(Revocation::Finish).await,
            Err(StoreError::Database(_))
        ));
        assert_eq!(
            with_request_actor("a".into(), store.server_rotation("s", &recovery, true))
                .await?
                .current,
            [1]
        );
        let input = machine();
        let enroll = |id| store.register_server(id, &input, Some((&[2], "a")));
        assert!(matches!(
            enroll("new").await,
            Err(StoreError::ServerNameTaken)
        ));
        sqlx::query("DROP TRIGGER fail_audit")
            .execute(store.pool())
            .await?;
        resume(Revocation::Finish).await?;
        assert!(resume(Revocation::Finish).await.is_err());
        assert!(store.server_key("s").await.is_err());
        assert!(matches!(
            with_request_actor("a".into(), store.server_rotation("s", &recovery, true)).await,
            Err(StoreError::NotFound)
        ));
        assert!(store.update_server_status("s", "ready").await.is_err());
        assert!(store.servers().await?.is_empty());
        store.check_server_name("machine").await?;
        assert_eq!(store.activity_counts().await?.servers, 0);
        assert_eq!(store.job("j").await?.runner_server_id.as_deref(), Some("s"));
        assert_eq!(sqlx::query_scalar::<_,String>("SELECT json_extract(event,'$.phase') FROM audit_log WHERE json_extract(event,'$.event')='server.revoke' ORDER BY rowid").fetch_all(store.pool()).await?,["revoking","retry","revoked"]);
        let new = enroll("new").await?;
        assert!(matches!(
            store.server_grant("new", "m").await,
            Err(StoreError::Forbidden)
        ));
        assert_eq!(store.job("j").await?.runner_server_id.as_deref(), Some("s"));
        assert!(resume(Revocation::Finish).await.is_err());
        assert_eq!(store.server_key("new").await?, Some(vec![2]));
        for action in [Revocation::Start { archives: 0 }, Revocation::Finish] {
            with_request_actor(
                "a".into(),
                store.revoke_server(&recovery, &new, &[2], "new-key", action),
            )
            .await?;
        }
        let latest = enroll("latest").await?;
        assert_eq!(store.servers().await?, [latest]);
        for id in ["s", "new"] {
            let previous = store.server(id).await?;
            assert_eq!(previous.name, "machine");
            assert_eq!(previous.status, "revoked");
        }
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn revocation_preserves_deployment_evidence_and_blocks_late_requeue(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("revoke-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('a','admin','Admin',1);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0);
            INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
            VALUES('s','target','host',22,'runner','deploy','east','ready',1,'pin');
            INSERT INTO server_keys VALUES('s',x'01');
            INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('repo','admin','app','main','private');
            INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework) VALUES('t','repo','App','','single','human_required',2);
            INSERT INTO runs(id,task_id,state) VALUES('run','t','Merged');").execute(store.pool()).await?;
        let row = store.server("s").await?;
        let input = CreateDeploymentInput {
            run_id: "run",
            server_id: "s",
            revision: "abc",
            health: "pending",
            rollback_revision: None,
        };
        store.create_deployment("d", &input).await?;
        let session = store.issue_password_session("a", "unused").await?;
        let revoke = |step| {
            with_request_actor(
                "a".into(),
                store.revoke_server(&session, &row, &[1], "key", step),
            )
        };
        for (sql,code) in [
            ("SELECT 1","revoke_releases"),
            ("UPDATE deployments SET state='succeeded'; INSERT INTO run_releases(run_id,server_id,config_digest,deployment_id,phase) VALUES('run','s','digest','d','inspection')","revoke_releases"),
            ("UPDATE run_releases SET phase='finished'; INSERT INTO proxy_hosts(hostname,deployment_id,port,source,enabled,generation) VALUES('demo.invalid','d',8080,'none',0,'gen')","revoke_proxy"),
        ] {
            sqlx::raw_sql(sql).execute(store.pool()).await?;
            assert!(matches!(revoke(Revocation::Check).await,Err(StoreError::InvalidTransition(e)) if e==code));
        }
        sqlx::raw_sql("DELETE FROM proxy_hosts; INSERT INTO release_archives(deployment_id,digest,receipt) VALUES('d',printf('%064d',0),'receipt');
            INSERT INTO runs(id,task_id,state) VALUES('bound','t','Working');
            INSERT INTO run_releases(run_id,server_id,config_digest) VALUES('bound','s','digest')").execute(store.pool()).await?;
        assert!(
            matches!(revoke(Revocation::Check).await,Err(StoreError::InvalidTransition(e)) if e=="revoke_releases")
        );
        store
            .transition_run("bound", jewel_core::RunState::Cancelled, "stop")
            .await?;
        assert_eq!(revoke(Revocation::Check).await?, 1);
        assert!(matches!(
            revoke(Revocation::Disable { archives: 0 }).await,
            Err(StoreError::Conflict)
        ));
        assert!(revoke(Revocation::Start { archives: 0 }).await.is_err());
        revoke(Revocation::Start { archives: 1 }).await?;
        assert!(store.create_deployment("d2", &input).await.is_err());
        assert!(store.update_deployment_state("d", "queued").await.is_err());
        revoke(Revocation::Finish).await?;
        store
            .register_server(
                "replacement",
                &CreateServerInput {
                    name: "target",
                    role: "deploy",
                    ..machine()
                },
                Some((&[2], "a")),
            )
            .await?;
        assert_eq!(store.deployment("d").await?.server_id, "s");
        assert!(store.create_deployment("late", &input).await.is_err());
        assert_eq!(store.deployment("d").await?.state, "succeeded");
        assert_eq!(store.activity_counts().await?.release_archive_receipts, 1);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }
}
