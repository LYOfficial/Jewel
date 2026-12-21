// SPDX-License-Identifier: GPL-3.0-or-later
//! A history wait belongs to one repository, independent of the job's last progress message.
use super::*;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct ImportRateLimit {
    pub item_id: String,
    /// Earliest next history request, in Unix seconds (UTC).
    #[schema(minimum = 1)]
    pub retry_at: i64,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // State changes also come from the generic item/job setters. Revoking a
    // transferred OAuth grant invalidates the queue by setting its deadline to 0.
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS import_rate_limits (
            item_id TEXT PRIMARY KEY NOT NULL REFERENCES import_items(id) ON DELETE CASCADE,
            retry_at INTEGER NOT NULL CHECK(typeof(retry_at)='integer' AND retry_at>0));
         CREATE TRIGGER IF NOT EXISTS import_rate_item_finished AFTER UPDATE OF state ON import_items
         WHEN NEW.state NOT IN ('queued','running') BEGIN
            DELETE FROM import_rate_limits WHERE item_id=NEW.id;
         END;
         CREATE TRIGGER IF NOT EXISTS import_rate_job_finished AFTER UPDATE OF state ON import_jobs
         WHEN NEW.state IN ('succeeded','failed','cancelled') BEGIN
            DELETE FROM import_rate_limits WHERE item_id IN (SELECT id FROM import_items WHERE job_id=NEW.id);
         END;
         CREATE TRIGGER IF NOT EXISTS import_rate_queue_removed AFTER DELETE ON import_queue BEGIN
            DELETE FROM import_rate_limits WHERE item_id IN (SELECT id FROM import_items WHERE job_id=OLD.job_id);
         END;
         CREATE TRIGGER IF NOT EXISTS import_rate_queue_revoked AFTER UPDATE OF deadline ON import_queue
         WHEN NEW.deadline<=unixepoch() BEGIN
            DELETE FROM import_rate_limits WHERE item_id IN (SELECT id FROM import_items WHERE job_id=NEW.job_id);
         END;",
    )
    .execute(pool)
    .await?;
    Ok(())
}

const WAIT: &str = ": 等待限流恢复，预计 ";

// Only called for the authenticated owner's jobs, in the same read snapshot.
pub(super) async fn attach(
    conn: &mut SqliteConnection,
    job: &mut ImportJobRecord,
) -> Result<(), StoreError> {
    let rows: Vec<(String, i64, String)> = if job.state == "running" {
        sqlx::query_as(
            "SELECT r.item_id,r.retry_at,i.target_owner || '/' || i.target_name
             FROM import_items i JOIN import_rate_limits r ON r.item_id=i.id
             JOIN import_queue q ON q.job_id=i.job_id
             WHERE i.job_id=? AND i.state='running' AND q.deadline>unixepoch()
               AND r.retry_at>unixepoch() ORDER BY i.rowid",
        )
        .bind(&job.id)
        .fetch_all(conn)
        .await?
    } else {
        Vec::new()
    };
    // Don't let the legacy cursor advertise an expired wait while another
    // repository is still waiting. Ordinary progress messages are independent.
    if job
        .cursor
        .as_deref()
        .and_then(|s| s.split_once(WAIT))
        .is_some_and(|(target, _)| !rows.iter().any(|(_, _, path)| path == target))
    {
        job.cursor = None;
    }
    job.rate_limits = rows
        .into_iter()
        .map(|(item_id, retry_at, _)| ImportRateLimit { item_id, retry_at })
        .collect();
    Ok(())
}

impl Store {
    pub async fn defer_import_history(
        &self,
        item: &ImportItemRecord,
        delay: u64,
    ) -> Result<i64, StoreError> {
        if !(1..=86_400).contains(&delay) {
            return Err(StoreError::InvalidValue("import history delay".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // unixepoch() truncates fractional seconds. Round up without moving
        // the job deadline, and never let a second response shorten a wait.
        let retry_at = sqlx::query_scalar(
            "INSERT INTO import_rate_limits(item_id,retry_at)
             SELECT i.id,unixepoch()+?+1 FROM import_items i
             JOIN import_jobs j ON j.id=i.job_id JOIN import_queue q ON q.job_id=j.id
             WHERE i.id=? AND j.id=? AND i.state='running' AND j.state='running'
               AND i.target_owner=? AND i.target_name=? AND i.source_url=? AND q.deadline>unixepoch()
             ON CONFLICT(item_id) DO UPDATE SET retry_at=max(retry_at,excluded.retry_at)
             RETURNING retry_at",
        )
        .bind(delay as i64)
        .bind(&item.id)
        .bind(&item.job_id)
        .bind(&item.target_owner)
        .bind(&item.target_name)
        .bind(&item.source_url)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        sqlx::query(
            "UPDATE import_jobs SET cursor=?,updated_at=CURRENT_TIMESTAMP WHERE id=? RETURNING id",
        )
        .bind(format!(
            "{}/{}{WAIT}{delay} 秒",
            item.target_owner, item.target_name
        ))
        .bind(&item.job_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        tx.commit().await?;
        Ok(retry_at)
    }

    pub async fn import_history_retry_at(
        &self,
        item: &ImportItemRecord,
    ) -> Result<Option<i64>, StoreError> {
        // Distinguish an active item without a pending wait (NULL) from a
        // cancelled, expired or mismatched item (no row).
        sqlx::query_scalar(
            "SELECT r.retry_at FROM import_items i
             JOIN import_jobs j ON j.id=i.job_id JOIN import_queue q ON q.job_id=j.id
             LEFT JOIN import_rate_limits r ON r.item_id=i.id AND r.retry_at>unixepoch()
             WHERE i.id=? AND j.id=? AND i.state IN ('queued','running')
               AND j.state IN ('queued','running') AND q.deadline>unixepoch()",
        )
        .bind(&item.id)
        .bind(&item.job_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::Conflict)
    }
}
