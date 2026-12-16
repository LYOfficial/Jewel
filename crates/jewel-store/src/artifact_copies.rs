// SPDX-License-Identifier: GPL-3.0-or-later
//! A retry can move a job to a different worker. Only a successful upload
//! receipt identifies a copy; neither the current runner nor the pool does.
use super::{ArtifactRecord, CreateArtifactInput, Store, StoreError};
use sqlx::SqlitePool;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS artifact_copies (
        digest TEXT NOT NULL REFERENCES artifacts(digest) ON DELETE CASCADE,
        server_id TEXT NOT NULL REFERENCES servers(id),
        receipt TEXT NOT NULL, touched INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(digest,server_id));
        CREATE TABLE IF NOT EXISTS artifact_sources (
        job_id TEXT NOT NULL REFERENCES jobs(id), digest TEXT NOT NULL, server_id TEXT NOT NULL,
        PRIMARY KEY(job_id,digest), FOREIGN KEY(digest,server_id)
        REFERENCES artifact_copies(digest,server_id) ON DELETE CASCADE);
        CREATE INDEX IF NOT EXISTS artifact_expiry ON artifacts(retention_until,digest);
        CREATE INDEX IF NOT EXISTS artifact_by_digest ON job_artifacts(digest);",
    )
    .execute(pool)
    .await?;
    Ok(())
}

impl Store {
    /// A partial receipt records where to clean up, but cannot publish a download.
    pub async fn record_artifact_copy(
        &self,
        input: &CreateArtifactInput<'_>,
        job: &str,
        worker: &str,
        receipt: &str,
        completed_name: Option<&str>,
    ) -> Result<ArtifactRecord, StoreError> {
        input.validate()?;
        if receipt.len() != 32
            || receipt == "00000000000000000000000000000000"
            || !receipt
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(StoreError::InvalidValue("artifact receipt".into()));
        }
        if let Some(name) = completed_name {
            Self::validate_artifact_name(name)?;
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let digest = input.digest.to_ascii_lowercase();
        let record = sqlx::query_as(
            "INSERT INTO artifacts (digest, size, media_type, retention_until)
             VALUES (?, ?, ?, datetime('now', ?)) ON CONFLICT(digest) DO UPDATE SET
             retention_until = MAX(artifacts.retention_until, excluded.retention_until)
             WHERE artifacts.size = excluded.size
             RETURNING digest, size, media_type, retention_until, created_at",
        )
        .bind(&digest)
        .bind(input.size)
        .bind(input.media_type)
        .bind(format!("+{} days", input.retention_days))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::InvalidValue("artifact size mismatch".into()))?;
        if sqlx::query(
            "INSERT INTO artifact_copies(digest,server_id,receipt)
            SELECT ?,id,? FROM servers WHERE id=? AND role='worker' AND host_key_confirmed=1
            ON CONFLICT(digest,server_id) DO UPDATE SET touched=0,receipt=excluded.receipt",
        )
        .bind(&digest)
        .bind(receipt)
        .bind(worker)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            != 1
        {
            return Err(StoreError::Conflict);
        }
        if let Some(name) = completed_name {
            sqlx::query("INSERT INTO job_artifacts(job_id,digest,name) VALUES(?,?,?) ON CONFLICT DO NOTHING")
                .bind(job).bind(&digest).bind(name).execute(&mut *tx).await?;
            sqlx::query(
                "INSERT INTO artifact_sources(job_id,digest,server_id) VALUES(?,?,?)
                ON CONFLICT(job_id,digest) DO UPDATE SET server_id=excluded.server_id",
            )
            .bind(job)
            .bind(&digest)
            .bind(worker)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(record)
    }

    pub async fn artifact_source(
        &self,
        job: &str,
        digest: &str,
        member: Option<&str>,
    ) -> Result<(String, bool), StoreError> {
        // A retry may have moved the job to an authorized worker while the
        // grant for the original source has since been revoked.
        sqlx::query_as("SELECT coalesce(s.server_id,j.runner_server_id),s.server_id IS NOT NULL
            FROM job_artifacts a JOIN jobs j ON j.id=a.job_id
            LEFT JOIN artifact_sources s ON s.job_id=a.job_id AND s.digest=a.digest
            WHERE a.job_id=?1 AND a.digest=?2 AND coalesce(s.server_id,j.runner_server_id) IS NOT NULL
            AND (?3 IS NULL OR (j.delegated_by=?3 AND EXISTS(
                SELECT 1 FROM authorized_run_servers g WHERE g.user_id=?3 AND g.run_id=j.run_id
                AND g.can_use AND g.server_id=coalesce(s.server_id,j.runner_server_id)))) LIMIT 1")
            .bind(job).bind(digest).bind(member).fetch_optional(&self.pool).await?.ok_or(StoreError::NotFound)
    }

    /// Rotate failed hosts behind other work and recheck expiry under the digest gate.
    pub async fn expired_copies(&self) -> Result<Vec<(String, String, String)>, StoreError> {
        Ok(sqlx::query_as("SELECT c.digest,c.server_id,c.receipt FROM artifact_copies c JOIN artifacts a USING(digest)
            JOIN servers s ON s.id=c.server_id WHERE a.retention_until<=CURRENT_TIMESTAMP
            AND s.role='worker' AND s.host_key_confirmed=1 AND s.status='ready'
            ORDER BY c.touched,a.retention_until,c.digest,c.server_id LIMIT 32")
            .fetch_all(&self.pool).await?)
    }

    pub async fn check_expired_copy(
        &self,
        digest: &str,
        worker: &str,
        receipt: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE artifact_copies SET touched=unixepoch() WHERE digest=? AND server_id=? AND receipt=?
            AND EXISTS(SELECT 1 FROM artifacts WHERE digest=artifact_copies.digest AND retention_until<=CURRENT_TIMESTAMP)")
            .bind(digest).bind(worker).bind(receipt).execute(&self.pool).await?.rows_affected()==1)
    }

    pub async fn forget_expired_copy(
        &self,
        digest: &str,
        worker: &str,
        receipt: &str,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Retire exactly these bindings before the FK cascade removes their
        // provenance. A partial upload or another offline copy can outlive them.
        sqlx::query(
            "DELETE FROM job_artifacts WHERE digest=? AND job_id IN (
            SELECT job_id FROM artifact_sources WHERE digest=? AND server_id=?)",
        )
        .bind(digest)
        .bind(digest)
        .bind(worker)
        .execute(&mut *tx)
        .await?;
        if sqlx::query("DELETE FROM artifact_copies WHERE digest=? AND server_id=? AND receipt=?
            AND EXISTS(SELECT 1 FROM artifacts WHERE digest=artifact_copies.digest AND retention_until<=CURRENT_TIMESTAMP)")
            .bind(digest).bind(worker).bind(receipt).execute(&mut *tx).await?.rows_affected()!=1 {
            return Ok(false);
        }
        sqlx::query(
            "DELETE FROM artifacts WHERE digest=?1
            AND NOT EXISTS(SELECT 1 FROM artifact_copies WHERE digest=?1)
            AND NOT EXISTS(SELECT 1 FROM job_artifacts WHERE digest=?1)",
        )
        .bind(digest)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }
}
