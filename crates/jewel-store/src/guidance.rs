// SPDX-License-Identifier: GPL-3.0-or-later
//! A message belongs to one execution attempt and one model context. Its
//! text lives only in the Run event; audit entries and receipts refer to it.
use super::{ReplayReader, SqlitePool, Store, StoreError};
use serde_json::json;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS agent_guidance(
        run_id TEXT NOT NULL, attempt TEXT NOT NULL, role TEXT NOT NULL,
        actor TEXT NOT NULL, request_id TEXT NOT NULL, sequence INTEGER NOT NULL,
        acknowledged INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(run_id,attempt,actor,request_id), UNIQUE(run_id,sequence),
        FOREIGN KEY(run_id,sequence) REFERENCES run_events(run_id,sequence) ON DELETE CASCADE)",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE VIEW IF NOT EXISTS guidance_targets AS
        WITH roles(role) AS (VALUES('planner'),('coder'),('tester'))
        SELECT a.run_id,a.attempt,a.delegated_by,roles.role FROM agent_dispatch a
        JOIN runs r ON r.id=a.run_id JOIN tasks t ON t.id=r.task_id CROSS JOIN roles
        WHERE a.phase='running' AND r.state='Working' AND a.expires>CURRENT_TIMESTAMP
        AND a.worker IS NOT NULL AND a.attempt IS NOT NULL
        AND (t.mode='group' OR roles.role='coder')
        AND (a.delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers g
          WHERE g.run_id=a.run_id AND g.user_id=a.delegated_by AND g.server_id=a.worker AND g.can_use))
        AND NOT EXISTS(SELECT 1 FROM harness_metrics h WHERE h.run_id=a.run_id
          AND h.attempt=a.attempt AND h.role=roles.role)")
        .execute(pool).await?;
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS active_guidance_targets AS
        SELECT t.* FROM guidance_targets t WHERE NOT EXISTS(
          SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=t.run_id)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Guidance {
    pub attempt: String,
    #[schema(pattern = "^(planner|coder|tester)$")]
    pub role: String,
    /// Unique per actor and attempt. Retries must have the same role and text.
    pub request_id: String,
    /// 1–500 characters after trimming; no controls or secrets.
    pub text: String,
}

impl Store {
    #[cfg(test)]
    pub(super) async fn guidance_targets(
        &self,
        run: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        Self::guidance_targets_in(&mut *self.pool.acquire().await?, run).await
    }

    pub(super) async fn guidance_targets_in(
        db: &mut sqlx::SqliteConnection,
        run: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT attempt,role FROM active_guidance_targets WHERE run_id=? ORDER BY role",
        )
        .bind(run)
        .fetch_all(db)
        .await?)
    }

    pub async fn guide_agent(
        &self,
        run: &str,
        reader: &ReplayReader,
        guide: &Guidance,
    ) -> Result<i64, StoreError> {
        let actor = reader.actor();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        reader.controller(&mut tx, run).await?;
        let previous: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT g.sequence,g.role,e.message->>'$.data.text'
            FROM agent_guidance g JOIN run_events e USING(run_id,sequence)
            WHERE g.run_id=? AND g.attempt=? AND g.actor=? AND g.request_id=?",
        )
        .bind(run)
        .bind(&guide.attempt)
        .bind(actor)
        .bind(&guide.request_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((seq, role, text)) = previous {
            return if role == guide.role && text == guide.text {
                Ok(seq)
            } else {
                Err(StoreError::Conflict)
            };
        }
        let username = Self::username_in(&mut tx, actor).await?;
        let message = json!({"kind":"guidance.queued","attempt":guide.attempt,"author":username,
            "data":{"role":guide.role,"text":guide.text}});
        let sequence:i64=sqlx::query_scalar("INSERT INTO run_events(run_id,sequence,state,message)
            SELECT run_id,(SELECT coalesce(max(sequence),-1)+1 FROM run_events WHERE run_id=t.run_id),'Working',?
            FROM active_guidance_targets t WHERE run_id=? AND attempt=? AND role=?
            AND (SELECT count(*) FROM agent_guidance g WHERE g.run_id=t.run_id AND g.attempt=t.attempt)<8
            RETURNING sequence")
            .bind(message.to_string()).bind(run).bind(&guide.attempt).bind(&guide.role)
            .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        sqlx::query("INSERT INTO agent_guidance(run_id,attempt,role,actor,request_id,sequence) VALUES(?,?,?,?,?,?)")
            .bind(run).bind(&guide.attempt).bind(&guide.role).bind(actor).bind(&guide.request_id).bind(sequence).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(json!({"event":"guidance.queued","actor":actor,"run_id":run,"sequence":sequence,"attempt":guide.attempt,"role":guide.role}).to_string())
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(sequence)
    }

    // The native loop sends stateless model requests. Include earlier guidance
    // in each context, while recording the first successful response only once.
    pub async fn model_guidance(
        &self,
        run: &str,
        attempt: &str,
        role: &str,
    ) -> Result<Vec<(i64, String, bool)>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT g.sequence,e.message->>'$.data.text',g.acknowledged
            FROM agent_guidance g JOIN run_events e USING(run_id,sequence)
            JOIN active_guidance_targets t USING(run_id,attempt,role)
            WHERE g.run_id=? AND g.attempt=? AND g.role=? ORDER BY g.sequence",
        )
        .bind(run)
        .bind(attempt)
        .bind(role)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn acknowledge_guidance(
        &self,
        run: &str,
        attempt: &str,
        role: &str,
        through: i64,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut sequences:Vec<i64>=sqlx::query_scalar("UPDATE agent_guidance SET acknowledged=1
            WHERE run_id=?1 AND attempt=?2 AND role=?3 AND sequence<=?4 AND acknowledged=0
            AND EXISTS(SELECT 1 FROM active_guidance_targets WHERE run_id=?1 AND attempt=?2 AND role=?3) RETURNING sequence")
            .bind(run).bind(attempt).bind(role).bind(through).fetch_all(&mut *tx).await?;
        sequences.sort_unstable();
        for sequence in sequences {
            let message = json!({"kind":"guidance.responded","attempt":attempt,"data":{"role":role,"sequence":sequence}});
            sqlx::query(
                "INSERT INTO run_events(run_id,sequence,state,message)
                SELECT ?,coalesce(max(sequence),-1)+1,'Working',? FROM run_events WHERE run_id=?",
            )
            .bind(run)
            .bind(message.to_string())
            .bind(run)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
