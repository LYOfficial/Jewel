// SPDX-License-Identifier: GPL-3.0-or-later
//! A retry can move a job to a different worker. Only a successful upload
//! receipt identifies a copy; neither the current runner nor the pool does.
use super::{
    audit_actor, job_control::Operator, ArtifactRecord, CreateArtifactInput, JobRecord,
    ReplayReader, Store, StoreError, WorkflowUsage,
};
use sqlx::SqlitePool;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS artifact_copies (
        digest TEXT NOT NULL REFERENCES artifacts(digest) ON DELETE CASCADE,
        server_id TEXT NOT NULL REFERENCES servers(id),
        receipt TEXT NOT NULL, touched INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(digest,server_id));
        CREATE TABLE IF NOT EXISTS artifact_sources (
        job_id TEXT NOT NULL REFERENCES jobs(id), digest TEXT NOT NULL, server_id TEXT NOT NULL,
        PRIMARY KEY(job_id,digest), FOREIGN KEY(digest,server_id)
        REFERENCES artifact_copies(digest,server_id) ON DELETE CASCADE);
        CREATE INDEX IF NOT EXISTS artifact_source_by_copy ON artifact_sources(digest,server_id);
        CREATE TABLE IF NOT EXISTS workflow_artifact_copies (
        job_id TEXT NOT NULL REFERENCES jobs(id), digest TEXT NOT NULL, server_id TEXT NOT NULL,
        PRIMARY KEY(job_id,digest,server_id), FOREIGN KEY(digest,server_id)
        REFERENCES artifact_copies(digest,server_id) ON DELETE CASCADE);
        CREATE INDEX IF NOT EXISTS workflow_artifact_by_copy ON workflow_artifact_copies(digest,server_id);
        CREATE TABLE IF NOT EXISTS artifact_uploads (
        receipt TEXT PRIMARY KEY, digest TEXT NOT NULL, server_id TEXT NOT NULL REFERENCES servers(id),
        job_id TEXT NOT NULL, job_version INTEGER NOT NULL, actor TEXT, admin INTEGER NOT NULL,
        due INTEGER NOT NULL DEFAULT (unixepoch()+86400), touched INTEGER NOT NULL DEFAULT 0, size_bytes INTEGER);
        CREATE INDEX IF NOT EXISTS artifact_upload_due ON artifact_uploads(due);
        CREATE INDEX IF NOT EXISTS artifact_upload_by_job ON artifact_uploads(job_id);
        CREATE INDEX IF NOT EXISTS artifact_expiry ON artifacts(retention_until,digest);
        CREATE INDEX IF NOT EXISTS artifact_by_digest ON job_artifacts(digest);",
    )
    .execute(&mut *tx)
    .await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('artifact_uploads') WHERE name='size_bytes')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query("ALTER TABLE artifact_uploads ADD COLUMN size_bytes INTEGER")
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Account for each physical copy once per graph, including overdue receipts
/// until cleanup confirms deletion. Pre-upgrade intents reserve the 4 GiB maximum.
/// Return usage before and including the new receipt, or current usage for both
/// totals when reading without a new receipt.
async fn workflow_artifact_totals(
    db: &mut sqlx::SqliteConnection,
    job: &str,
    receipt: Option<&str>,
) -> Result<(i64, i64), StoreError> {
    // Drive each lookup from the indexed graph members, even on a large history.
    Ok(sqlx::query_as(
        "WITH members AS MATERIALIZED (
            SELECT id,runner_server_id FROM jobs WHERE graph_id=(SELECT nullif(graph_id,'') FROM jobs WHERE id=?1)
            UNION ALL
            SELECT id,runner_server_id FROM jobs WHERE id=?1 AND nullif(graph_id,'') IS NULL
        ), claims(digest,server_id,bytes,is_new) AS (
            SELECT u.digest,u.server_id,coalesce(u.size_bytes,4294967296),u.receipt=?2
            FROM members j CROSS JOIN artifact_uploads u ON u.job_id=j.id
            UNION ALL
            SELECT c.digest,c.server_id,a.size,0
            FROM members j CROSS JOIN workflow_artifact_copies c ON c.job_id=j.id
            CROSS JOIN artifacts a ON a.digest=c.digest
            UNION ALL
            SELECT b.digest,coalesce(s.server_id,j.runner_server_id),a.size,0
            FROM members j CROSS JOIN job_artifacts b ON b.job_id=j.id
            CROSS JOIN artifacts a ON a.digest=b.digest
            LEFT JOIN artifact_sources s ON s.job_id=b.job_id AND s.digest=b.digest
        ), copies AS (
            SELECT max(CASE WHEN is_new THEN 0 ELSE bytes END) AS prior_bytes,max(bytes) AS reserved_bytes
            FROM claims GROUP BY digest,server_id
        )
        SELECT coalesce(sum(prior_bytes),0),coalesce(sum(reserved_bytes),0) FROM copies",
    )
    .bind(job)
    .bind(receipt)
    .fetch_one(db)
    .await?)
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ArtifactCleanup {
    pub digest: String,
    pub server_id: String,
    pub receipt: String,
    pub pending: bool,
}

/// Only the live request can publish a copy. On restart the persistent receipt
/// may be used for cleanup, but cannot reconstruct the caller's session.
pub struct ArtifactUpload {
    receipt: String,
    reader: ReplayReader,
}

impl ArtifactUpload {
    pub fn receipt(&self) -> &str {
        &self.receipt
    }
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ArtifactSource {
    pub server_id: String,
    pub size: i64,
    // A legacy copy has no receipt and uses the original artifact RPC.
    pub receipt: Option<String>,
}

impl Store {
    pub(super) async fn workflow_usage(
        &self,
        db: &mut sqlx::SqliteConnection,
        job: &str,
    ) -> Result<Option<WorkflowUsage>, StoreError> {
        // A legacy job without a graph has a per-job byte budget but no parallel limit.
        let running = if self.max_parallel_per_workflow > 0 {
            sqlx::query_scalar(
                "SELECT (SELECT count(*) FROM jobs j WHERE j.graph_id=target.graph_id AND j.state='running')
                 FROM jobs target WHERE target.id=? AND target.graph_id<>''",
            )
            .bind(job)
            .fetch_optional(&mut *db)
            .await?
        } else {
            None
        };
        let artifact_bytes = if self.workflow_artifact_bytes > 0 {
            let (_, reserved) = workflow_artifact_totals(db, job, None).await?;
            Some(reserved)
        } else {
            None
        };
        if running.is_none() && artifact_bytes.is_none() {
            return Ok(None);
        }
        let workspace_per_slot_bytes = running.and_then(|_| self.workspace_per_slot());
        Ok(Some(WorkflowUsage {
            running,
            parallel_limit: running.map(|_| i64::from(self.max_parallel_per_workflow)),
            artifact_bytes,
            artifact_limit_bytes: artifact_bytes.map(|_| self.workflow_artifact_bytes),
            workspace_limit_bytes: workspace_per_slot_bytes.map(|_| self.workflow_workspace_bytes),
            workspace_per_slot_bytes,
        }))
    }

    /// Commit before sending any bytes. A lost response conveys no download
    /// rights, no metadata and no extension of another job's retention.
    pub async fn begin_artifact_upload(
        &self,
        input: &CreateArtifactInput<'_>,
        job: &JobRecord,
        session: Option<&str>,
    ) -> Result<ArtifactUpload, StoreError> {
        input.validate()?;
        let worker = job
            .runner_server_id
            .as_deref()
            .ok_or(StoreError::Conflict)?;
        let reader = ReplayReader::capture(session)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let operator = reader.operator(&mut tx).await?;
        operator.check(&mut tx, &job.id).await?;
        let receipt = uuid::Uuid::now_v7().simple().to_string();
        let written = sqlx::query(
            "INSERT INTO artifact_uploads(receipt,digest,size_bytes,job_id,job_version,actor,admin,server_id)
             SELECT ?,?,?,j.id,j.state_version,?,?,s.id FROM servers s JOIN jobs j ON j.runner_server_id=s.id
             WHERE j.id=? AND j.state_version=? AND s.id=? AND s.role='worker' AND s.host_key_confirmed=1 AND s.status='ready'",
        )
        .bind(&receipt)
        .bind(input.digest.to_ascii_lowercase())
        .bind(input.size)
        .bind(session.map(|_| audit_actor()))
        .bind(matches!(operator, Operator::Admin))
        .bind(&job.id)
        .bind(job.state_version)
        .bind(worker)
        .execute(&mut *tx)
        .await?;
        if written.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        if self.workflow_artifact_bytes > 0 {
            let (before, after) =
                workflow_artifact_totals(&mut tx, &job.id, Some(&receipt)).await?;
            // A lowered limit must still allow another chunk of a reserved copy.
            if after > self.workflow_artifact_bytes && after > before {
                return Err(StoreError::WorkflowArtifactQuotaExceeded);
            }
        }
        tx.commit().await?;
        Ok(ArtifactUpload { receipt, reader })
    }

    pub async fn dismiss_artifact_upload(
        &self,
        digest: &str,
        worker: &str,
        receipt: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM artifact_uploads WHERE digest=? AND server_id=? AND receipt=?")
            .bind(digest.to_ascii_lowercase())
            .bind(worker)
            .bind(receipt)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A partial receipt records where to clean up, but cannot publish a download.
    pub async fn record_artifact_copy(
        &self,
        input: &CreateArtifactInput<'_>,
        job: &str,
        worker: &str,
        upload: &ArtifactUpload,
        completed_name: Option<&str>,
    ) -> Result<ArtifactRecord, StoreError> {
        input.validate()?;
        let receipt = upload.receipt();
        if let Some(name) = completed_name {
            Self::validate_artifact_name(name)?;
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let digest = input.digest.to_ascii_lowercase();
        let operator = upload.reader.operator(&mut tx).await?;
        operator.check(&mut tx, job).await?;
        let actor = (!matches!(operator, Operator::Automation)).then(audit_actor);
        let admin = matches!(operator, Operator::Admin);
        let permitted: bool = sqlx::query_scalar(
            "SELECT actor IS ? AND admin=? FROM artifact_uploads WHERE receipt=?",
        )
        .bind(actor)
        .bind(admin)
        .bind(receipt)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        if !permitted {
            return Err(StoreError::Forbidden);
        }
        if sqlx::query("DELETE FROM artifact_uploads WHERE digest=? AND server_id=? AND receipt=? AND job_id=? AND size_bytes=? AND due>unixepoch()
             AND EXISTS(SELECT 1 FROM jobs j WHERE j.id=artifact_uploads.job_id AND j.runner_server_id=artifact_uploads.server_id AND j.state_version=artifact_uploads.job_version)")
            .bind(&digest)
            .bind(worker)
            .bind(receipt)
            .bind(job)
            .bind(input.size)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            != 1
        {
            return Err(StoreError::Conflict);
        }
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
            SELECT ?,id,? FROM servers WHERE id=? AND role='worker' AND host_key_confirmed=1 AND status='ready'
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
        // Keep partial copies and any legacy source a retry may replace. Only
        // the download binding below follows the latest completed upload.
        sqlx::query(
            "INSERT INTO workflow_artifact_copies(job_id,digest,server_id)
             SELECT ?1,?2,?3 UNION ALL
             SELECT job_id,digest,server_id FROM artifact_sources
             WHERE job_id=?1 AND digest=?2 AND server_id<>?3
             ON CONFLICT DO NOTHING",
        )
        .bind(job)
        .bind(&digest)
        .bind(worker)
        .execute(&mut *tx)
        .await?;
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
        session: Option<&str>,
    ) -> Result<ArtifactSource, StoreError> {
        let mut tx = self.pool.begin().await?;
        let operator = Operator::resolve(&mut tx, session).await?;
        operator.check(&mut tx, job).await?;
        // A retry may have moved the job to an authorized worker while the
        // grant for the original source has since been revoked.
        let source = sqlx::query_as("SELECT coalesce(s.server_id,j.runner_server_id) server_id,m.size,c.receipt
            FROM job_artifacts a JOIN jobs j ON j.id=a.job_id
            JOIN artifacts m ON m.digest=a.digest
            LEFT JOIN artifact_sources s ON s.job_id=a.job_id AND s.digest=a.digest
            LEFT JOIN artifact_copies c ON c.server_id=s.server_id AND c.digest=s.digest
            JOIN servers w ON w.id=coalesce(s.server_id,j.runner_server_id)
            WHERE a.job_id=?1 AND a.digest=?2 AND w.role='worker' AND w.host_key_confirmed=1 AND w.status='ready'
            AND (s.server_id IS NULL OR c.receipt IS NOT NULL)
            AND (?3 IS NULL OR (j.delegated_by=?3 AND EXISTS(
                SELECT 1 FROM authorized_run_servers g WHERE g.user_id=?3 AND g.run_id=j.run_id
                AND g.can_use AND g.server_id=coalesce(s.server_id,j.runner_server_id)))) LIMIT 1")
            .bind(job).bind(digest).bind(operator.member()).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
        tx.commit().await?;
        Ok(source)
    }

    /// Rotate failed hosts behind other work and recheck expiry under the digest gate.
    pub async fn expired_copies(&self) -> Result<Vec<ArtifactCleanup>, StoreError> {
        Ok(sqlx::query_as("SELECT c.digest,c.server_id,c.receipt,c.pending FROM (
            SELECT c.digest,c.server_id,c.receipt,0 pending,c.touched,unixepoch(a.retention_until) due
            FROM artifact_copies c JOIN artifacts a USING(digest) WHERE a.retention_until<=CURRENT_TIMESTAMP
            UNION ALL
            SELECT u.digest,u.server_id,u.receipt,1,u.touched,u.due FROM artifact_uploads u
            WHERE u.due<=unixepoch() AND NOT EXISTS(SELECT 1 FROM artifacts a
                WHERE a.digest=u.digest AND a.retention_until>CURRENT_TIMESTAMP)
            ) c JOIN servers s ON s.id=c.server_id
            WHERE s.role='worker' AND s.host_key_confirmed=1 AND s.status='ready'
            ORDER BY c.touched,c.due,c.digest,c.server_id,c.receipt LIMIT 32")
            .fetch_all(&self.pool).await?)
    }

    pub async fn check_abandoned_upload(&self, item: &ArtifactCleanup) -> Result<bool, StoreError> {
        Ok(sqlx::query(
            "UPDATE artifact_uploads SET touched=unixepoch()
            WHERE digest=? AND server_id=? AND receipt=? AND due<=unixepoch()
            AND NOT EXISTS(SELECT 1 FROM artifacts a WHERE a.digest=artifact_uploads.digest
                AND a.retention_until>CURRENT_TIMESTAMP)",
        )
        .bind(&item.digest)
        .bind(&item.server_id)
        .bind(&item.receipt)
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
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
