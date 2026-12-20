// SPDX-License-Identifier: GPL-3.0-or-later
//! Controller assignments. A claim alone does not prove that a command ran.
use super::{admin_session, JobRecord, Store, StoreError};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct JobAttempts {
    pub job_id: String,
    pub run_id: String,
    pub state_version: i64,
    /// Total claims, including those made before assignment history was available.
    pub attempts: i64,
    /// Oldest first. Pre-upgrade claims can be missing from the beginning or entirely.
    pub items: Vec<JobAttempt>,
}

#[derive(Debug, PartialEq, Eq, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct JobAttempt {
    #[schema(minimum = 1)]
    pub attempt: i64,
    pub server_id: String,
    pub name: String,
    #[schema(pattern = "^(worker|trusted)$")]
    pub role: String,
    /// Unix seconds at claim time.
    pub claimed_at: i64,
    /// Unix seconds when the job left running; null while the attempt is active.
    #[schema(required = true)]
    pub ended_at: Option<i64>,
    #[schema(pattern = "^(running|succeeded|failed|cancelled|requeued)$")]
    pub state: String,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // Neither a job's last runner nor the current server name proves an earlier assignment.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS job_attempts (
            job_id TEXT NOT NULL REFERENCES jobs(id), attempt INTEGER NOT NULL CHECK(attempt>0),
            server_id TEXT NOT NULL, name TEXT NOT NULL, role TEXT NOT NULL CHECK(role IN ('worker','trusted')),
            claimed_at INTEGER NOT NULL, ended_at INTEGER,
            state TEXT NOT NULL CHECK(state IN ('running','succeeded','failed','cancelled','requeued')),
            CHECK((state='running') = (ended_at IS NULL)),
            PRIMARY KEY(job_id,attempt)
         ) WITHOUT ROWID;
         CREATE TRIGGER IF NOT EXISTS end_job_attempt AFTER UPDATE OF state ON jobs
         WHEN OLD.state='running' AND NEW.state<>'running' BEGIN
            UPDATE job_attempts SET ended_at=max(claimed_at,unixepoch()),
                state=CASE NEW.state WHEN 'queued' THEN 'requeued' ELSE NEW.state END
            WHERE job_id=OLD.id AND attempt=OLD.attempts AND state='running';
         END;
         CREATE TRIGGER IF NOT EXISTS job_attempts_guard BEFORE UPDATE ON job_attempts
         WHEN OLD.state<>'running' OR NEW.state='running'
            OR (OLD.job_id,OLD.attempt,OLD.server_id,OLD.name,OLD.role,OLD.claimed_at)
            IS NOT (NEW.job_id,NEW.attempt,NEW.server_id,NEW.name,NEW.role,NEW.claimed_at)
            OR EXISTS(SELECT 1 FROM jobs WHERE id=OLD.job_id AND state='running')
         BEGIN SELECT RAISE(ABORT,'immutable job attempt'); END;
         CREATE TRIGGER IF NOT EXISTS job_attempts_no_delete BEFORE DELETE ON job_attempts
         BEGIN SELECT RAISE(ABORT,'immutable job attempt'); END;
         CREATE TRIGGER IF NOT EXISTS job_attempts_no_replace BEFORE INSERT ON job_attempts
         WHEN EXISTS(SELECT 1 FROM job_attempts WHERE job_id=NEW.job_id AND attempt=NEW.attempt)
         BEGIN SELECT RAISE(ABORT,'immutable job attempt'); END;",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn record(
    tx: &mut Transaction<'_, Sqlite>,
    job: &JobRecord,
) -> Result<(), StoreError> {
    // The claim UPDATE refreshes heartbeat_at on every attempt. started_at is the
    // first start of the whole job and survives retries.
    let inserted = sqlx::query(
        "INSERT INTO job_attempts(job_id,attempt,server_id,name,role,claimed_at,state)
         SELECT j.id,j.attempts,s.id,s.name,s.role,unixepoch(j.heartbeat_at),'running'
         FROM jobs j JOIN servers s ON s.id=j.runner_server_id
         WHERE j.id=? AND j.attempts=? AND j.state='running' AND s.id=? AND s.role IN ('worker','trusted')",
    )
    .bind(&job.id)
    .bind(job.attempts)
    .bind(job.runner_server_id.as_deref())
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

impl Store {
    pub async fn job_attempts(&self, session: &str, id: &str) -> Result<JobAttempts, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        let (run_id, state_version, attempts) =
            sqlx::query_as("SELECT run_id,state_version,attempts FROM jobs WHERE id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        let items = sqlx::query_as(
            "SELECT attempt,server_id,name,role,claimed_at,ended_at,state
             FROM job_attempts WHERE job_id=? ORDER BY attempt",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(JobAttempts {
            job_id: id.to_owned(),
            run_id,
            state_version,
            attempts,
            items,
        })
    }
}
