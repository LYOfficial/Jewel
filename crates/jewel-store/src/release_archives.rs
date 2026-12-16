// SPDX-License-Identifier: GPL-3.0-or-later
//! Record the final tar identity before either transport can publish it. A Git
//! transfer digest identifies the bundle, not the file consumed by deploy.plan.
use super::{Store, StoreError};

pub(super) async fn migrate(pool: &sqlx::SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS release_archives (
         deployment_id TEXT PRIMARY KEY REFERENCES deployments(id),
         digest TEXT NOT NULL CHECK(length(digest)=64), receipt TEXT UNIQUE,
         executed INTEGER NOT NULL DEFAULT 0, touched INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS deployments_by_server ON deployments(server_id);
         CREATE TRIGGER IF NOT EXISTS release_archive_execution AFTER UPDATE OF phase ON run_releases
         WHEN NEW.phase='executing' BEGIN
            UPDATE release_archives SET executed=1 WHERE deployment_id=NEW.deployment_id;
         END;",
    ).execute(pool).await?;
    Ok(())
}

#[derive(Debug, sqlx::FromRow, PartialEq)]
pub struct ReleaseArchive {
    pub deployment_id: String,
    pub server_id: String,
    pub digest: String,
    pub receipt: String,
}

// Evaluate the whole reference graph in one snapshot. In particular, a newer
// attempt may not have reached the node, so retain *all* receipts for a shared
// digest until its last reference expires. Never prune transfer or base history.
const DUE: &str = "WITH targets AS (
    SELECT DISTINCT d.server_id FROM release_archives a JOIN deployments d ON a.deployment_id=d.id
    WHERE a.receipt IS NOT NULL AND (?2 IS NULL OR d.server_id=?2) AND (?3 IS NULL OR a.receipt=?3)
        AND EXISTS (SELECT 1 FROM servers WHERE id=d.server_id AND status NOT IN ('revoking','revoked'))
        AND unixepoch(d.updated_at)<=unixepoch()-?1*86400
), history AS (
    SELECT d.rowid AS seq,d.id,d.server_id,d.revision,d.rollback_revision,d.state,d.updated_at,
           t.repository_id,b.phase,r.state AS run_state,a.receipt,a.touched,a.executed,
           coalesce(a.digest,CASE b.transport WHEN 'relay' THEN x.digest
               WHEN 'git-build' THEN g.archive_digest END) AS digest
    FROM deployments d JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id
    LEFT JOIN run_releases b ON b.deployment_id=d.id
    LEFT JOIN release_archives a ON a.deployment_id=d.id
    LEFT JOIN release_transfers x ON x.deployment_id=d.id
    LEFT JOIN release_git_sources g ON g.deployment_id=d.id
    WHERE d.server_id IN targets
), ranked AS (
    SELECT server_id,repository_id,revision,
           row_number() OVER(PARTITION BY server_id,repository_id ORDER BY max(seq) DESC) AS pos
    FROM history WHERE state='succeeded' AND phase='finished'
    GROUP BY server_id,repository_id,revision
), heads AS (
    SELECT max(seq) AS seq FROM history WHERE state='succeeded' GROUP BY server_id,repository_id
    UNION SELECT max(seq) FROM history WHERE state='succeeded' AND phase='finished' GROUP BY server_id,repository_id
), pinned AS (
    SELECT server_id,revision,rollback_revision FROM history WHERE seq IN heads
      OR state IN ('queued','awaiting_approval','deploying','verifying') OR phase='inspection'
      OR (run_state='NeedsHuman' AND state='failed' AND coalesce(executed,1)=1)
      OR id IN (SELECT deployment_id FROM proxy_hosts)
), pins AS (
    SELECT server_id,revision FROM ranked WHERE pos<=2
    UNION SELECT server_id,revision FROM pinned
    UNION SELECT server_id,rollback_revision FROM pinned WHERE rollback_revision IS NOT NULL
), blocked AS (
    SELECT DISTINCT h.server_id,h.digest FROM history h LEFT JOIN pins p USING(server_id,revision)
    WHERE h.digest IS NOT NULL AND (p.revision IS NOT NULL OR h.phase IS NOT 'finished'
        OR h.state NOT IN ('succeeded','rolled_back','failed')
        OR coalesce(unixepoch(h.updated_at),unixepoch())>unixepoch()-?1*86400)
)
SELECT h.id deployment_id,h.server_id,h.digest,h.receipt FROM history h
WHERE ?1 BETWEEN 1 AND 3650 AND h.receipt IS NOT NULL AND (?3 IS NULL OR h.receipt=?3)
 AND NOT EXISTS(SELECT 1 FROM blocked b WHERE b.server_id=h.server_id AND b.digest=h.digest)
ORDER BY h.touched,h.seq LIMIT 16";

impl Store {
    pub async fn begin_release_archive(
        &self,
        id: &str,
        digest: &str,
    ) -> Result<String, StoreError> {
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(StoreError::InvalidValue("archive digest".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::release_allowed(&mut tx, id).await? {
            return Err(StoreError::Forbidden);
        }
        let receipt=sqlx::query_scalar("INSERT INTO release_archives(deployment_id,digest,receipt)
            SELECT d.id,?,? FROM deployments d JOIN run_releases b ON b.deployment_id=d.id
            WHERE d.id=? AND b.server_id=d.server_id AND b.run_id=d.run_id
              AND d.state='deploying' AND b.phase='transferring'
            ON CONFLICT(deployment_id) DO UPDATE SET touched=0 WHERE digest=excluded.digest AND receipt IS NOT NULL RETURNING receipt")
            .bind(digest).bind(uuid::Uuid::now_v7().simple().to_string()).bind(id)
            .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        tx.commit().await?;
        Ok(receipt)
    }

    pub async fn expired_release_archives(
        &self,
        days: u32,
    ) -> Result<Vec<ReleaseArchive>, StoreError> {
        Ok(sqlx::query_as(DUE)
            .bind(days)
            .bind(None::<&str>)
            .bind(None::<&str>)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn check_release_archive(
        &self,
        item: &ReleaseArchive,
        days: u32,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let found = sqlx::query_as::<_, ReleaseArchive>(DUE)
            .bind(days)
            .bind(&item.server_id)
            .bind(&item.receipt)
            .fetch_optional(&mut *tx)
            .await?;
        if found.as_ref() != Some(item) {
            return Ok(false);
        }
        sqlx::query("UPDATE release_archives SET touched=unixepoch() WHERE receipt=?")
            .bind(&item.receipt)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn retire_release_archive(
        &self,
        item: &ReleaseArchive,
        outcome: &str,
    ) -> Result<(), StoreError> {
        if !matches!(outcome, "removed" | "absent" | "superseded" | "unowned") {
            return Err(StoreError::Conflict);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Preserve execution evidence. Removing the row would turn a transfer-only
        // failure into an ambiguous legacy failure and pin other copies forever.
        if sqlx::query(
            "UPDATE release_archives SET receipt=NULL WHERE deployment_id=? AND digest=? AND receipt=?
             AND deployment_id IN (SELECT id FROM deployments WHERE server_id=?)",
        )
        .bind(&item.deployment_id)
        .bind(&item.digest)
        .bind(&item.receipt)
        .bind(&item.server_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            != 1
        {
            return Err(StoreError::Conflict);
        }
        let event = serde_json::json!({"event":"release.archive_retired","actor":"system","server_id":item.server_id,
            "deployment_id":item.deployment_id,"digest":item.digest,"outcome":outcome});
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(event.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
