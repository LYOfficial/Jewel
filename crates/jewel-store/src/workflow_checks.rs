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
    Ok(())
}

#[derive(Serialize)]
pub struct CheckSource {
    pub pr_id: String,
    pub source_oid: String,
    pub target_oid: String,
    pub path: String,
    pub batch: String,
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
    ) -> Result<(), StoreError> {
        if first.trust_level != "presubmit"
            || Store::pr_run(tx, &self.pr_id)
                .await?
                .is_none_or(|r| r.id != first.run_id)
        {
            return Err(StoreError::Forbidden);
        }
        let event = serde_json::json!({"event":"workflow.requested","actor":audit_actor(),"run_id":first.run_id,"check":self});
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
    ) -> Result<Vec<WorkflowCheck>, StoreError> {
        Ok(sqlx::query_as("SELECT c.job_id,j.run_id,c.path,c.instance,j.state,j.attempts,j.finished_at
            FROM workflow_checks c JOIN jobs j ON j.id=c.job_id WHERE c.pr_id=? AND c.source_oid=? AND c.target_oid=?
            AND (? IS NULL OR EXISTS(SELECT 1 FROM authorized_jobs a WHERE a.id=j.id AND a.delegated_by=?))
            ORDER BY c.path,c.rowid").bind(pr).bind(source).bind(target).bind(member).bind(member).fetch_all(&self.pool).await?)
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
