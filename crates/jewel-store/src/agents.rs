// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep the dispatch reserved until its SSH session is closed and the exact Git
//! publication is accounted for. Never publish a second time during recovery.
use super::workflow_values::PostMerge;
use super::{CreateJobInput, Store, StoreError};
use jewel_core::RunState;
use serde_json::json;
use sqlx::{SqliteConnection, SqlitePool};

/// Server-built graphs from one default-branch snapshot. An initial dispatch
/// commits them with the agent reservation; resuming and rework never replan.
pub struct RunChecks<'a> {
    pub branch: &'a str,
    pub revision: &'a str,
    pub graphs: Vec<Vec<(&'a str, CreateJobInput<'a>)>>,
}

struct Dispatch<'a> {
    auto_checks: bool,
    post_merge: PostMerge<'a>,
    checks: Option<RunChecks<'a>>,
}

impl RunChecks<'_> {
    fn validate(&self, run: &str, member: Option<&str>) -> Result<(), StoreError> {
        if self.graphs.is_empty()
            || self.graphs.len() > 32
            || self.graphs.iter().map(Vec::len).sum::<usize>() > 256
            || !matches!(self.revision.len(), 40 | 64)
            || !self.revision.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(StoreError::InvalidValue("run checks".into()));
        }
        let mut paths = std::collections::HashSet::new();
        for graph in &self.graphs {
            Store::validate_workflow(graph, member)?;
            let first = &graph[0].1;
            if first.run_id != run
                || first.runner_server_id.is_some()
                || first.trust_level != "presubmit"
                || !paths.insert(first.workflow_name)
            {
                return Err(StoreError::Forbidden);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeoverPreview {
    pub state: String,
    /// Always returned. Pre-version clients may omit this on confirmation.
    #[serde(default, deserialize_with = "preview_version")]
    #[schema(value_type = i64, required = false, minimum = 0)]
    pub state_version: Option<i64>,
    pub return_state: RunState,
    pub rework_count: i64,
    pub attempt: Option<String>,
    pub previous_lease: Option<String>,
}

fn preview_version<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let version: i64 = serde::Deserialize::deserialize(d)?;
    if version < 0 {
        return Err(serde::de::Error::custom("negative run version"));
    }
    Ok(Some(version))
}

// Project the same outcome before and after the pause_agent trigger runs.
fn return_target(phase: Option<&str>) -> Result<(RunState, Option<&'static str>), StoreError> {
    match phase {
        None => Ok((RunState::Working, None)),
        Some("review" | "paused_review") => Ok((RunState::Reviewing, Some("review"))),
        Some("queued" | "running" | "paused") => Ok((RunState::Queued, Some("queued"))),
        Some("stopped") => Ok((RunState::NeedsHuman, Some("stopped"))),
        _ => Err(StoreError::Conflict),
    }
}

impl TakeoverPreview {
    pub fn provided<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        serde::Deserialize::deserialize(d).map(Some)
    }

    pub(super) async fn verify(
        &self,
        db: &mut SqliteConnection,
        run: &str,
    ) -> Result<(), StoreError> {
        let mut current = Self::read(db, run).await?.ok_or(StoreError::Conflict)?;
        if self.state_version.is_none() {
            current.state_version = None;
        }
        if &current != self {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    pub(super) async fn read(
        db: &mut SqliteConnection,
        run: &str,
    ) -> Result<Option<Self>, StoreError> {
        #[derive(sqlx::FromRow)]
        struct Row {
            state: String,
            state_version: i64,
            phase: Option<String>,
            rework_count: i64,
            attempt: Option<String>,
            previous_lease: Option<String>,
        }
        let row = sqlx::query_as::<_, Row>("SELECT r.state,r.state_version,r.rework_count,a.phase,
            CASE WHEN a.phase='running' THEN a.attempt END AS attempt,
            (SELECT id FROM run_takeovers WHERE run_id=r.id ORDER BY rowid DESC LIMIT 1) AS previous_lease
            FROM runs r LEFT JOIN agent_return_phases a ON a.run_id=r.id WHERE r.id=?")
            .bind(run).fetch_optional(db).await?.ok_or(StoreError::NotFound)?;
        super::parse_run_state(&row.state)?;
        let Ok((return_state, _)) = return_target(row.phase.as_deref()) else {
            return Ok(None);
        };
        Ok(Some(Self {
            state: row.state,
            state_version: Some(row.state_version),
            return_state,
            rework_count: row.rework_count,
            attempt: row.attempt,
            previous_lease: row.previous_lease,
        }))
    }
}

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
    sqlx::query("CREATE INDEX IF NOT EXISTS dispatch_waiting ON agent_dispatch(queued_at,run_id) WHERE phase='queued' AND worker IS NULL")
        .execute(pool).await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS dispatch_quarantine ON agent_dispatch(run_id) WHERE phase='quarantined' AND worker IS NULL")
        .execute(pool).await?;
    // Read the same effective phase for preview, direct resume and lease return.
    // A separate reviewer may continue. Keep the worker slot until actual exit.
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS agent_return_phases AS
        SELECT a.run_id,a.attempt,CASE WHEN a.phase IN ('queued','running','paused')
          AND EXISTS(SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=a.run_id)
          THEN 'stopped' ELSE a.phase END AS phase FROM agent_dispatch a",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS publication_intents (
        attempt TEXT PRIMARY KEY, run_id TEXT NOT NULL UNIQUE REFERENCES agent_dispatch(run_id),
        pr_id TEXT NOT NULL UNIQUE, target TEXT NOT NULL, base TEXT NOT NULL, previous TEXT,
        revision TEXT NOT NULL, checkpoint TEXT NOT NULL, redactions INTEGER NOT NULL,
        revoked INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('publication_intents') WHERE name='check_target')")
        .fetch_one(pool).await? {
        sqlx::query("ALTER TABLE publication_intents ADD COLUMN check_target TEXT").execute(pool).await?;
    }
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS agent_workers_v1 AS
         SELECT s.* FROM servers s JOIN server_probes p ON p.server_id=s.id
         WHERE s.role='worker' AND s.status='ready' AND s.host_key_confirmed=1
         AND json_type(p.last_probe,'$.node.agent_sandbox')='integer'
         AND json_extract(p.last_probe,'$.node.agent_sandbox')=1",
    )
    .execute(pool)
    .await?;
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

#[derive(sqlx::FromRow)]
pub struct PublicationIntent {
    pub run_id: String,
    pub owner: String,
    pub repository: String,
    pub base: String,
    pub previous: Option<String>,
    pub revision: String,
    pub checkpoint: String,
    pr_id: String,
    redactions: i64,
    active: bool,
    revoked: bool,
    check_target: Option<String>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct PullPublication {
    pub run_id: String,
    pub source_oid: String,
    pub checkpoint: String,
}

pub struct PublicationSnapshot<'a> {
    pub base: &'a str,
    pub previous: Option<&'a str>,
    pub revision: &'a str,
    pub checkpoint: &'a str,
    pub redactions: usize,
    pub target_oid: Option<&'a str>,
}

impl Store {
    /// Only trust the dispatch binding and the two events written together by
    /// resolve_publication. A branch name or a user-supplied PR body is not evidence.
    pub(super) async fn pull_publication_in(
        db: &mut SqliteConnection,
        pr: &str,
    ) -> Result<Option<PullPublication>, StoreError> {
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
        .fetch_optional(db)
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
        let (Some(source_oid), Some(checkpoint)) = (
            event["source_oid"].as_str(),
            snapshot["checkpoint"].as_str(),
        ) else {
            return Ok(None);
        };
        if event["kind"] != "agent.published"
            || event["pull_request_id"] != pr
            || snapshot["kind"] != "checkpoint.appended"
            || snapshot["run_id"] != run
            || snapshot["business_commit"] != event["source_oid"]
        {
            return Ok(None);
        }
        Ok(Some(PullPublication {
            run_id: run,
            source_oid: source_oid.into(),
            checkpoint: checkpoint.into(),
        }))
    }

    #[cfg(test)]
    pub(super) async fn pull_publication(
        &self,
        pr: &str,
    ) -> Result<Option<PullPublication>, StoreError> {
        Self::pull_publication_in(&mut *self.pool.acquire().await?, pr).await
    }

    #[cfg(test)]
    pub(super) async fn enqueue_agent(&self, run: &str, actor: &str) -> Result<(), StoreError> {
        self.enqueue_agent_for(run, actor, false).await
    }

    #[cfg(test)]
    pub(super) async fn enqueue_agent_for(
        &self,
        run: &str,
        actor: &str,
        delegated: bool,
    ) -> Result<(), StoreError> {
        let tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::dispatch_in(
            tx,
            run,
            actor,
            delegated,
            Dispatch {
                auto_checks: false,
                post_merge: PostMerge::Off,
                checks: None,
            },
        )
        .await
    }

    pub async fn dispatch_agent<'a>(
        &self,
        run: &str,
        session: &str,
        delegated: bool,
        auto_checks: bool,
        post_merge: impl Into<PostMerge<'a>>,
        checks: Option<RunChecks<'a>>,
    ) -> Result<(), StoreError> {
        let post_merge = post_merge.into();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::human_session(&mut tx, session, !delegated).await?;
        Self::dispatch_in(
            tx,
            run,
            &actor,
            delegated,
            Dispatch {
                auto_checks,
                post_merge,
                checks,
            },
        )
        .await
    }

    async fn dispatch_in(
        mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
        run: &str,
        actor: &str,
        delegated: bool,
        Dispatch {
            auto_checks,
            post_merge,
            checks,
        }: Dispatch<'_>,
    ) -> Result<(), StoreError> {
        let post_merge_checks = !matches!(post_merge, PostMerge::Off);
        if delegated && post_merge_checks {
            return Err(StoreError::Forbidden);
        }
        let member = delegated.then_some(actor);
        if let Some(plan) = &checks {
            plan.validate(run, member)?;
        }
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM run_models b JOIN model_profiles m ON m.id=b.model_id
            WHERE b.run_id=?1 AND m.scope GLOB 'personal:*' AND NOT EXISTS(
              SELECT 1 FROM run_creators c JOIN run_gateway_models_v2 g USING(run_id)
              WHERE c.run_id=b.run_id AND c.user_id=?2 AND g.model_id=b.model_id))",
        )
        .bind(run)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::Forbidden);
        }
        if delegated {
            super::server_access::check_run_server(&mut tx, run, actor, None, false).await?;
        }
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
        if auto_checks
            && sqlx::query(
                "INSERT INTO check_subscriptions(run_id,actor)
            SELECT ?,id FROM users WHERE id=? AND (? OR is_superadmin)",
            )
            .bind(run)
            .bind(actor)
            .bind(delegated)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                != 1
        {
            return Err(StoreError::Forbidden);
        }
        if post_merge_checks
            && sqlx::query(
                "INSERT INTO merge_check_subscriptions(run_id,actor)
            SELECT ?,id FROM users WHERE id=? AND is_superadmin AND kind='human'",
            )
            .bind(run)
            .bind(actor)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                != 1
        {
            return Err(StoreError::Forbidden);
        }
        if let PostMerge::Trusted(approval) = post_merge {
            approval.grant(&mut tx, run, actor).await?;
        }
        if let Some(plan) = &checks {
            let current:bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs r JOIN tasks t ON t.id=r.task_id JOIN repositories p ON p.id=t.repository_id WHERE r.id=? AND p.default_branch=?)")
                .bind(run).bind(plan.branch).fetch_one(&mut *tx).await?;
            if !current {
                return Err(StoreError::InvalidTransition(
                    "default branch changed".into(),
                ));
            }
            for graph in &plan.graphs {
                Self::enqueue_workflow_in(&mut tx, graph, member, None, Some(plan.revision))
                    .await?;
                let event = json!({"event":"workflow.requested","trigger":"jewel.run","actor":actor,
                    "run_id":run,"branch":plan.branch,"revision":plan.revision,"path":graph[0].1.workflow_name,
                    "jobs":graph.iter().map(|(id,_)|id).collect::<Vec<_>>()});
                sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
                    .bind(event.to_string())
                    .execute(&mut *tx)
                    .await?;
            }
        }
        Self::transition_in(
            &mut tx,
            run,
            RunState::Queued,
            &json!({"kind":"agent.queued","actor":actor,"auto_checks":auto_checks,"post_merge_checks":post_merge_checks,"run_checks":checks.is_some(),"run_oid":checks.as_ref().map(|p|p.revision)}).to_string(),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn claim_agent(&self) -> Result<Option<AgentClaim>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let pair:Option<(String,String)>=sqlx::query_as("WITH available AS (
            SELECT s.id,s.region,s.capacity-count(j.id)-coalesce((SELECT sum(slots) FROM worker_slots WHERE worker=s.id),0) AS free,
              json_type(p.last_probe,'$.node.planner_harness')='integer' AND json_extract(p.last_probe,'$.node.planner_harness')=1 AS planner
            FROM agent_workers_v1 s JOIN server_probes p ON p.server_id=s.id
            LEFT JOIN jobs j ON j.runner_server_id=s.id AND j.state='running'
            GROUP BY s.id)
            SELECT a.run_id,w.id FROM agent_dispatch a JOIN runs r ON r.id=a.run_id JOIN tasks t ON t.id=r.task_id
            JOIN available w ON w.free >= CASE t.mode WHEN 'group' THEN 2 ELSE 1 END
            LEFT JOIN run_releases b ON b.run_id=a.run_id
            LEFT JOIN servers target ON target.id=b.server_id
            WHERE a.phase='queued' AND a.worker IS NULL AND r.state IN ('Queued','Rework')
            AND (w.planner OR NOT EXISTS(SELECT 1 FROM run_models m WHERE m.run_id=r.id AND m.role='planner'))
            AND NOT EXISTS(SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=r.id)
            AND (a.delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers g WHERE g.run_id=a.run_id AND g.user_id=a.delegated_by AND g.server_id=w.id AND g.can_use))
            AND (SELECT coalesce(sum(slots),0) FROM worker_slots) + CASE t.mode WHEN 'group' THEN 2 ELSE 1 END <= 8 AND NOT EXISTS (
              SELECT 1 FROM agent_dispatch x JOIN runs xr ON x.run_id=xr.id JOIN tasks xt ON xt.id=xr.task_id
              WHERE x.worker IS NOT NULL AND xt.repository_id=t.repository_id)
            ORDER BY a.queued_at,a.rowid,coalesce(nullif(trim(target.region),'')=trim(w.region) COLLATE NOCASE,0) DESC,
                w.free DESC,w.id LIMIT 1").fetch_optional(&mut *tx).await?;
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
            AND EXISTS(SELECT 1 FROM runs r WHERE r.id=agent_dispatch.run_id AND r.state='Working')
            AND NOT EXISTS(SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=agent_dispatch.run_id)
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

    pub async fn child_diff(
        &self,
        run: &str,
        sequence: i64,
        session: Option<&str>,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin().await?;
        super::ReplayReader::capture(session)?
            .check_run(&mut tx, run)
            .await?;
        sqlx::query_scalar("SELECT diff FROM child_diffs WHERE run_id=? AND sequence=?")
            .bind(run)
            .bind(sequence)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn edit_snapshot(
        &self,
        run: &str,
        sequence: i64,
        session: Option<&str>,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin().await?;
        super::ReplayReader::capture(session)?
            .check_run(&mut tx, run)
            .await?;
        sqlx::query_scalar("SELECT snapshot FROM edit_snapshots WHERE run_id=? AND sequence=?")
            .bind(run)
            .bind(sequence)
            .fetch_optional(&mut *tx)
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
            FROM agent_dispatch a JOIN runs r ON r.id=a.run_id WHERE a.run_id=? AND attempt=? AND phase='running' AND r.state='Working' AND expires>CURRENT_TIMESTAMP
            AND NOT EXISTS(SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=a.run_id) RETURNING sequence")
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
                    AND role=CASE WHEN ?='planner' AND NOT EXISTS(
                      SELECT 1 FROM run_models p WHERE p.run_id=run_models.run_id AND p.role='planner'
                    ) THEN 'coder' ELSE ? END AND harness=? RETURNING model_id")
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

    #[cfg(test)]
    pub async fn prepare_publication(
        &self,
        claim: &AgentClaim,
        base: &str,
        previous: Option<&str>,
        revision: &str,
        checkpoint: &str,
        redactions: usize,
    ) -> Result<(), StoreError> {
        self.reserve_publication(
            claim,
            PublicationSnapshot {
                base,
                previous,
                revision,
                checkpoint,
                redactions,
                target_oid: None,
            },
        )
        .await
    }

    /// Reserve the exact commit pair and PR before Git can change either ref.
    pub async fn reserve_publication(
        &self,
        claim: &AgentClaim,
        snapshot: PublicationSnapshot<'_>,
    ) -> Result<(), StoreError> {
        let PublicationSnapshot {
            base,
            previous,
            revision,
            checkpoint,
            redactions,
            target_oid,
        } = snapshot;
        if previous.is_some() != claim.pr_id.is_some() {
            return Err(StoreError::Conflict);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = &claim.run_id;
        let pr = claim
            .pr_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        let changed=sqlx::query("UPDATE agent_dispatch SET phase='publishing'
            WHERE run_id=? AND attempt=? AND worker=? AND pr_id IS ? AND phase='running' AND expires>CURRENT_TIMESTAMP
            AND NOT EXISTS(SELECT 1 FROM checkpoint_intents i WHERE i.run_id=agent_dispatch.run_id)
            AND NOT EXISTS(SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=agent_dispatch.run_id)
            AND NOT EXISTS(SELECT 1 FROM pending_handoffs h WHERE h.run_id=agent_dispatch.run_id AND h.revision!=?)
            AND EXISTS(SELECT 1 FROM runs WHERE id=? AND state='Working')
            AND (delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers g WHERE g.run_id=agent_dispatch.run_id AND g.user_id=agent_dispatch.delegated_by AND g.server_id=agent_dispatch.worker AND g.can_use))")
            .bind(run).bind(&claim.attempt).bind(&claim.worker).bind(&claim.pr_id).bind(base).bind(run).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        if claim.pr_id.is_some()
            && (Self::pr_run(&mut tx, &pr)
                .await?
                .is_none_or(|r| r.id != *run)
                || !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM pull_requests WHERE id=? AND state='open')",
                )
                .bind(&pr)
                .fetch_one(&mut *tx)
                .await?)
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
        let inserted = sqlx::query("INSERT INTO publication_intents(attempt,run_id,pr_id,target,base,previous,revision,checkpoint,redactions,check_target)
            SELECT ?,r.id,?,repo.default_branch,?,?,?,?,?,? FROM runs r JOIN tasks t ON t.id=r.task_id JOIN repositories repo ON repo.id=t.repository_id WHERE r.id=?")
            .bind(&claim.attempt).bind(&pr).bind(base).bind(previous).bind(revision).bind(checkpoint).bind(redactions as i64).bind(target_oid).bind(run).execute(&mut *tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn pending_publications(&self, startup: bool) -> Result<Vec<String>, StoreError> {
        // Inspect every Git receipt at startup. Do not retry a quarantined
        // receipt every second while waiting for the Run to be repaired.
        Ok(sqlx::query_scalar("SELECT attempt FROM publication_intents i WHERE ? OR
            ((revoked OR created_at<=datetime('now','-30 seconds')) AND NOT EXISTS(
              SELECT 1 FROM runs r WHERE r.id=i.run_id AND r.state NOT IN (SELECT name FROM run_state_names))) ORDER BY rowid")
            .bind(startup).fetch_all(&self.pool).await?)
    }

    /// A lost SQLite commit rolls back the entire handoff, including the intent
    /// deletion. The recovery callback may only inspect Git and fence late CAS.
    pub async fn resolve_publication(
        &self,
        attempt: &str,
        recovery: bool,
        resolve: impl FnOnce(&PublicationIntent) -> Result<bool, StoreError>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let intent: Option<PublicationIntent> = sqlx::query_as("SELECT i.*,repo.owner,repo.name repository,
            (NOT i.revoked AND a.expires>CURRENT_TIMESTAMP AND (a.delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers g
             WHERE g.run_id=a.run_id AND g.user_id=a.delegated_by AND g.server_id=a.worker AND g.can_use))) active
            FROM publication_intents i JOIN agent_dispatch a ON a.run_id=i.run_id AND a.attempt=i.attempt
            JOIN runs r ON r.id=i.run_id JOIN tasks t ON t.id=r.task_id JOIN repositories repo ON repo.id=t.repository_id
            WHERE i.attempt=? AND a.phase='publishing' AND repo.default_branch=i.target
              AND ((a.pr_id IS NULL AND i.previous IS NULL) OR (i.previous IS NOT NULL AND a.pr_id=i.pr_id AND EXISTS(
              SELECT 1 FROM pull_requests p WHERE p.id=i.pr_id AND p.repository_id=repo.id AND p.state='open'
              AND p.source_branch='agent/'||r.id AND p.target_branch=i.target)))")
            .bind(attempt).fetch_optional(&mut *tx).await?;
        let Some(intent) = intent else {
            if recovery
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM publication_intents WHERE attempt=?)",
                )
                .bind(attempt)
                .fetch_one(&mut *tx)
                .await?
            {
                return Ok(false);
            }
            return Err(StoreError::Conflict);
        };
        match Self::run_in(&mut tx, &intent.run_id).await {
            Ok(run) if run.state == "Working" => (),
            Ok(_) => return Err(StoreError::Conflict),
            Err(StoreError::CorruptRunState) if recovery => {
                // Fence late writes and require matching Git evidence even
                // when the database cannot yet complete the handoff.
                resolve(&intent)?;
                return Err(StoreError::CorruptRunState);
            }
            Err(error) => return Err(error),
        }
        if !recovery && !intent.active {
            return Err(StoreError::Conflict);
        }
        let published = resolve(&intent)?;
        let PublicationIntent {
            run_id,
            pr_id: pr,
            revision,
            checkpoint,
            redactions,
            previous,
            check_target,
            revoked,
            ..
        } = intent;
        let run = &run_id;
        sqlx::query("DELETE FROM publication_intents WHERE attempt=?")
            .bind(attempt)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE agent_dispatch SET phase=?,worker=NULL,expires=NULL,attempt=NULL WHERE run_id=?")
            .bind(if published {"review"} else {"stopped"}).bind(run).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)").bind(json!({"kind":"agent.publication_resolved","run_id":run,
            "attempt":attempt,"published":published,"recovered":recovery,"revision":revision,"checkpoint":checkpoint,"pr_id":pr}).to_string())
            .execute(&mut *tx).await?;
        if !published {
            Self::transition_in(
                &mut tx,
                run,
                RunState::NeedsHuman,
                "agent stopped; inspect last event, branch and checkpoint",
            )
            .await?;
            tx.commit().await?;
            return Ok(false);
        }
        sqlx::query("DELETE FROM pending_handoffs WHERE run_id=?")
            .bind(run)
            .execute(&mut *tx)
            .await?;
        if previous.is_none() {
            sqlx::query("INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch)
                SELECT ?,repo.id,t.title,'','agent/'||r.id,repo.default_branch FROM runs r JOIN tasks t ON t.id=r.task_id JOIN repositories repo ON repo.id=t.repository_id WHERE r.id=?")
                .bind(&pr).bind(run).execute(&mut *tx).await?;
            sqlx::query("UPDATE agent_dispatch SET pr_id=? WHERE run_id=?")
                .bind(&pr)
                .bind(run)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM pending_checks WHERE run_id=?")
            .bind(run)
            .execute(&mut *tx)
            .await?;
        if let Some(target) = check_target.filter(|_| !revoked) {
            sqlx::query(
                "INSERT INTO pending_checks(attempt,run_id,pr_id,source_oid,target_oid)
                SELECT ?,s.run_id,p.id,?,? FROM check_subscriptions s JOIN forge_pulls p ON p.id=?
                WHERE s.run_id=? AND p.state='open' AND p.imported_at IS NULL",
            )
            .bind(attempt)
            .bind(&revision)
            .bind(target)
            .bind(&pr)
            .bind(run)
            .execute(&mut *tx)
            .await?;
        }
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
        Ok(true)
    }

    pub async fn fail_agent(&self, claim: &AgentClaim, reason: &str) -> Result<(), StoreError> {
        self.retire_agent(claim, reason, false).await
    }

    async fn retire_agent(
        &self,
        claim: &AgentClaim,
        reason: &str,
        expired_only: bool,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Recheck expiry after waiting for the writer. In particular, a human
        // may have retained the workspace since the scheduler's initial scan.
        let Some(phase) = sqlx::query_scalar::<_, String>(
            "SELECT phase FROM agent_dispatch WHERE run_id=? AND attempt=? AND worker=?
             AND phase!='publishing' AND (NOT ? OR expires<=CURRENT_TIMESTAMP)
             AND NOT EXISTS(SELECT 1 FROM publication_intents i WHERE i.run_id=agent_dispatch.run_id)",
        )
        .bind(&claim.run_id)
        .bind(&claim.attempt)
        .bind(&claim.worker)
        .bind(expired_only)
        .fetch_optional(&mut *tx)
        .await? else {
            return Ok(());
        };
        if phase == "running" {
            Self::transition_in(&mut tx, &claim.run_id, RunState::NeedsHuman, reason).await?;
        }
        sqlx::query("UPDATE agent_dispatch SET worker=NULL,attempt=NULL,expires=NULL WHERE run_id=? AND attempt=?")
            .bind(&claim.run_id).bind(&claim.attempt).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn recover_agents(&self) -> Result<(), StoreError> {
        // A rework or a Run resumed by an older server can re-enter the queue. Drain
        // a bounded batch even when no eligible workers are online.
        let revoked: Vec<String> = sqlx::query_scalar(
            "SELECT a.run_id FROM agent_dispatch a JOIN runs r ON r.id=a.run_id
            WHERE a.phase='queued' AND a.worker IS NULL AND r.state IN ('Queued','Rework')
            AND EXISTS(SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=a.run_id)
            ORDER BY a.queued_at,a.run_id LIMIT 32",
        )
        .fetch_all(&self.pool)
        .await?;
        if !revoked.is_empty() {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            for run in revoked {
                if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM agent_dispatch a JOIN runs r ON r.id=a.run_id
                    WHERE a.run_id=? AND a.phase='queued' AND a.worker IS NULL AND r.state IN ('Queued','Rework'))")
                    .bind(&run).fetch_one(&mut *tx).await? {
                    Self::transition_in(&mut tx, &run, RunState::NeedsHuman, "personal model revoked").await?;
                }
            }
            tx.commit().await?;
        }
        // Filter before LIMIT so unreadable runs cannot starve other leases.
        // Keep the takeover evidence for recovery after repair.
        let runs: Vec<String> = sqlx::query_scalar(
            "SELECT l.run_id FROM run_takeovers l JOIN runs r ON r.id=l.run_id
            WHERE l.status='active' AND l.expires_at<=CURRENT_TIMESTAMP
            AND r.state IN (SELECT name FROM run_state_names) LIMIT 64",
        )
        .fetch_all(&self.pool)
        .await?;
        if !runs.is_empty() {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            for run in runs {
                Self::expire_takeover(&mut tx, &run).await?;
            }
            tx.commit().await?;
        }
        let expired: Vec<AgentClaim> = sqlx::query_as(
            "SELECT run_id,attempt,worker,pr_id FROM agent_dispatch
             WHERE worker IS NOT NULL AND phase!='publishing' AND expires<=CURRENT_TIMESTAMP",
        )
        .fetch_all(&self.pool)
        .await?;
        for claim in expired {
            self.retire_agent(
                &claim,
                "agent lease expired; inspect branch and checkpoint before retry",
                true,
            )
            .await?;
        }
        // Only after both repair and worker exit/expiry can we log a valid
        // transition. Never put an interrupted edit back into the queue.
        let repaired: Vec<String> = sqlx::query_scalar(
            "SELECT a.run_id FROM agent_dispatch a JOIN runs r ON r.id=a.run_id
             WHERE a.phase='quarantined' AND a.worker IS NULL AND r.state='Working' LIMIT 32",
        )
        .fetch_all(&self.pool)
        .await?;
        for run in repaired {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM agent_dispatch a JOIN runs r ON r.id=a.run_id
                 WHERE a.run_id=? AND a.phase='quarantined' AND a.worker IS NULL AND r.state='Working')",
            )
            .bind(&run)
            .fetch_one(&mut *tx)
            .await? {
                Self::transition_in(&mut tx, &run, RunState::NeedsHuman,
                    "agent stopped; inspect last event, branch and checkpoint").await?;
            }
            tx.commit().await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn can_resume_run(&self, run: &str) -> Result<bool, StoreError> {
        Self::can_resume_in(&mut *self.pool.acquire().await?, run).await
    }

    pub(super) async fn can_resume_in(
        db: &mut SqliteConnection,
        run: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs r LEFT JOIN agent_return_phases a ON a.run_id=r.id
            WHERE r.id=? AND r.state='Paused' AND (a.phase IS NULL OR a.phase IN ('paused','paused_review'))
            AND NOT EXISTS(SELECT 1 FROM run_takeovers WHERE run_id=r.id AND status='active' AND expires_at>CURRENT_TIMESTAMP))")
            .bind(run).fetch_one(db).await?)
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
            "SELECT a.phase FROM agent_return_phases a JOIN runs r ON r.id=a.run_id WHERE r.id=? AND r.state='Paused'",
        ).bind(run).fetch_optional(&mut **tx).await?;
        if !matches!(
            phase.as_deref(),
            None | Some("paused_review" | "paused" | "stopped")
        ) {
            return Err(StoreError::Conflict);
        }
        let (next, Some(phase)) = return_target(phase.as_deref())? else {
            return Ok(false);
        };
        if !returning && next == RunState::NeedsHuman {
            return Err(StoreError::InvalidTransition("dispatch stopped".into()));
        }
        sqlx::query("UPDATE agent_dispatch SET phase=?,queued_at=CURRENT_TIMESTAMP WHERE run_id=?")
            .bind(phase)
            .bind(run)
            .execute(&mut **tx)
            .await?;
        Self::transition_in(tx, run, next, message).await?;
        Ok(true)
    }
}
