// SPDX-License-Identifier: GPL-3.0-or-later
//! A PR check is evidence for a particular pair of commits, never a merge gate.
use super::{audit_actor, CreateJobInput, Store, StoreError};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS workflow_checks (
        job_id TEXT PRIMARY KEY REFERENCES jobs(id), pr_id TEXT NOT NULL REFERENCES pull_requests(id),
        source_oid TEXT NOT NULL, target_oid TEXT NOT NULL, path TEXT NOT NULL, instance TEXT NOT NULL,
        UNIQUE(pr_id, source_oid, target_oid, path, instance))").execute(pool).await?;
    // Only explicit dispatches subscribe. In particular, migrations do not
    // synthesize events from existing PRs, imports or historical Run events.
    sqlx::query("CREATE TABLE IF NOT EXISTS check_subscriptions (
        run_id TEXT PRIMARY KEY REFERENCES agent_dispatch(run_id), actor TEXT NOT NULL REFERENCES users(id))")
        .execute(pool).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS pending_checks (
        attempt TEXT PRIMARY KEY, run_id TEXT UNIQUE NOT NULL REFERENCES check_subscriptions(run_id),
        pr_id TEXT NOT NULL REFERENCES pull_requests(id), source_oid TEXT NOT NULL, target_oid TEXT NOT NULL,
        failures INTEGER NOT NULL DEFAULT 0, due TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)")
        .execute(pool).await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS pending_checks_due ON pending_checks(due)")
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(Debug, sqlx::FromRow)]
pub struct PendingCheck {
    pub attempt: String,
    pub run_id: String,
    pub pr_id: String,
    pub source_oid: String,
    pub target_oid: String,
    pub actor: String,
    pub delegated_by: Option<String>,
    pub failures: i64,
}

#[derive(Serialize)]
pub struct CheckSource {
    pub pr_id: String,
    pub source_oid: String,
    pub target_oid: String,
    pub path: String,
    pub batch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct WorkflowCheck {
    pub job_id: String,
    pub run_id: String,
    pub path: String,
    pub instance: String,
    pub state: String,
    pub attempts: i64,
    pub finished_at: Option<String>,
}

impl CheckSource {
    pub(super) async fn validate(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        first: &CreateJobInput<'_>,
        delegated_by: Option<&str>,
    ) -> Result<(), StoreError> {
        if first.trust_level != "presubmit"
            || Store::pr_run(tx, &self.pr_id)
                .await?
                .is_none_or(|r| r.id != first.run_id)
        {
            return Err(StoreError::Forbidden);
        }
        let actor = audit_actor();
        if let Some(attempt) = &self.publication {
            // A rework can supersede an event while the server reads Git. Never
            // accept a stale batch or let a member's dispatch become privileged.
            let current: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pending_checks e
                JOIN check_subscriptions s USING(run_id) JOIN agent_dispatch a USING(run_id)
                JOIN users u ON u.id=s.actor JOIN runs r ON r.id=e.run_id
                WHERE e.attempt=? AND e.run_id=? AND e.pr_id=? AND a.pr_id=e.pr_id
                AND e.source_oid=? AND e.target_oid=? AND s.actor=? AND a.delegated_by IS ?
                AND (a.delegated_by=s.actor OR (a.delegated_by IS NULL AND u.is_superadmin))
                AND r.state IN ('Reviewing','Approved') AND a.phase='review')",
            )
            .bind(attempt)
            .bind(first.run_id)
            .bind(&self.pr_id)
            .bind(&self.source_oid)
            .bind(&self.target_oid)
            .bind(&actor)
            .bind(delegated_by)
            .fetch_one(&mut **tx)
            .await?;
            if !current {
                return Err(StoreError::Forbidden);
            }
        }
        // Deduplicate by definition even when a newer parser expands a matrix
        // to a completely different set of instance names after a restart.
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM workflow_checks WHERE
            pr_id=? AND source_oid=? AND target_oid=? AND path=?)",
        )
        .bind(&self.pr_id)
        .bind(&self.source_oid)
        .bind(&self.target_oid)
        .bind(&self.path)
        .fetch_one(&mut **tx)
        .await?
        {
            return Err(StoreError::Conflict);
        }
        let event = serde_json::json!({"event":"workflow.requested","actor":actor,"run_id":first.run_id,"check":self});
        let inserted=sqlx::query("INSERT INTO audit_log(event) SELECT ? FROM forge_pulls WHERE id=? AND state='open' AND imported_at IS NULL")
            .bind(event.to_string()).bind(&self.pr_id).execute(&mut **tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    pub(super) async fn attach(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        key: &str,
    ) -> Result<(), StoreError> {
        let instance = key
            .strip_prefix(&self.batch)
            .and_then(|k| k.strip_prefix(':'))
            .ok_or_else(|| StoreError::InvalidValue("workflow batch".into()))?;
        let inserted=sqlx::query("INSERT INTO workflow_checks(job_id,pr_id,source_oid,target_oid,path,instance) VALUES(?,?,?,?,?,?) ON CONFLICT DO NOTHING")
            .bind(id).bind(&self.pr_id).bind(&self.source_oid).bind(&self.target_oid).bind(&self.path).bind(instance).execute(&mut **tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }
}

impl Store {
    pub async fn pending_checks(&self) -> Result<Vec<PendingCheck>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT e.*,s.actor,a.delegated_by FROM pending_checks e
            JOIN check_subscriptions s USING(run_id) JOIN agent_dispatch a USING(run_id)
            WHERE e.due<=CURRENT_TIMESTAMP ORDER BY e.due,e.rowid LIMIT 8",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// A receipt only consumes the attempt it observed. An interrupted sweep
    /// may revisit a committed graph; the definition key makes that harmless.
    pub async fn finish_check_event(
        &self,
        event: &PendingCheck,
        outcome: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if outcome == "unavailable"
            && sqlx::query(
                "UPDATE pending_checks SET failures=failures+1,
            due=datetime('now','+'||(1 << failures)||' seconds') WHERE attempt=? AND failures=? AND failures<5",
            )
            .bind(&event.attempt)
            .bind(event.failures)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1
        {
            tx.commit().await?;
            return Ok(());
        }
        if sqlx::query("DELETE FROM pending_checks WHERE attempt=? AND failures=?")
            .bind(&event.attempt)
            .bind(event.failures)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1
        {
            let receipt = serde_json::json!({"event":"workflow.discovery","actor":event.actor,
                "run_id":event.run_id,"pr_id":event.pr_id,"publication":event.attempt,
                "source_oid":event.source_oid,"target_oid":event.target_oid,"outcome":outcome});
            sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
                .bind(receipt.to_string())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Advisory only. Enqueue repeats both checks under its write lock.
    pub async fn workflow_check_access(
        &self,
        pr: &str,
        member: Option<&str>,
    ) -> Result<&'static str, StoreError> {
        let mut tx = self.pool.begin().await?;
        let Some(run) = Self::pr_run(&mut tx, pr).await? else {
            return Ok("unlinked");
        };
        if let Some(user) = member {
            match super::server_access::check_run_server(&mut tx, &run.id, user, None, false).await
            {
                Err(StoreError::Forbidden) => return Ok("forbidden"),
                result => result?,
            }
        }
        Ok("available")
    }

    pub async fn workflow_checks(
        &self,
        pr: &str,
        source: &str,
        target: &str,
        member: Option<&str>,
    ) -> Result<(Vec<WorkflowCheck>, bool), StoreError> {
        // Read both sides of the handoff from one snapshot. A poll must not
        // see the old empty job list and then miss the just-consumed event.
        let mut tx = self.pool.begin().await?;
        let pending = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_checks e
            JOIN agent_dispatch a USING(run_id) WHERE e.pr_id=? AND e.source_oid=? AND e.target_oid=?
            AND (? IS NULL OR (a.delegated_by=? AND EXISTS(SELECT 1 FROM authorized_run_servers g
                WHERE g.run_id=e.run_id AND g.user_id=a.delegated_by AND g.can_use))))")
            .bind(pr).bind(source).bind(target).bind(member).bind(member).fetch_one(&mut *tx).await?;
        let checks = sqlx::query_as("SELECT c.job_id,j.run_id,c.path,c.instance,j.state,j.attempts,j.finished_at
            FROM workflow_checks c JOIN jobs j ON j.id=c.job_id WHERE c.pr_id=? AND c.source_oid=? AND c.target_oid=?
            AND (? IS NULL OR EXISTS(SELECT 1 FROM authorized_jobs a WHERE a.id=j.id AND a.delegated_by=?))
            ORDER BY c.path,c.rowid").bind(pr).bind(source).bind(target).bind(member).bind(member).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok((checks, pending))
    }

    pub async fn is_workflow_check(&self, job: &str) -> Result<bool, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_checks WHERE job_id=?)")
                .bind(job)
                .fetch_one(&self.pool)
                .await?,
        )
    }
}
