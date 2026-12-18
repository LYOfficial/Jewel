// SPDX-License-Identifier: GPL-3.0-or-later
//! One durable read-only review per Agent publication. The reviewer may request
//! rework but never supplies a human signature.
use super::{Store, StoreError};
use jewel_core::RunState;
use serde_json::json;
use sqlx::SqlitePool;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS agent_reviews (
        id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id),
        pr_id TEXT NOT NULL REFERENCES pull_requests(id), model_id TEXT NOT NULL REFERENCES model_profiles(id),
        source_oid TEXT NOT NULL, checkpoint TEXT NOT NULL, target_oid TEXT,
        phase TEXT NOT NULL DEFAULT 'pending', attempt TEXT UNIQUE, expires TEXT)").execute(pool).await?;
    sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS active_agent_review ON agent_reviews(run_id) WHERE phase IN ('pending','running')").execute(pool).await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS agent_reviews_pr ON agent_reviews(pr_id)")
        .execute(pool)
        .await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS invalidate_reviewer AFTER UPDATE OF state ON runs
        WHEN OLD.state='Reviewing' AND NEW.state!='Reviewing' BEGIN
        UPDATE agent_reviews SET phase=CASE WHEN NEW.state='Paused' THEN 'pending' ELSE 'obsolete' END,
        attempt=NULL,expires=NULL WHERE run_id=NEW.id AND phase IN ('pending','running'); END").execute(pool).await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct ReviewClaim {
    pub id: String,
    pub run_id: String,
    pub pr_id: String,
    pub model_id: String,
    pub source_oid: String,
    pub checkpoint: String,
    pub attempt: String,
}

impl Store {
    // Never use unrelated Run history as test evidence. In particular the same
    // Run can host timers, manual workflows, and checks for earlier revisions.
    pub async fn review_check_counts(
        &self,
        claim: &ReviewClaim,
        target: &str,
    ) -> Result<std::collections::BTreeMap<String, i64>, StoreError> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT j.state,count(*) FROM workflow_checks c JOIN jobs j ON j.id=c.job_id
             WHERE c.pr_id=? AND c.source_oid=? AND c.target_oid=? AND j.run_id=?
             AND j.trust_level='presubmit' GROUP BY j.state",
        )
        .bind(&claim.pr_id)
        .bind(&claim.source_oid)
        .bind(target)
        .bind(&claim.run_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    // Called under the merge transaction. A new base invalidates the previous
    // verdict, even if the source still points to the published checkpoint.
    pub(super) async fn review_ready(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        run: &super::RunRecord,
        pr: &str,
        source: &str,
        target: &str,
    ) -> Result<bool, StoreError> {
        let required:bool=sqlx::query_scalar("SELECT t.merge_policy='agent_plus_human' OR EXISTS(
            SELECT 1 FROM run_models m JOIN agent_dispatch a ON a.run_id=m.run_id WHERE m.run_id=? AND m.role='reviewer') FROM tasks t WHERE t.id=?")
            .bind(&run.id).bind(&run.task_id).fetch_one(&mut **tx).await?;
        if !required {
            return Ok(true);
        }
        let latest:Option<(String,String,Option<String>)>=sqlx::query_as("SELECT phase,source_oid,target_oid FROM agent_reviews WHERE pr_id=? AND run_id=? ORDER BY rowid DESC LIMIT 1")
            .bind(pr).bind(&run.id).fetch_optional(&mut **tx).await?;
        let Some((phase, revision, base)) = latest else {
            return Ok(false);
        };
        if run.state != "Reviewing" || revision != source || phase != "approve" {
            return Ok(false);
        }
        if base.as_deref() == Some(target) {
            return Ok(true);
        }
        sqlx::query("INSERT INTO agent_reviews(id,run_id,pr_id,model_id,source_oid,checkpoint)
            SELECT ?,run_id,pr_id,model_id,source_oid,checkpoint FROM agent_reviews WHERE pr_id=? AND run_id=? ORDER BY rowid DESC LIMIT 1")
            .bind(uuid::Uuid::now_v7().to_string()).bind(pr).bind(&run.id).execute(&mut **tx).await?;
        Ok(false)
    }

    pub async fn claim_review(&self) -> Result<Option<ReviewClaim>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let expired: Vec<String> = sqlx::query_scalar(
            "SELECT a.run_id FROM agent_reviews a JOIN runs r ON r.id=a.run_id
             WHERE a.phase='running' AND a.expires<=CURRENT_TIMESTAMP AND r.state='Reviewing'",
        )
        .fetch_all(&mut *tx)
        .await?;
        for run in expired {
            Self::transition_in(&mut tx, &run, RunState::NeedsHuman, "review lease expired")
                .await?;
        }
        let claim:Option<ReviewClaim>=sqlx::query_as("UPDATE agent_reviews SET phase='running',attempt=?,expires=datetime('now','+180 seconds')
            WHERE id=(SELECT a.id FROM agent_reviews a JOIN runs r ON r.id=a.run_id JOIN pull_requests p ON p.id=a.pr_id
            WHERE a.phase='pending' AND r.state='Reviewing' AND p.state='open'
            AND (SELECT count(*) FROM agent_reviews WHERE phase='running' AND expires>CURRENT_TIMESTAMP)<8 ORDER BY a.rowid LIMIT 1)
            RETURNING id,run_id,pr_id,model_id,source_oid,checkpoint,attempt")
            .bind(uuid::Uuid::now_v7().to_string()).fetch_optional(&mut *tx).await?;
        if let Some(c) = &claim {
            let message = json!({"kind":"review.started","source_oid":c.source_oid,"model_id":c.model_id,"pull_request_id":c.pr_id});
            sqlx::query("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,coalesce(max(sequence),-1)+1,'Reviewing',? FROM run_events WHERE run_id=?")
                .bind(&c.run_id).bind(message.to_string()).bind(&c.run_id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(claim)
    }

    pub async fn finish_review(
        &self,
        c: &ReviewClaim,
        target: &str,
        report: &serde_json::Value,
        verify: impl FnOnce() -> bool,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let decision = report["verdict"]
            .as_str()
            .ok_or_else(|| StoreError::InvalidValue("review verdict".into()))?;
        if !matches!(decision, "approve" | "request_changes" | "escalate") || target.is_empty() {
            return Err(StoreError::InvalidValue("review verdict".into()));
        }
        let updated=sqlx::query("UPDATE agent_reviews SET phase=?,target_oid=?,expires=NULL WHERE id=? AND attempt=? AND phase='running' AND expires>CURRENT_TIMESTAMP
            AND run_id=? AND pr_id=? AND source_oid=? AND model_id=? AND checkpoint=?
            AND EXISTS(SELECT 1 FROM runs r JOIN agent_dispatch a ON r.id=a.run_id JOIN pull_requests p ON p.id=a.pr_id WHERE r.id=agent_reviews.run_id AND r.state='Reviewing' AND a.pr_id=agent_reviews.pr_id AND p.state='open')")
            .bind(decision).bind(target).bind(&c.id).bind(&c.attempt).bind(&c.run_id).bind(&c.pr_id).bind(&c.source_oid).bind(&c.model_id).bind(&c.checkpoint).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 || !verify() {
            return Err(StoreError::Conflict);
        }
        // Brackets are reserved: validate_name never allows a human account to use this handle.
        sqlx::query("INSERT OR IGNORE INTO users(id,username,display_name,kind) VALUES ('system:reviewer','jewel[reviewer]','Jewel Reviewer','agent')").execute(&mut *tx).await?;
        sqlx::query("INSERT INTO reviews(id,pull_request_id,reviewer,decision,body) VALUES (?,?,'jewel[reviewer]',?,?)")
            .bind(&c.id).bind(&c.pr_id).bind(decision).bind(report.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO review_revisions(review_id,reviewer_id,source_oid,target_oid) VALUES (?,'system:reviewer',?,?)")
            .bind(&c.id).bind(&c.source_oid).bind(target).execute(&mut *tx).await?;
        let event=json!({"kind":"review.completed","review_id":c.id,"run_id":c.run_id,"pull_request_id":c.pr_id,"model_id":c.model_id,"source_oid":c.source_oid,"target_oid":target,"verdict":decision}).to_string();
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(&event)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,coalesce(max(sequence),-1)+1,'Reviewing',? FROM run_events WHERE run_id=?")
            .bind(&c.run_id).bind(&event).bind(&c.run_id).execute(&mut *tx).await?;
        if decision != "approve" {
            let next = if decision == "request_changes" {
                RunState::Rework
            } else {
                RunState::NeedsHuman
            };
            let reason = json!({"kind":"review.action","review_id":c.id,"decision":decision});
            Self::transition_in(&mut tx, &c.run_id, next, &reason.to_string()).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn fail_review(&self, c: &ReviewClaim) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_reviews WHERE id=? AND attempt=? AND phase='running')")
            .bind(&c.id).bind(&c.attempt).fetch_one(&mut *tx).await?;
        if active {
            Self::transition_in(
                &mut tx,
                &c.run_id,
                RunState::NeedsHuman,
                "invalid, unavailable or stale review; inspect PR",
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
