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
    /// Whether the worker and bound deployment target had different configured
    /// regions at claim time. Omitted when that comparison was unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = bool, required = false)]
    pub cross_region: Option<bool>,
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
         BEGIN SELECT RAISE(ABORT,'immutable job attempt'); END;
         CREATE TABLE IF NOT EXISTS job_attempt_regions (
            job_id TEXT NOT NULL, attempt INTEGER NOT NULL,
            cross_region INTEGER NOT NULL CHECK(cross_region IN (0,1)),
            PRIMARY KEY(job_id,attempt),
            FOREIGN KEY(job_id,attempt) REFERENCES job_attempts(job_id,attempt) DEFERRABLE INITIALLY DEFERRED
         ) WITHOUT ROWID;
         CREATE TRIGGER IF NOT EXISTS job_attempt_regions_guard BEFORE INSERT ON job_attempt_regions
         WHEN EXISTS(SELECT 1 FROM job_attempts WHERE job_id=NEW.job_id AND attempt=NEW.attempt)
           OR EXISTS(SELECT 1 FROM job_attempt_regions WHERE job_id=NEW.job_id AND attempt=NEW.attempt)
         BEGIN SELECT RAISE(ABORT,'immutable job attempt region'); END;
         CREATE TRIGGER IF NOT EXISTS job_attempt_regions_no_update BEFORE UPDATE ON job_attempt_regions
         BEGIN SELECT RAISE(ABORT,'immutable job attempt region'); END;
         CREATE TRIGGER IF NOT EXISTS job_attempt_regions_no_delete BEFORE DELETE ON job_attempt_regions
         BEGIN SELECT RAISE(ABORT,'immutable job attempt region'); END;",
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
    // Match job_dispatch_v10's SQLite comparison, but leave either blank region unknown.
    let cross_region: Option<bool> = sqlx::query_scalar(
        "SELECT trim(target.region)<>trim(s.region) COLLATE NOCASE
         FROM run_releases b JOIN servers target ON target.id=b.server_id
         JOIN servers s ON s.id=?
         WHERE b.run_id=? AND trim(target.region)<>'' AND trim(s.region)<>''",
    )
    .bind(job.runner_server_id.as_deref())
    .bind(&job.run_id)
    .fetch_optional(&mut **tx)
    .await?;
    // The deferred FK requires the assignment by commit. Inserting it last seals
    // even an absent comparison against later backfills, including legacy claims.
    if let Some(cross_region) = cross_region {
        let inserted = sqlx::query(
            "INSERT INTO job_attempt_regions(job_id,attempt,cross_region) VALUES(?,?,?)",
        )
        .bind(&job.id)
        .bind(job.attempts)
        .bind(cross_region)
        .execute(&mut **tx)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
    }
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
            "SELECT a.attempt,a.server_id,a.name,a.role,r.cross_region,a.claimed_at,a.ended_at,a.state
             FROM job_attempts a LEFT JOIN job_attempt_regions r USING(job_id,attempt)
             WHERE a.job_id=? ORDER BY a.attempt",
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
