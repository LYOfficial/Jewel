// SPDX-License-Identifier: GPL-3.0-or-later
//! Freeze scheduling before removing a dedicated public key. Keep the server
//! row for historical references and the envelope until SSH rejects it.
use super::{schedules, ServerRecord, Store, StoreError};
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    Check,
    Start { archives: i64 },
    Retry,
    Finish,
}

impl Store {
    // No SSH while holding this transaction. Check and apply see the same
    // blockers, including grants that could still dispatch queued work.
    pub async fn revoke_server(
        &self,
        server: &ServerRecord,
        ciphertext: &[u8],
        fingerprint: &str,
        action: Revocation,
    ) -> Result<i64, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = schedules::admin(&mut tx).await?;
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM auth_accounts WHERE user_id=? AND must_change_password=0)",
        )
        .bind(&actor)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::Forbidden);
        }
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
                Revocation::Start { .. } => pending || status != server.status,
                Revocation::Retry | Revocation::Finish => !pending,
            }
        {
            return Err(StoreError::Conflict);
        }
        let blocked: Option<String> = sqlx::query_scalar("SELECT CASE
            WHEN EXISTS(SELECT 1 FROM server_rotations WHERE server_id=?1) THEN 'revoke_rotation'
            WHEN EXISTS(SELECT 1 FROM server_grants WHERE server_id=?1) THEN 'revoke_grants'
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
            .bind(id).fetch_one(&mut *tx).await?;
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
            Revocation::Start { archives: expected } => {
                if archives != expected {
                    return Err(StoreError::Conflict);
                }
                sqlx::query("UPDATE servers SET status='revoking' WHERE id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                "revoking"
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
    use crate::{with_request_actor, CreateDeploymentInput, ProbeFailure};

    #[tokio::test]
    async fn revocation_survives_interruption_and_fences_late_operations() -> Result<(), StoreError>
    {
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
        let row = store.server("s").await?;
        let start = || store.revoke_server(&row, &[1], "key", Revocation::Start { archives: 0 });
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
            ("DELETE FROM artifact_copies; INSERT INTO server_rotations VALUES('s',x'02',0)","revoke_rotation"),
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
        let original = store.server_rotation("s").await?;
        let stale = store.revoke_server(&row, &[2], "other", Revocation::Start { archives: 0 });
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
        let rotate = store.advance_rotation(&row, &original, Some(&[2]), "key", "other");
        assert!(with_request_actor("a".into(), rotate).await.is_err());
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.activity_counts().await?.pending_revocations, 1);
        let pending = store.server("s").await?;
        assert_eq!(pending.status, "revoking");
        assert!(store.server_key("s").await.is_err());
        assert!(store.update_server_status("s", "offline").await.is_err());
        let resume =
            |step| with_request_actor("a".into(), store.revoke_server(&pending, &[1], "key", step));
        resume(Revocation::Retry).await?;
        sqlx::query("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'failed'); END").execute(store.pool()).await?;
        assert!(matches!(
            resume(Revocation::Finish).await,
            Err(StoreError::Database(_))
        ));
        assert_eq!(store.server_rotation("s").await?.current, [1]);
        sqlx::query("DROP TRIGGER fail_audit")
            .execute(store.pool())
            .await?;
        resume(Revocation::Finish).await?;
        assert!(resume(Revocation::Finish).await.is_err());
        assert!(store.server_key("s").await.is_err());
        assert!(store.server_rotation("s").await.is_err());
        assert!(store.update_server_status("s", "ready").await.is_err());
        assert!(store.servers().await?.is_empty());
        assert_eq!(store.activity_counts().await?.servers, 0);
        assert_eq!(store.job("j").await?.runner_server_id.as_deref(), Some("s"));
        assert_eq!(sqlx::query_scalar::<_,String>("SELECT json_extract(event,'$.phase') FROM audit_log WHERE json_extract(event,'$.event')='server.revoke' ORDER BY rowid").fetch_all(store.pool()).await?,["revoking","retry","revoked"]);
        store.pool.close().await;
        std::fs::remove_file(path).unwrap();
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
        let revoke =
            |step| with_request_actor("a".into(), store.revoke_server(&row, &[1], "key", step));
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
        assert!(revoke(Revocation::Start { archives: 0 }).await.is_err());
        revoke(Revocation::Start { archives: 1 }).await?;
        assert!(store.create_deployment("d2", &input).await.is_err());
        assert!(store.update_deployment_state("d", "queued").await.is_err());
        revoke(Revocation::Finish).await?;
        assert_eq!(store.deployment("d").await?.state, "succeeded");
        assert_eq!(store.activity_counts().await?.release_archive_receipts, 1);
        store.pool.close().await;
        std::fs::remove_file(path).unwrap();
        Ok(())
    }
}
