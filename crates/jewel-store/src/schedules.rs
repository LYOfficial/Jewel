// SPDX-License-Identifier: GPL-3.0-or-later
//! A timer advances only in the transaction that records its outcome and job graph.
use super::{audit_actor, CreateJobInput, Store, StoreError};
use jewel_core::Schedule;
use serde::Serialize;
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool, columns: &[String]) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (name, ddl) in [
        (
            "schedule_oid",
            "ALTER TABLE jobs ADD COLUMN schedule_oid TEXT",
        ),
        (
            "scheduled_at",
            "ALTER TABLE jobs ADD COLUMN scheduled_at INTEGER",
        ),
    ] {
        if !columns.iter().any(|c| c == name) {
            sqlx::query(ddl).execute(&mut *tx).await?;
        }
    }
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS workflow_schedules (
        id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), actor TEXT NOT NULL REFERENCES users(id),
        repository_id TEXT NOT NULL REFERENCES repositories(id), branch TEXT NOT NULL, path TEXT NOT NULL,
        cron TEXT NOT NULL, digest TEXT NOT NULL, revision TEXT NOT NULL, due INTEGER, outcome TEXT,
        last_at INTEGER, UNIQUE(repository_id,path));
        CREATE INDEX IF NOT EXISTS schedule_due ON workflow_schedules(due) WHERE due IS NOT NULL;
        CREATE INDEX IF NOT EXISTS scheduled_active ON jobs(run_id,workflow_name) WHERE schedule_oid IS NOT NULL AND state IN ('queued','running');
        CREATE TRIGGER IF NOT EXISTS revoke_schedules AFTER UPDATE OF is_superadmin,kind ON users
        WHEN NEW.is_superadmin=0 OR NEW.kind<>'human' BEGIN
          INSERT INTO audit_log(event) SELECT json_object('event','schedule.revoked','id',id,'actor',actor,'run_id',run_id)
            FROM workflow_schedules WHERE actor=NEW.id AND due IS NOT NULL;
          UPDATE workflow_schedules SET due=NULL,outcome='revoked' WHERE actor=NEW.id AND due IS NOT NULL;
        END;").execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow, PartialEq, Eq, utoipa::ToSchema)]
pub struct WorkflowSchedule {
    pub id: String,
    pub run_id: String,
    pub actor: String,
    pub branch: String,
    pub path: String,
    pub cron: String,
    pub digest: String,
    pub revision: String,
    #[schema(required = true)]
    pub due: Option<i64>,
    #[schema(required = true)]
    pub last_at: Option<i64>,
    #[schema(required = true)]
    pub outcome: Option<String>,
}

#[derive(Clone, Copy)]
pub struct WorkflowPin<'a> {
    pub branch: &'a str,
    pub revision: &'a str,
    pub path: &'a str,
    pub digest: &'a str,
}

type ScheduledPlan<'a> = (&'a str, &'a [(&'a str, CreateJobInput<'a>)]);

pub(super) async fn admin(tx: &mut Transaction<'_, Sqlite>) -> Result<String, StoreError> {
    let actor = audit_actor();
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND is_superadmin AND kind='human')",
    )
    .bind(&actor)
    .fetch_one(&mut **tx)
    .await?
    {
        return Err(StoreError::Forbidden);
    }
    Ok(actor)
}

pub(super) async fn audit(
    tx: &mut Transaction<'_, Sqlite>,
    event: serde_json::Value,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
        .bind(event.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

impl Store {
    pub async fn schedules(
        &self,
        run: &str,
        session: &str,
    ) -> Result<Vec<WorkflowSchedule>, StoreError> {
        let mut tx = self.pool.begin().await?;
        super::admin_session(&mut tx, session).await?;
        let timers =
            sqlx::query_as("SELECT * FROM workflow_schedules WHERE run_id=? ORDER BY path")
                .bind(run)
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(timers)
    }

    pub async fn due_schedules(&self) -> Result<Vec<WorkflowSchedule>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT * FROM workflow_schedules WHERE due<=unixepoch() ORDER BY due,id LIMIT 8",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn start_schedule(
        &self,
        run: &str,
        session: &str,
        pin: WorkflowPin<'_>,
        cron: &str,
    ) -> Result<WorkflowSchedule, StoreError> {
        let WorkflowPin {
            branch,
            revision,
            path,
            digest,
        } = pin;
        let timer = Schedule::parse(cron).ok_or_else(|| StoreError::InvalidValue("cron".into()))?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let now = sqlx::query_scalar("SELECT unixepoch()")
            .fetch_one(&mut *tx)
            .await?;
        let row: WorkflowSchedule = sqlx::query_as("INSERT INTO workflow_schedules(id,run_id,actor,repository_id,branch,path,cron,digest,revision,due)
            SELECT ?,r.id,?,p.id,p.default_branch,?,?,?,?,? FROM runs r JOIN tasks t ON t.id=r.task_id JOIN repositories p ON p.id=t.repository_id
            WHERE r.id=? AND p.default_branch=? ON CONFLICT DO NOTHING RETURNING *")
            .bind(uuid::Uuid::now_v7().to_string()).bind(actor).bind(path).bind(cron).bind(digest).bind(revision)
            .bind(timer.next_after(now)).bind(run).bind(branch).fetch_optional(&mut *tx).await?
            .ok_or_else(|| StoreError::InvalidTransition("schedule already exists or branch changed".into()))?;
        audit(&mut tx, json!({"event":"schedule.enabled","schedule":row})).await?;
        tx.commit().await?;
        Ok(row)
    }

    pub async fn stop_schedule(
        &self,
        run: &str,
        session: &str,
        id: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let row: WorkflowSchedule =
            sqlx::query_as("DELETE FROM workflow_schedules WHERE run_id=? AND id=? RETURNING *")
                .bind(run)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        audit(
            &mut tx,
            json!({"event":"schedule.removed","actor":actor,"schedule":row}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    // Re-read the full identity and the due slot under the writer lock. An old
    // scan cannot run a replacement timer even for the same repository path.
    pub async fn fire_schedule(
        &self,
        expected: &WorkflowSchedule,
        plan: Option<ScheduledPlan<'_>>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current: Option<WorkflowSchedule> =
            sqlx::query_as("SELECT * FROM workflow_schedules WHERE id=? AND due<=unixepoch()")
                .bind(&expected.id)
                .fetch_optional(&mut *tx)
                .await?;
        if current.as_ref() != Some(expected) {
            return Ok(());
        }
        let now: i64 = sqlx::query_scalar("SELECT unixepoch()")
            .fetch_one(&mut *tx)
            .await?;
        let allowed:bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users u, repositories p JOIN tasks t ON p.id=t.repository_id JOIN runs r ON t.id=r.task_id
            JOIN workflow_schedules s ON s.run_id=r.id AND p.id=s.repository_id WHERE s.id=? AND u.id=s.actor AND u.kind='human' AND u.is_superadmin AND p.default_branch=s.branch)")
            .bind(&expected.id).fetch_one(&mut *tx).await?;
        let mut ids = Vec::new();
        let mut next = None;
        let mut oid = None;
        let result = if !allowed {
            "revoked"
        } else if let Some((revision, jobs)) = plan {
            Self::validate_workflow(jobs, None)?;
            let first = &jobs[0].1;
            if first.run_id != expected.run_id
                || first.workflow_name != expected.path
                || first.trust_level != "periodic"
                || first.runner_server_id.is_some()
                || !matches!(revision.len(), 40 | 64)
                || !revision.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(StoreError::Forbidden);
            }
            next = Schedule::parse(&expected.cron).map(|c| c.next_after(now));
            oid = Some(revision);
            if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM jobs j JOIN runs r ON r.id=j.run_id JOIN tasks t ON t.id=r.task_id
                JOIN workflow_schedules s ON s.repository_id=t.repository_id AND s.path=j.workflow_name
                WHERE s.id=? AND j.schedule_oid IS NOT NULL AND j.state IN ('queued','running'))")
                .bind(&expected.id).fetch_one(&mut *tx).await? {"busy"} else {
                Self::enqueue_workflow_in(&mut tx,jobs,None,None,None).await?;
                for (id,_) in jobs {
                    sqlx::query("UPDATE jobs SET schedule_oid=?,scheduled_at=? WHERE id=?").bind(revision).bind(expected.due).bind(*id).execute(&mut *tx).await?;
                    ids.push(*id);
                }
                "queued"
            }
        } else {
            "changed"
        };
        sqlx::query("UPDATE workflow_schedules SET due=?,last_at=due,outcome=? WHERE id=?")
            .bind(next)
            .bind(result)
            .bind(&expected.id)
            .execute(&mut *tx)
            .await?;
        audit(&mut tx,json!({"event":"schedule.tick","trigger":"schedule","actor":expected.actor,"id":expected.id,"run_id":expected.run_id,"path":expected.path,"due":expected.due,"outcome":result,"revision":oid,"jobs":ids})).await?;
        tx.commit().await?;
        Ok(())
    }
}
