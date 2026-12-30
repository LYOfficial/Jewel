// SPDX-License-Identifier: GPL-3.0-or-later
//! Worker capacity from the last recorded probes and current reservations.
use super::{admin_session, server_access::pinned_host, ServerRecord, Store, StoreError};

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct WorkerReadiness {
    /// Number of ordinary workers with at least one available slot.
    pub workers: i64,
    /// Number of enrolled trusted workers with at least one available slot.
    pub trusted: i64,
    pub items: Vec<WorkerReadinessItem>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct WorkerReadinessItem {
    pub id: String,
    pub name: String,
    pub role: String,
    pub free_slots: i64,
    #[schema(
        pattern = "^(not_ready|unconfirmed|duplicate_pin|missing_key|sandbox|deadline|env_pipe|trust|busy|ready)$"
    )]
    pub reason: String,
}

impl Store {
    /// Check again after the SSH comparison. In the final write transaction,
    /// pause dispatch until a successful probe publishes fresh capabilities.
    /// The caller holds this host's probe guard through upload and re-probe.
    pub async fn admit_worker_rollout(
        &self,
        session: &str,
        server: &ServerRecord,
        drain: bool,
        event: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        admin_session(&mut tx, session).await?;
        pinned_host(&mut tx, server).await?;
        let idle: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM servers s
             JOIN server_keys k ON k.server_id=s.id AND length(k.ciphertext)>0
             JOIN server_probes p ON p.server_id=s.id
             WHERE s.id=? AND s.name=? AND s.status='ready'
             AND (s.role='worker' OR (s.role='trusted' AND EXISTS(
                 SELECT 1 FROM trusted_workers w WHERE w.server_id=s.id AND w.fingerprint=s.host_key_fingerprint)))
             AND NOT EXISTS(SELECT 1 FROM servers other WHERE other.id<>s.id
                 AND other.status!='revoked' AND other.host_key_fingerprint=s.host_key_fingerprint)
             AND NOT EXISTS(SELECT 1 FROM server_rotations WHERE server_id=s.id)
             AND NOT EXISTS(SELECT 1 FROM jobs WHERE runner_server_id=s.id AND state='running')
             AND NOT EXISTS(SELECT 1 FROM worker_slots WHERE worker=s.id)
             AND NOT EXISTS(SELECT 1 FROM live_workspaces WHERE worker=s.id))",
        )
        .bind(&server.id)
        .bind(&server.name)
        .fetch_one(&mut *tx)
        .await?;
        if !idle || server.status != "ready" || server.host_key_fingerprint.trim().is_empty() {
            return Err(StoreError::Conflict);
        }
        if drain {
            // All claim paths require 'ready'. Keep the last known probe and
            // let the standard guarded scheduler recover after an interruption.
            sqlx::query("UPDATE servers SET status='degraded' WHERE id=?")
                .bind(&server.id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(event)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The caller holds the probe guard through preparation and the next probe.
    /// An empty queue alone cannot exclude a new claim after this commit: the
    /// saved capabilities must exclude both job and agent dispatch as well.
    pub async fn admit_worker_preparation(
        &self,
        session: &str,
        server: &ServerRecord,
        event: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        admin_session(&mut tx, session).await?;
        pinned_host(&mut tx, server).await?;
        if server.status != "ready"
            || server.host_key_confirmed != 1
            || server.host_key_fingerprint.trim().is_empty()
        {
            return Err(StoreError::Conflict);
        }

        // Match job_dispatch_v10 for ordinary workers. Trusted nodes also need
        // job_env_pipe; check enrollment independently so legacy nodes qualify.
        let admitted = sqlx::query(
            "INSERT INTO audit_log(event) SELECT ? FROM servers s
             JOIN server_keys k ON k.server_id=s.id AND length(k.ciphertext)>0
             JOIN server_probes p ON p.server_id=s.id
             WHERE s.id=? AND s.name=? AND s.status='ready' AND s.role IN ('worker','trusted')
             AND NOT EXISTS(SELECT 1 FROM servers other WHERE other.id<>s.id
                 AND other.status!='revoked' AND other.host_key_fingerprint=s.host_key_fingerprint)
             AND NOT EXISTS(SELECT 1 FROM server_rotations WHERE server_id=s.id)
             AND NOT EXISTS(SELECT 1 FROM jobs WHERE runner_server_id=s.id AND state='running')
             AND NOT EXISTS(SELECT 1 FROM worker_slots WHERE worker=s.id)
             AND CASE WHEN json_valid(p.last_probe) THEN
                 json_type(p.last_probe,'$.node.job_sandbox')='integer'
                 AND NOT EXISTS(SELECT 1 FROM agent_workers_v1 WHERE id=s.id)
                 AND CASE s.role WHEN 'worker' THEN
                     json_extract(p.last_probe,'$.node.job_sandbox') IS NOT 1
                     OR json_type(p.last_probe,'$.node.job_deadline') IS NOT 'integer'
                     OR json_extract(p.last_probe,'$.node.job_deadline') IS NOT 1
                 ELSE EXISTS(SELECT 1 FROM trusted_workers w WHERE w.server_id=s.id
                         AND w.fingerprint=s.host_key_fingerprint)
                     AND NOT EXISTS(SELECT 1 FROM trusted_nodes WHERE id=s.id)
                 END
             END",
        )
        .bind(event)
        .bind(&server.id)
        .bind(&server.name)
        .execute(&mut *tx)
        .await?;
        if admitted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn worker_readiness(&self, session: &str) -> Result<WorkerReadiness, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        // Count pins across all roles before filtering the report. A deploy host
        // can share a worker's pin even if it has never passed a probe.
        let items = sqlx::query_as::<_, WorkerReadinessItem>(
            "WITH duplicate_pins AS (
                SELECT host_key_fingerprint FROM servers WHERE status!='revoked'
                GROUP BY host_key_fingerprint HAVING count(*)>1
            ), reserved AS (
                SELECT worker,sum(slots) AS slots FROM worker_slots GROUP BY worker
            ), checked AS MATERIALIZED (
                SELECT s.id,s.name,s.role,
                    s.capacity - coalesce(r.slots,0) - (SELECT count(*) FROM jobs j
                        WHERE j.runner_server_id=s.id AND j.state='running') AS available,
                    CASE
                        WHEN s.status!='ready' THEN 'not_ready'
                        WHEN s.host_key_confirmed!=1 OR trim(s.host_key_fingerprint)='' THEN 'unconfirmed'
                        WHEN d.host_key_fingerprint IS NOT NULL THEN 'duplicate_pin'
                        WHEN k.server_id IS NULL THEN 'missing_key'
                        WHEN json_valid(p.last_probe) IS NOT 1 THEN 'sandbox'
                        WHEN json_type(p.last_probe,'$.node.job_sandbox') IS NOT 'integer'
                          OR json_extract(p.last_probe,'$.node.job_sandbox') IS NOT 1 THEN 'sandbox'
                        WHEN json_type(p.last_probe,'$.node.job_deadline') IS NOT 'integer'
                          OR json_extract(p.last_probe,'$.node.job_deadline') IS NOT 1 THEN 'deadline'
                        WHEN s.role='trusted' AND (json_type(p.last_probe,'$.node.job_env_pipe') IS NOT 'integer'
                          OR json_extract(p.last_probe,'$.node.job_env_pipe') IS NOT 1) THEN 'env_pipe'
                        WHEN s.role='trusted' AND NOT EXISTS(SELECT 1 FROM trusted_nodes n WHERE n.id=s.id) THEN 'trust'
                    END AS blocker
                FROM servers s
                LEFT JOIN duplicate_pins d ON d.host_key_fingerprint=s.host_key_fingerprint
                LEFT JOIN server_keys k ON k.server_id=s.id AND length(k.ciphertext)>0
                LEFT JOIN server_probes p ON p.server_id=s.id
                LEFT JOIN reserved r ON r.worker=s.id
                WHERE s.status!='revoked' AND s.role IN ('worker','trusted')
            ) SELECT id,name,role,
                CASE WHEN blocker IS NULL AND available>0 THEN available ELSE 0 END AS free_slots,
                coalesce(blocker, CASE WHEN available>0 THEN 'ready' ELSE 'busy' END) AS reason
            FROM checked ORDER BY name",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let ready = |role: &str| {
            items
                .iter()
                .filter(|item| item.role == role && item.reason == "ready")
                .count() as i64
        };
        Ok(WorkerReadiness {
            workers: ready("worker"),
            trusted: ready("trusted"),
            items,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{remove_fixture_files, tests::trigger_admin, with_request_actor};
    use std::path::PathBuf;

    async fn fixture() -> Result<(Store, PathBuf, String), StoreError> {
        let path =
            std::env::temp_dir().join(format!("jewel-readiness-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let session = trigger_admin(&store).await?;
        sqlx::raw_sql(
            r#"INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint,capacity)
                VALUES('w','build','host',22,'runner','worker','test','ready',1,'pin',4);
            INSERT INTO server_keys(server_id,ciphertext) VALUES('w',x'01');
            INSERT INTO server_probes(server_id,last_probe)
                VALUES('w','{"node":{"job_sandbox":1,"job_deadline":1}}');"#,
        )
        .execute(store.pool())
        .await?;
        Ok((store, path, session))
    }

    async fn cleanup(store: Store, path: PathBuf) {
        store.pool().close().await;
        remove_fixture_files(path);
    }

    async fn report(store: &Store, session: &str) -> Result<WorkerReadiness, StoreError> {
        with_request_actor("admin".into(), store.worker_readiness(session)).await
    }

    const PREPARE: &str = r#"{"event":"server.prepare_worker","server_id":"w","actor":"admin"}"#;

    async fn prepare(store: &Store, session: &str, row: &ServerRecord) -> Result<(), StoreError> {
        with_request_actor(
            "admin".into(),
            store.admit_worker_preparation(session, row, PREPARE),
        )
        .await
    }

    const ROLLOUT: &str = r#"{"event":"server.rollout_node","server_id":"w","actor":"admin"}"#;

    async fn rollout(
        store: &Store,
        session: &str,
        row: &ServerRecord,
        drain: bool,
    ) -> Result<(), StoreError> {
        with_request_actor(
            "admin".into(),
            store.admit_worker_rollout(session, row, drain, ROLLOUT),
        )
        .await
    }

    #[tokio::test]
    async fn rollout_drains_before_new_job_and_agent_claims_until_reprobed(
    ) -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        sqlx::raw_sql(
            "UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.agent_sandbox',1);
            INSERT INTO repositories(id,owner,name,default_branch,visibility)
                VALUES('repo','acme','app','main','private');
            INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                VALUES('task','repo','App','','single','human_required',1);
            INSERT INTO runs(id,task_id,state) VALUES('run','task','Queued');
            INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,runner_server_id,state,commands,workflow_deadline)
                VALUES('build','run','CI','build','presubmit','w','queued','[[\"true\"]]',unixepoch()+600);
            INSERT INTO agent_dispatch(run_id,phase) VALUES('run','queued')",
        )
        .execute(store.pool())
        .await?;
        let row = store.server("w").await?;
        rollout(&store, &session, &row, false).await?;
        assert_eq!(store.server("w").await?, row);
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE jobs SET state='running'")
            .execute(&mut *tx)
            .await?;
        {
            let pending = rollout(&store, &session, &row, true);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Conflict)));
        }
        assert_eq!(store.server("w").await?, row);
        sqlx::raw_sql("UPDATE jobs SET state='queued'; UPDATE agent_dispatch SET worker='w'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            rollout(&store, &session, &row, true).await,
            Err(StoreError::Conflict)
        ));
        sqlx::raw_sql("UPDATE agent_dispatch SET worker=NULL;
            CREATE TRIGGER reject_rollout BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'failed'); END")
            .execute(store.pool()).await?;
        assert!(matches!(
            rollout(&store, &session, &row, true).await,
            Err(StoreError::Database(_))
        ));
        assert_eq!(store.server("w").await?, row);
        sqlx::query("DROP TRIGGER reject_rollout")
            .execute(store.pool())
            .await?;
        rollout(&store, &session, &row, true).await?;
        let held = store.server("w").await?;
        assert_eq!(held.status, "degraded");
        assert_eq!(held.last_probe, row.last_probe);
        assert_eq!(report(&store, &session).await?.workers, 0);
        assert!(matches!(
            rollout(&store, &session, &row, true).await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.claim_job("build").await,
            Err(StoreError::Conflict)
        ));
        assert!(store.claim_agent().await?.is_none());
        let node = serde_json::json!({"job_sandbox":1,"job_deadline":1,"agent_sandbox":1});
        assert!(matches!(
            store
                .record_server_probe(&row, None, Ok((&node, &serde_json::Value::Null)))
                .await,
            Err(StoreError::Conflict)
        ));
        store
            .record_server_probe(&held, None, Ok((&node, &serde_json::Value::Null)))
            .await?;
        assert_eq!(
            store.claim_job("build").await?.runner_server_id.as_deref(),
            Some("w")
        );
        assert_eq!(store.claim_agent().await?.unwrap().worker, "w");
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn rollout_requires_same_admin_pin_name_and_managed_worker() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let row = store.server("w").await?;
        assert!(matches!(
            rollout(&store, "another", &row, true).await,
            Err(StoreError::Forbidden)
        ));
        for change in [
            "UPDATE servers SET name='renamed'",
            "UPDATE servers SET name='build', role='deploy'",
            "UPDATE servers SET role='trusted'",
            "INSERT INTO trusted_workers VALUES('w','old','admin')",
        ] {
            sqlx::query(change).execute(store.pool()).await?;
            let target = if change.contains("renamed") {
                row.clone()
            } else {
                store.server("w").await?
            };
            assert!(matches!(
                rollout(&store, &session, &target, true).await,
                Err(StoreError::Conflict)
            ));
        }
        sqlx::raw_sql("UPDATE trusted_workers SET fingerprint='pin';
            INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
            VALUES('dup','alias','host',22,'runner','deploy','test','ready',1,'pin')")
            .execute(store.pool()).await?;
        let trusted = store.server("w").await?;
        assert!(matches!(
            rollout(&store, &session, &trusted, true).await,
            Err(StoreError::Conflict)
        ));
        sqlx::raw_sql(
            "UPDATE servers SET status='revoked' WHERE id='dup';
            UPDATE server_keys SET ciphertext=x'' WHERE server_id='w'",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            rollout(&store, &session, &trusted, true).await,
            Err(StoreError::Conflict)
        ));
        sqlx::query("UPDATE server_keys SET ciphertext=x'01' WHERE server_id='w'")
            .execute(store.pool())
            .await?;
        rollout(&store, &session, &trusted, true).await?;
        assert_eq!(store.server("w").await?.status, "degraded");
        cleanup(store, path).await;
        Ok(())
    }

    async fn unavailable(store: &Store) -> Result<ServerRecord, StoreError> {
        sqlx::query(
            r#"UPDATE server_probes SET last_probe='{"node":{"job_sandbox":0,"agent_sandbox":0}}'"#,
        )
        .execute(store.pool())
        .await?;
        store.server("w").await
    }

    #[tokio::test]
    async fn preparation_rechecks_exact_human_admin_after_writer_wait() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let row = unavailable(&store).await?;
        let other = store.issue_password_session("admin", "unused").await?;
        assert!(matches!(
            with_request_actor(
                "other".into(),
                store.admit_worker_preparation(&session, &row, PREPARE)
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        {
            let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(crate::hash_token(&session))
                .execute(&mut *tx)
                .await?;
            let pending = prepare(&store, &session, &row);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
        }
        prepare(&store, &other, &row).await?;
        for change in [
            "UPDATE users SET is_superadmin=0",
            "UPDATE users SET is_superadmin=1,kind='agent'",
            "UPDATE users SET kind='human'; UPDATE auth_accounts SET must_change_password=1",
        ] {
            sqlx::raw_sql(change).execute(store.pool()).await?;
            assert!(matches!(
                prepare(&store, &other, &row).await,
                Err(StoreError::Forbidden)
            ));
        }
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn preparation_requires_pinned_managed_identity_and_probe() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let row = unavailable(&store).await?;
        for change in [
            "UPDATE servers SET host='changed'",
            "UPDATE servers SET host='host',port=23",
            "UPDATE servers SET port=22,user='changed'",
            "UPDATE servers SET user='runner',host_key_fingerprint='changed'",
            "UPDATE servers SET host_key_fingerprint='pin',host_key_confirmed=0",
            "UPDATE servers SET host_key_confirmed=1,status='offline'",
            "UPDATE servers SET status='ready'; INSERT INTO server_rotations VALUES('w',x'02',0)",
            "UPDATE server_rotations SET promoted=1",
            "DELETE FROM server_rotations; UPDATE server_keys SET ciphertext=x''",
            "DELETE FROM server_keys",
            "INSERT INTO server_keys VALUES('w',x'01'); INSERT INTO servers(id,name,host,port,user,role,region,host_key_fingerprint)
                VALUES('d','deploy','alias',22,'user','deploy','test','pin')",
            "UPDATE servers SET status='revoked' WHERE id='d'; UPDATE server_probes SET last_probe='invalid'",
            "UPDATE server_probes SET last_probe='{}'",
            "DELETE FROM server_probes",
        ] {
            sqlx::raw_sql(change).execute(store.pool()).await?;
            assert!(matches!(prepare(&store, &session, &row).await,
                Err(StoreError::Forbidden | StoreError::Conflict)), "{change}");
        }
        sqlx::raw_sql(r#"INSERT INTO server_probes(server_id,last_probe) VALUES('w','{"node":{"job_sandbox":0}}');
            UPDATE servers SET role='deploy' WHERE id='w'"#).execute(store.pool()).await?;
        let deploy = store.server("w").await?;
        assert!(matches!(
            prepare(&store, &session, &deploy).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE event=?")
                .bind(PREPARE)
                .fetch_one(store.pool())
                .await?,
            0
        );
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn preparation_blocks_either_dispatch_path_and_allows_legacy_trusted(
    ) -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let row = unavailable(&store).await?;
        prepare(&store, &session, &row).await?;
        for node in [
            r#"{"job_sandbox":0,"agent_sandbox":1}"#,
            r#"{"job_sandbox":1,"job_deadline":1,"agent_sandbox":0}"#,
        ] {
            sqlx::query("UPDATE server_probes SET last_probe=json_object('node',json(?))")
                .bind(node)
                .execute(store.pool())
                .await?;
            assert!(matches!(
                prepare(&store, &session, &row).await,
                Err(StoreError::Conflict)
            ));
        }
        sqlx::query("UPDATE servers SET role='trusted'")
            .execute(store.pool())
            .await?;
        let trusted = store.server("w").await?;
        for change in [
            "INSERT INTO trusted_workers VALUES('w','old','admin')",
            "DELETE FROM trusted_workers",
        ] {
            sqlx::query(change).execute(store.pool()).await?;
            assert!(matches!(
                prepare(&store, &session, &trusted).await,
                Err(StoreError::Conflict)
            ));
        }
        sqlx::raw_sql(
            "INSERT INTO trusted_workers VALUES('w','pin','admin');
            UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.agent_sandbox',1)",
        )
        .execute(store.pool())
        .await?;
        prepare(&store, &session, &trusted).await?;
        sqlx::query(
            "UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.job_env_pipe',1)",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            prepare(&store, &session, &trusted).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE event=?")
                .bind(PREPARE)
                .fetch_one(store.pool())
                .await?,
            2
        );
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn preparation_blocks_inflight_work_and_requires_audit() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let row = unavailable(&store).await?;
        sqlx::raw_sql(
            "INSERT INTO repositories(id,owner,name,default_branch,visibility)
                VALUES('repo','acme','app','main','private');
            INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                VALUES('task','repo','App','','single','human_required',1);
            INSERT INTO runs(id,task_id,state) VALUES('run','task','Working');
            INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,runner_server_id,state)
                VALUES('build','run','CI','build','presubmit','w','running')",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            prepare(&store, &session, &row).await,
            Err(StoreError::Conflict)
        ));
        sqlx::raw_sql(
            "UPDATE jobs SET state='failed';
            INSERT INTO agent_dispatch(run_id,phase,worker) VALUES('run','running','w')",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            prepare(&store, &session, &row).await,
            Err(StoreError::Conflict)
        ));
        sqlx::raw_sql("DELETE FROM agent_dispatch;
            CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'failed'); END")
            .execute(store.pool()).await?;
        assert!(matches!(
            prepare(&store, &session, &row).await,
            Err(StoreError::Database(_))
        ));
        sqlx::query("DROP TRIGGER fail_audit")
            .execute(store.pool())
            .await?;
        prepare(&store, &session, &row).await?;
        assert_eq!(store.server("w").await?, row);

        // New work can queue during SSH. Neither claim path may select this
        // worker until a successful probe changes the recorded capabilities.
        sqlx::raw_sql(
            r#"UPDATE jobs SET state='queued',commands='[["true"]]',workflow_deadline=unixepoch()+600;
            UPDATE runs SET state='Queued';
            INSERT INTO agent_dispatch(run_id,phase) VALUES('run','queued')"#,
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            store.claim_job("build").await,
            Err(StoreError::Conflict)
        ));
        assert!(store.claim_agent().await?.is_none());
        let node = serde_json::json!({"job_sandbox":1,"job_deadline":1,"agent_sandbox":1});
        store
            .record_server_probe(&row, None, Ok((&node, &serde_json::Value::Null)))
            .await?;
        assert_eq!(
            store.claim_job("build").await?.runner_server_id.as_deref(),
            Some("w")
        );
        assert_eq!(store.claim_agent().await?.unwrap().worker, "w");
        cleanup(store, path).await;
        Ok(())
    }

    async fn blocked(store: &Store, session: &str, reason: &str) -> Result<(), StoreError> {
        let result = report(store, session).await?;
        assert_eq!((result.workers, result.trusted), (0, 0));
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].reason, reason);
        assert_eq!(result.items[0].free_slots, 0);
        Ok(())
    }

    #[tokio::test]
    async fn requires_live_human_admin_session_for_actor() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        assert_eq!(report(&store, &session).await?.workers, 1);
        assert!(matches!(
            with_request_actor("other".into(), store.worker_readiness(&session)).await,
            Err(StoreError::Forbidden)
        ));
        for change in [
            "UPDATE users SET is_superadmin=0 WHERE id='admin'",
            "UPDATE users SET is_superadmin=1,kind='agent' WHERE id='admin'",
            "UPDATE users SET kind='human' WHERE id='admin'; DELETE FROM auth_sessions",
        ] {
            sqlx::raw_sql(change).execute(store.pool()).await?;
            assert!(matches!(
                report(&store, &session).await,
                Err(StoreError::Forbidden)
            ));
        }
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn checks_identity_key_and_probe_in_order() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        sqlx::raw_sql(
            "DELETE FROM server_probes; DELETE FROM server_keys;
            UPDATE servers SET status='revoking',host_key_confirmed=0;",
        )
        .execute(store.pool())
        .await?;
        blocked(&store, &session, "not_ready").await?;
        for (change, reason) in [
            ("UPDATE servers SET status='ready'", "unconfirmed"),
            (
                "UPDATE servers SET host_key_confirmed=1,host_key_fingerprint=''",
                "unconfirmed",
            ),
            (
                "UPDATE servers SET host_key_fingerprint='pin'",
                "missing_key",
            ),
            (
                "INSERT INTO server_keys(server_id,ciphertext) VALUES('w',x'')",
                "missing_key",
            ),
            ("UPDATE server_keys SET ciphertext=x'01'", "sandbox"),
        ] {
            sqlx::query(change).execute(store.pool()).await?;
            blocked(&store, &session, reason).await?;
        }
        for (probe, reason) in [
            ("invalid", "sandbox"),
            (r#"{"node":{"job_sandbox":0}}"#, "sandbox"),
            (
                r#"{"node":{"job_sandbox":true,"job_deadline":1}}"#,
                "sandbox",
            ),
            (
                r#"{"node":{"job_sandbox":1.0,"job_deadline":1}}"#,
                "sandbox",
            ),
            (r#"{"node":{"job_sandbox":1}}"#, "deadline"),
            (r#"{"node":{"job_sandbox":1,"job_deadline":2}}"#, "deadline"),
            (
                r#"{"node":{"job_sandbox":1,"job_deadline":true}}"#,
                "deadline",
            ),
            (
                r#"{"node":{"job_sandbox":1,"job_deadline":"1"}}"#,
                "deadline",
            ),
        ] {
            sqlx::query("INSERT OR REPLACE INTO server_probes(server_id,last_probe) VALUES('w',?)")
                .bind(probe)
                .execute(store.pool())
                .await?;
            blocked(&store, &session, reason).await?;
        }
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn excludes_all_matching_pins_including_deploy_until_revoked() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        sqlx::raw_sql(
            "INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                VALUES('t','secure','other',22,'runner','trusted','test','ready',1,'pin'),
                      ('d','deploy','target',22,'runner','deploy','test','offline',0,'pin');",
        ).execute(store.pool()).await?;
        let result = report(&store, &session).await?;
        assert_eq!(
            (result.workers, result.trusted, result.items.len()),
            (0, 0, 2)
        );
        for item in result.items {
            assert_eq!(item.reason, "duplicate_pin");
            assert_eq!(item.free_slots, 0);
        }
        sqlx::query("UPDATE servers SET status='revoked' WHERE id='t'")
            .execute(store.pool())
            .await?;
        blocked(&store, &session, "duplicate_pin").await?;
        sqlx::query("UPDATE servers SET status='revoked' WHERE id='d'")
            .execute(store.pool())
            .await?;
        let result = report(&store, &session).await?;
        assert_eq!((result.workers, result.items.len()), (1, 1));
        assert_eq!(result.items[0].free_slots, 4);
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn trusted_requires_integer_env_pipe_and_matching_enrollment() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        sqlx::query("UPDATE servers SET role='trusted'")
            .execute(store.pool())
            .await?;
        blocked(&store, &session, "env_pipe").await?;
        sqlx::query("UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.job_env_pipe',json('true'))")
            .execute(store.pool()).await?;
        blocked(&store, &session, "env_pipe").await?;
        sqlx::query(
            "UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.job_env_pipe',1)",
        )
        .execute(store.pool())
        .await?;
        blocked(&store, &session, "trust").await?;
        sqlx::query("INSERT INTO trusted_workers(server_id,fingerprint,enrolled_by) VALUES('w','old','admin')")
            .execute(store.pool()).await?;
        blocked(&store, &session, "trust").await?;
        sqlx::query("UPDATE trusted_workers SET fingerprint='pin'")
            .execute(store.pool())
            .await?;
        let result = report(&store, &session).await?;
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::json!({
                "workers":0, "trusted":1, "items":[{
                    "id":"w", "name":"build", "role":"trusted", "free_slots":4, "reason":"ready"
                }]
            })
        );
        cleanup(store, path).await;
        Ok(())
    }

    #[tokio::test]
    async fn subtracts_running_jobs_and_group_slots() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        sqlx::raw_sql(
            "INSERT INTO repositories(id,owner,name,default_branch,visibility)
                VALUES('repo','acme','app','main','private');
            INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                VALUES('task','repo','App','','group','human_required',1);
            INSERT INTO runs(id,task_id,state) VALUES('run','task','Working');
            INSERT INTO agent_dispatch(run_id,phase,worker) VALUES('run','running','w');
            INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,runner_server_id,state)
                VALUES('build','run','CI','build','presubmit','w','running'),
                      ('test','run','CI','test','presubmit','w','queued');",
        )
        .execute(store.pool())
        .await?;
        let result = report(&store, &session).await?;
        assert_eq!(result.workers, 1);
        assert_eq!(result.items[0].free_slots, 1);
        for capacity in [3, 2] {
            sqlx::query("UPDATE servers SET capacity=?")
                .bind(capacity)
                .execute(store.pool())
                .await?;
            blocked(&store, &session, "busy").await?;
        }
        cleanup(store, path).await;
        Ok(())
    }
}
