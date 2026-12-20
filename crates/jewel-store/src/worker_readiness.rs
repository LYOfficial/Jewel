// SPDX-License-Identifier: GPL-3.0-or-later
//! Worker capacity from the last recorded probes and current reservations.
use super::{admin_session, Store, StoreError};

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
