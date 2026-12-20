// SPDX-License-Identifier: GPL-3.0-or-later
//! Expire a completed log in one visible step, then reclaim its rows in small writes.
use super::{Store, StoreError};
use sqlx::SqlitePool;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // Older writers omit this column. Neither the current claim nor a timestamp
    // can reliably attribute their output, including writes during a downgrade.
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('job_logs') WHERE name='attempt')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query(
            "ALTER TABLE job_logs ADD COLUMN attempt INTEGER CHECK(attempt IS NULL OR
                (typeof(attempt)='integer' AND attempt>0 AND stream<>'expired'))",
        )
        .execute(&mut *tx)
        .await?;
    }
    let installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='job_log_retention')",
    ).fetch_one(&mut *tx).await?;
    if !installed {
        // A retry clears the pending expiry, never the committed purge boundary.
        sqlx::raw_sql(
            "CREATE TABLE job_log_retention (
                job_id TEXT PRIMARY KEY REFERENCES jobs(id), finished_at TEXT, purge_before INTEGER
             );
             CREATE INDEX job_log_due ON job_log_retention(finished_at) WHERE finished_at IS NOT NULL;
             CREATE INDEX job_log_pending ON job_log_retention(job_id) WHERE purge_before IS NOT NULL;
             INSERT INTO job_log_retention(job_id,finished_at)
                SELECT id,finished_at FROM jobs WHERE finished_at IS NOT NULL
                AND state IN ('failed','cancelled','succeeded','skipped')
                AND EXISTS(SELECT 1 FROM job_logs WHERE job_id=jobs.id);
             CREATE TRIGGER schedule_log_expiry AFTER UPDATE OF finished_at ON jobs
             WHEN NEW.finished_at IS NOT OLD.finished_at BEGIN
                DELETE FROM job_log_retention WHERE job_id=NEW.id AND purge_before IS NULL;
                UPDATE job_log_retention SET finished_at=NULL WHERE job_id=NEW.id;
                INSERT INTO job_log_retention(job_id,finished_at)
                    SELECT NEW.id,NEW.finished_at WHERE NEW.finished_at IS NOT NULL
                    AND NEW.state IN ('failed','cancelled','succeeded','skipped')
                    AND (SELECT stream FROM job_logs WHERE job_id=NEW.id ORDER BY sequence DESC LIMIT 1)<>'expired'
                    ON CONFLICT(job_id) DO UPDATE SET finished_at=excluded.finished_at;
             END;",
        ).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

impl Store {
    /// Returns true when another short pass may be needed. Zero disables new
    /// expirations, but a committed deletion still finishes after reconfiguration.
    pub async fn maintain_job_logs(&self, days: u32) -> Result<bool, StoreError> {
        if days > 3650 {
            return Err(StoreError::InvalidValue("job log retention".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let due: Vec<String> = sqlx::query_scalar(
            "SELECT r.job_id FROM job_log_retention r JOIN jobs j ON j.id=r.job_id
             WHERE ?1>0 AND r.finished_at<=datetime('now','-'||?1||' days')
             AND j.finished_at=r.finished_at AND j.state IN ('failed','cancelled','succeeded','skipped')
             ORDER BY r.finished_at LIMIT 32",
        ).bind(days).fetch_all(&mut *tx).await?;
        for id in &due {
            // Reserve a NEW sequence so even a reader caught up to the last byte
            // sees the boundary. append_job_log only accepts real output streams.
            let marker: i64 = sqlx::query_scalar(
                "INSERT INTO job_logs(job_id,sequence,stream,content)
                 SELECT ?1,max(sequence)+1,'expired','' FROM job_logs WHERE job_id=?1 RETURNING sequence",
            ).bind(id).fetch_one(&mut *tx).await?;
            sqlx::query(
                "UPDATE job_log_retention SET finished_at=NULL,purge_before=? WHERE job_id=?",
            )
            .bind(marker)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            super::schedules::audit(
                &mut tx,
                serde_json::json!({
                    "kind":"job.logs_expired", "actor":"system", "job_id":id,
                    "retention_days":days, "before":marker
                }),
            )
            .await?;
        }

        // At most 16 one-MiB segments per transaction, regardless of backlog.
        let pending: Vec<(String,i64)> = sqlx::query_as(
            "SELECT job_id,purge_before FROM job_log_retention WHERE purge_before IS NOT NULL ORDER BY job_id LIMIT 16",
        ).fetch_all(&mut *tx).await?;
        let mut budget = 16_u64;
        let full_page = pending.len() == 16;
        for (id, marker) in pending {
            let deleted = sqlx::query(
                "DELETE FROM job_logs WHERE rowid IN (SELECT rowid FROM job_logs
                 WHERE job_id=? AND sequence<? ORDER BY sequence LIMIT ?)",
            )
            .bind(&id)
            .bind(marker)
            .bind(budget as i64)
            .execute(&mut *tx)
            .await?;
            budget -= deleted.rows_affected();
            if budget == 0 {
                break;
            }
            sqlx::query("DELETE FROM job_log_retention WHERE job_id=? AND finished_at IS NULL")
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE job_log_retention SET purge_before=NULL WHERE job_id=?")
                .bind(&id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(budget == 0 || full_page || due.len() == 32)
    }
}
