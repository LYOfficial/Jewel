// SPDX-License-Identifier: GPL-3.0-or-later
//! A dispatch reserves its peak worker slots until its SSH session is closed. Never replay
//! a lost publish: an expired executor needs reconciliation by a human.
use super::{Store, StoreError};
use jewel_core::RunState;
use serde_json::json;
use sqlx::SqlitePool;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS edit_snapshots (
        run_id TEXT NOT NULL, sequence INTEGER NOT NULL, snapshot TEXT NOT NULL,
        PRIMARY KEY(run_id,sequence), FOREIGN KEY(run_id,sequence) REFERENCES run_events(run_id,sequence) ON DELETE CASCADE)")
        .execute(pool).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS child_diffs (
        run_id TEXT NOT NULL, sequence INTEGER NOT NULL, diff TEXT NOT NULL,
        PRIMARY KEY(run_id,sequence), FOREIGN KEY(run_id,sequence) REFERENCES run_events(run_id,sequence) ON DELETE CASCADE)")
        .execute(pool).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS agent_dispatch (
        run_id TEXT PRIMARY KEY REFERENCES runs(id), phase TEXT NOT NULL,
        worker TEXT REFERENCES servers(id), attempt TEXT UNIQUE, expires TEXT,
        pr_id TEXT REFERENCES pull_requests(id), queued_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)")
        .execute(pool).await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS dispatch_by_pr ON agent_dispatch(pr_id) WHERE pr_id IS NOT NULL")
        .execute(pool).await?;
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS agent_slots AS
        SELECT a.worker, a.run_id, CASE t.mode WHEN 'group' THEN 2 ELSE 1 END AS slots
        FROM agent_dispatch a JOIN runs r ON r.id=a.run_id JOIN tasks t ON t.id=r.task_id
        WHERE a.worker IS NOT NULL",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TRIGGER IF NOT EXISTS stop_agent AFTER UPDATE OF state ON runs
        WHEN NEW.state IN ('Cancelled','NeedsHuman') BEGIN
        UPDATE agent_dispatch SET phase='stopped' WHERE run_id=NEW.id; END",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS pause_agent AFTER UPDATE OF state ON runs
        WHEN NEW.state='Paused' BEGIN
        UPDATE agent_dispatch SET phase=CASE phase WHEN 'review' THEN 'paused_review' ELSE 'paused' END
        WHERE run_id=NEW.id AND phase IN ('queued','running','review'); END").execute(pool).await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS requeue_agent AFTER UPDATE OF state ON runs
        WHEN NEW.state='Rework' AND OLD.state='Reviewing' BEGIN
        UPDATE agent_dispatch SET phase='queued',queued_at=CURRENT_TIMESTAMP WHERE run_id=NEW.id AND phase='review'; END").execute(pool).await?;
    Ok(())
}

#[derive(Debug, sqlx::FromRow)]
pub struct AgentClaim {
    pub run_id: String,
    pub worker: String,
    pub attempt: String,
    pub pr_id: Option<String>,
}

impl Store {
    /// Only trust the dispatch binding and the two events written together by
    /// publish_agent. A branch name or a user-supplied PR body is not evidence.
    pub async fn pull_publication(
        &self,
        pr: &str,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        let pair: Option<(String, String, String)> = sqlx::query_as(
            "SELECT d.run_id,e.message,c.message FROM agent_dispatch d
             JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id
             JOIN pull_requests p ON p.id=d.pr_id AND p.repository_id=t.repository_id
                AND p.source_branch='agent/'||d.run_id
             JOIN run_events e ON e.run_id=d.run_id AND e.state='PrCreated'
             JOIN run_events c ON c.run_id=e.run_id AND c.sequence=e.sequence-1
             WHERE d.pr_id=? ORDER BY e.sequence DESC LIMIT 1",
        )
        .bind(pr)
        .fetch_optional(&self.pool)
        .await?;
        let Some((run, published, checkpoint)) = pair else {
            return Ok(None);
        };
        let (Ok(event), Ok(snapshot)) = (
            serde_json::from_str::<serde_json::Value>(&published),
            serde_json::from_str::<serde_json::Value>(&checkpoint),
        ) else {
            return Ok(None);
        };
        if event["kind"] != "agent.published"
            || event["pull_request_id"] != pr
            || snapshot["kind"] != "checkpoint.appended"
            || snapshot["run_id"] != run
            || !snapshot["checkpoint"].is_string()
            || !event["source_oid"].is_string()
            || snapshot["business_commit"] != event["source_oid"]
        {
            return Ok(None);
        }
        Ok(Some(
            json!({"run_id":run,"source_oid":event["source_oid"],"checkpoint":snapshot["checkpoint"]}),
        ))
    }

    pub async fn enqueue_agent(&self, run: &str, actor: &str) -> Result<(), StoreError> {
        self.enqueue_agent_for(run, actor, false).await
    }

    pub async fn enqueue_agent_for(
        &self,
        run: &str,
        actor: &str,
        delegated: bool,
    ) -> Result<(), StoreError> {
        if delegated {
            self.check_run_server(run, actor, None, false).await?;
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let queued = sqlx::query(
            "INSERT OR IGNORE INTO agent_dispatch(run_id,phase,delegated_by)
            SELECT r.id,'queued',? FROM runs r JOIN tasks t ON t.id=r.task_id
            JOIN run_models m ON m.run_id=r.id AND m.role='coder'
             WHERE r.id=? AND r.state='Created' AND t.mode IN ('single','group')
             AND (t.merge_policy!='auto' OR EXISTS(SELECT 1 FROM merge_pool WHERE run_id=r.id))
             AND (t.merge_policy='human_required' OR EXISTS(SELECT 1 FROM run_models WHERE run_id=r.id AND role='reviewer'))
            AND NOT EXISTS (SELECT 1 FROM pull_requests p WHERE p.repository_id=t.repository_id AND p.source_branch='agent/'||r.id)",
        )
        .bind(delegated.then_some(actor)).bind(run)
        .execute(&mut *tx)
        .await?;
        if queued.rows_affected() != 1 {
            return Err(StoreError::InvalidTransition(
                "expected a new Run with pinned models and required confirmations".into(),
            ));
        }
        Self::transition_in(
            &mut tx,
            run,
            RunState::Queued,
            &json!({"kind":"agent.queued","actor":actor}).to_string(),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn claim_agent(&self) -> Result<Option<AgentClaim>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let pair:Option<(String,String)>=sqlx::query_as("WITH available AS (
            SELECT s.id,s.capacity-count(j.id)-coalesce((SELECT sum(slots) FROM worker_slots WHERE worker=s.id),0) AS free
            FROM servers s LEFT JOIN jobs j ON j.runner_server_id=s.id AND j.state='running'
            WHERE s.role='worker' AND s.status='ready' AND s.host_key_confirmed=1 GROUP BY s.id)
            SELECT a.run_id,w.id FROM agent_dispatch a JOIN runs r ON r.id=a.run_id JOIN tasks t ON t.id=r.task_id
            JOIN available w ON w.free >= CASE t.mode WHEN 'group' THEN 2 ELSE 1 END
            WHERE a.phase='queued' AND a.worker IS NULL AND r.state IN ('Queued','Rework')
            AND (a.delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers g WHERE g.run_id=a.run_id AND g.user_id=a.delegated_by AND g.server_id=w.id AND g.can_use))
            AND (SELECT coalesce(sum(slots),0) FROM worker_slots) + CASE t.mode WHEN 'group' THEN 2 ELSE 1 END <= 8 AND NOT EXISTS (
              SELECT 1 FROM agent_dispatch x JOIN runs xr ON x.run_id=xr.id JOIN tasks xt ON xt.id=xr.task_id
              WHERE x.worker IS NOT NULL AND xt.repository_id=t.repository_id)
            ORDER BY a.queued_at,a.rowid,w.free DESC,w.id LIMIT 1").fetch_optional(&mut *tx).await?;
        let Some((run, worker)) = pair else {
            return Ok(None);
        };
        let claim:Option<AgentClaim>=sqlx::query_as("UPDATE agent_dispatch SET worker=?,phase='running',attempt=?,expires=datetime('now','+120 seconds')
            WHERE run_id=? RETURNING run_id,worker,attempt,pr_id")
            .bind(worker).bind(uuid::Uuid::now_v7().to_string()).bind(run).fetch_optional(&mut *tx).await?;
        if let Some(c) = &claim {
            if sqlx::query_scalar::<_, String>("SELECT state FROM runs WHERE id=?")
                .bind(&c.run_id)
                .fetch_one(&mut *tx)
                .await?
                == "Queued"
            {
                Self::transition_in(
                    &mut tx,
                    &c.run_id,
                    RunState::Planning,
                    "preparing worker checkout",
                )
                .await?;
            }
            Self::transition_in(
                &mut tx,
                &c.run_id,
                RunState::Working,
                &json!({"kind":"agent.assigned","worker":c.worker,"attempt":c.attempt}).to_string(),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(claim)
    }

    pub async fn agent_heartbeat(&self, claim: &AgentClaim) -> Result<(), StoreError> {
        let updated=sqlx::query("UPDATE agent_dispatch SET expires=datetime('now','+120 seconds') WHERE run_id=? AND attempt=? AND phase='running' AND expires>CURRENT_TIMESTAMP
            AND (delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers g WHERE g.run_id=agent_dispatch.run_id AND g.user_id=agent_dispatch.delegated_by AND g.server_id=agent_dispatch.worker AND g.can_use))")
            .bind(&claim.run_id).bind(&claim.attempt).execute(&self.pool).await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    pub async fn agent_event(&self, claim: &AgentClaim, message: &str) -> Result<(), StoreError> {
        self.agent_event_with_snapshot(claim, message, None).await
    }

    pub async fn child_diff(&self, run: &str, sequence: i64) -> Result<String, StoreError> {
        sqlx::query_scalar("SELECT diff FROM child_diffs WHERE run_id=? AND sequence=?")
            .bind(run)
            .bind(sequence)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn edit_snapshot(&self, run: &str, sequence: i64) -> Result<String, StoreError> {
        sqlx::query_scalar("SELECT snapshot FROM edit_snapshots WHERE run_id=? AND sequence=?")
            .bind(run)
            .bind(sequence)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    // Attach evidence to the exact result/finish event without inflating log/SSE replay.
    pub async fn agent_event_with_snapshot(
        &self,
        claim: &AgentClaim,
        message: &str,
        snapshot: Option<&serde_json::Value>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let sequence:i64=sqlx::query_scalar("INSERT INTO run_events(run_id,sequence,state,message)
            SELECT a.run_id,(SELECT coalesce(max(sequence),-1)+1 FROM run_events WHERE run_id=a.run_id),'Working',?
            FROM agent_dispatch a JOIN runs r ON r.id=a.run_id WHERE a.run_id=? AND attempt=? AND phase='running' AND r.state='Working' AND expires>CURRENT_TIMESTAMP RETURNING sequence")
            .bind(message).bind(&claim.run_id).bind(&claim.attempt).fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        let event = serde_json::from_str::<serde_json::Value>(message).unwrap_or_default();
        if let Some(snapshot) = snapshot {
            let data = &event["data"];
            let query = match event["kind"].as_str() {
                Some("child.finished")
                    if snapshot["source_oid"] == data["patch_ref"]
                        && snapshot["role"] == data["role"] =>
                {
                    "INSERT INTO child_diffs(run_id,sequence,diff) VALUES(?,?,?)"
                }
                Some("tool.result")
                    if data["name"] == "edit"
                        && snapshot["sha256"].is_string()
                        && snapshot["sha256"] == data["result"]["sha256"]
                        && snapshot["path"].is_string()
                        && snapshot["path"] == data["result"]["path"]
                        && snapshot["attempt"] == claim.attempt =>
                {
                    "INSERT INTO edit_snapshots(run_id,sequence,snapshot) VALUES(?,?,?)"
                }
                _ => return Err(StoreError::Conflict),
            };
            sqlx::query(query)
                .bind(&claim.run_id)
                .bind(sequence)
                .bind(snapshot.to_string())
                .execute(&mut *tx)
                .await?;
        }
        if event.is_object() {
            if event["kind"] == "harness.metrics" {
                let data = &event["data"];
                let model:String=sqlx::query_scalar("INSERT INTO harness_metrics(model_id,run_id,attempt,role,harness,steps,tool_parse_failures,edit_failures,loops)
                    SELECT model_id,run_id,?,?,harness,?,?,?,? FROM run_models WHERE run_id=?
                    AND role=CASE ? WHEN 'planner' THEN 'coder' ELSE ? END AND harness=? RETURNING model_id")
                    .bind(&claim.attempt).bind(data["role"].as_str()).bind(data["steps"].as_i64())
                    .bind(data["tool_parse_failures"].as_i64()).bind(data["edit_failures"].as_i64()).bind(data["loops"].as_i64())
                    .bind(&claim.run_id).bind(data["role"].as_str()).bind(data["role"].as_str()).bind(data["harness"].as_str())
                    .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
                sqlx::query("UPDATE model_profiles SET adaptation_status='needs_retest' WHERE id=? AND harness=?
                    AND EXISTS(SELECT 1 FROM harness_health WHERE model_id=? AND steps>=20 AND tool_parse_failures*10>steps)")
                    .bind(&model).bind(data["harness"].as_str()).bind(&model).execute(&mut *tx).await?;
            }
            let transition = match event["kind"].as_str() {
                Some("child.started") => Some(("Planning", "Working")),
                Some("child.finished") => Some(("Working", "Completed")),
                _ => None,
            };
            if let Some((from, to)) = transition {
                let updated = sqlx::query(
                    "UPDATE run_children SET state=? WHERE run_id=? AND role=? AND state=?",
                )
                .bind(to)
                .bind(&claim.run_id)
                .bind(event["data"]["role"].as_str())
                .bind(from)
                .execute(&mut *tx)
                .await?;
                if updated.rows_affected() != 1 {
                    return Err(StoreError::Conflict);
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Serialize the final Git compare-and-swap with cancellation and takeover.
    pub async fn publish_agent(
        &self,
        claim: &AgentClaim,
        publish: impl FnOnce() -> Result<(String, String, usize), StoreError>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = &claim.run_id;
        let pr = claim
            .pr_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        let changed=sqlx::query("UPDATE agent_dispatch SET phase='review',worker=NULL,expires=NULL,attempt=NULL
            WHERE run_id=? AND attempt=? AND phase='running' AND expires>CURRENT_TIMESTAMP AND EXISTS(SELECT 1 FROM runs WHERE id=? AND state='Working')")
            .bind(run).bind(&claim.attempt).bind(run).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        if claim.pr_id.is_none() {
            sqlx::query("INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch)
                SELECT ?,repo.id,t.title,'','agent/'||r.id,repo.default_branch FROM runs r JOIN tasks t ON t.id=r.task_id JOIN repositories repo ON repo.id=t.repository_id WHERE r.id=?")
                .bind(&pr).bind(run).execute(&mut *tx).await?;
            sqlx::query("UPDATE agent_dispatch SET pr_id=? WHERE run_id=?")
                .bind(&pr)
                .bind(run)
                .execute(&mut *tx)
                .await?;
        } else if Self::pr_run(&mut tx, &pr)
            .await?
            .is_none_or(|r| r.id != *run)
            || !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pull_requests WHERE id=? AND state='open')",
            )
            .bind(&pr)
            .fetch_one(&mut *tx)
            .await?
        {
            return Err(StoreError::Conflict);
        }
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM run_children WHERE run_id=? AND state!='Completed')",
        )
        .bind(run)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::Conflict);
        }
        let (revision, checkpoint, redactions) = publish()?;
        sqlx::query(
            "UPDATE run_children SET state='Succeeded' WHERE run_id=? AND state='Completed'",
        )
        .bind(run)
        .execute(&mut *tx)
        .await?;
        let event=json!({"kind":"checkpoint.appended","run_id":run,"business_commit":revision,"checkpoint":checkpoint,"redactions":redactions}).to_string();
        sqlx::query("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,coalesce(max(sequence),-1)+1,'Working',? FROM run_events WHERE run_id=?")
            .bind(run).bind(&event).bind(run).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(event)
            .execute(&mut *tx)
            .await?;
        let body=format!("Run {run}\n\nCommit: {revision}\n\n[Checkpoint](/api/v1/runs/{run}/checkpoints/{checkpoint})");
        let updated=sqlx::query("UPDATE pull_requests SET body=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND state='open'")
            .bind(body).bind(&pr).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Self::transition_in(
            &mut tx,
            run,
            RunState::PrCreated,
            &json!({"kind":"agent.published","pull_request_id":pr,"source_oid":revision})
                .to_string(),
        )
        .await?;
        Self::transition_in(&mut tx, run, RunState::Reviewing, "awaiting review").await?;
        sqlx::query(
            "INSERT INTO agent_reviews(id,run_id,pr_id,model_id,source_oid,checkpoint)
            SELECT ?,run_id,?,model_id,?,? FROM run_models WHERE run_id=? AND role='reviewer'",
        )
        .bind(uuid::Uuid::now_v7().to_string())
        .bind(&pr)
        .bind(&revision)
        .bind(&checkpoint)
        .bind(run)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn fail_agent(&self, claim: &AgentClaim, reason: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let active = sqlx::query_scalar::<_, String>(
            "SELECT phase FROM agent_dispatch WHERE run_id=? AND attempt=?",
        )
        .bind(&claim.run_id)
        .bind(&claim.attempt)
        .fetch_optional(&mut *tx)
        .await?;
        if active.as_deref() == Some("running") {
            Self::transition_in(&mut tx, &claim.run_id, RunState::NeedsHuman, reason).await?;
        }
        sqlx::query("UPDATE agent_dispatch SET worker=NULL,attempt=NULL,expires=NULL WHERE run_id=? AND attempt=?")
            .bind(&claim.run_id).bind(&claim.attempt).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn recover_agents(&self) -> Result<(), StoreError> {
        let runs: Vec<String> = sqlx::query_scalar("SELECT run_id FROM run_takeovers WHERE status='active' AND expires_at<=CURRENT_TIMESTAMP LIMIT 64")
            .fetch_all(&self.pool).await?;
        if !runs.is_empty() {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            for run in runs {
                Self::expire_takeover(&mut tx, &run).await?;
            }
            tx.commit().await?;
        }
        let expired:Vec<AgentClaim>=sqlx::query_as("SELECT run_id,attempt,worker,pr_id FROM agent_dispatch WHERE worker IS NOT NULL AND expires<=CURRENT_TIMESTAMP").fetch_all(&self.pool).await?;
        for claim in expired {
            self.fail_agent(
                &claim,
                "agent lease expired; inspect branch and checkpoint before retry",
            )
            .await?;
        }
        Ok(())
    }

    pub async fn can_resume_run(&self, run: &str) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs r LEFT JOIN agent_dispatch a ON a.run_id=r.id
            WHERE r.id=? AND r.state='Paused' AND (a.phase IS NULL OR a.phase IN ('paused','paused_review'))
            AND NOT EXISTS(SELECT 1 FROM run_takeovers WHERE run_id=r.id AND status='active' AND expires_at>CURRENT_TIMESTAMP))")
            .bind(run).fetch_one(&self.pool).await?)
    }

    /// A previous worker may still be draining its pipes. Invalidate its phase
    /// immediately, but reuse its capacity only once cleanup or expiry wins.
    pub(super) async fn resume_agent(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        run: &str,
        message: &str,
        returning: bool,
    ) -> Result<bool, StoreError> {
        let phase: Option<String> = sqlx::query_scalar(
            "SELECT a.phase FROM agent_dispatch a JOIN runs r ON r.id=a.run_id WHERE r.id=? AND r.state='Paused'",
        ).bind(run).fetch_optional(&mut **tx).await?;
        let (next, phase) = match phase.as_deref() {
            None => return Ok(false),
            Some("paused_review") => (RunState::Reviewing, "review"),
            Some("paused") => (RunState::Queued, "queued"),
            // Returning a lease cannot restart a failed or revoked attempt.
            Some("stopped") if returning => (RunState::NeedsHuman, "stopped"),
            Some("stopped") => {
                return Err(StoreError::InvalidTransition("dispatch stopped".into()))
            }
            _ => return Err(StoreError::Conflict),
        };
        sqlx::query("UPDATE agent_dispatch SET phase=?,queued_at=CURRENT_TIMESTAMP WHERE run_id=?")
            .bind(phase)
            .bind(run)
            .execute(&mut **tx)
            .await?;
        Self::transition_in(tx, run, next, message).await?;
        Ok(true)
    }
}
