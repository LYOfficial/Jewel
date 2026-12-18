// SPDX-License-Identifier: GPL-3.0-or-later
//! Advisory PR checks and independently subscribed post-merge workflow runs.
use super::{audit_actor, job_control::Operator, CreateJobInput, JobRecord, Store, StoreError};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS workflow_checks (
        job_id TEXT PRIMARY KEY REFERENCES jobs(id), pr_id TEXT NOT NULL REFERENCES pull_requests(id),
        source_oid TEXT NOT NULL, target_oid TEXT NOT NULL, path TEXT NOT NULL, instance TEXT NOT NULL,
        UNIQUE(pr_id, source_oid, target_oid, path, instance))").execute(pool).await?;
    // Only explicit dispatches subscribe. In particular, migrations do not
    // synthesize events from existing PRs, imports or historical Run events.
    sqlx::query("CREATE TABLE IF NOT EXISTS check_subscriptions (
        run_id TEXT PRIMARY KEY REFERENCES agent_dispatch(run_id), actor TEXT NOT NULL REFERENCES users(id))")
        .execute(pool).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS pending_checks (
        attempt TEXT PRIMARY KEY, run_id TEXT UNIQUE NOT NULL REFERENCES check_subscriptions(run_id),
        pr_id TEXT NOT NULL REFERENCES pull_requests(id), source_oid TEXT NOT NULL, target_oid TEXT NOT NULL,
        failures INTEGER NOT NULL DEFAULT 0, due TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)")
        .execute(pool).await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS pending_checks_due ON pending_checks(due)")
        .execute(pool)
        .await?;
    // An opt-in becomes due only in the commit recording a real Git merge.
    // No migration or restart reconstructs triggers from historical merges.
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS merge_check_subscriptions (
        run_id TEXT PRIMARY KEY REFERENCES agent_dispatch(run_id), actor TEXT NOT NULL REFERENCES users(id),
        attempt TEXT UNIQUE, pr_id TEXT UNIQUE REFERENCES pull_requests(id),
        failures INTEGER NOT NULL DEFAULT 0, due TEXT, outcome TEXT);
        CREATE INDEX IF NOT EXISTS merge_checks_due ON merge_check_subscriptions(due) WHERE due IS NOT NULL;
        CREATE TABLE IF NOT EXISTS merge_check_jobs (
        job_id TEXT PRIMARY KEY REFERENCES jobs(id), pr_id TEXT NOT NULL REFERENCES merge_check_subscriptions(pr_id),
        path TEXT NOT NULL, instance TEXT NOT NULL, UNIQUE(pr_id,path,instance));")
        .execute(pool).await?;
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS workflow_dispatches (
        actor TEXT NOT NULL REFERENCES users(id), request_id TEXT NOT NULL,
        run_id TEXT NOT NULL REFERENCES runs(id), branch TEXT NOT NULL, revision TEXT NOT NULL,
        path TEXT NOT NULL, batch TEXT PRIMARY KEY, UNIQUE(actor,request_id));
        CREATE TABLE IF NOT EXISTS dispatched_jobs (
        job_id TEXT PRIMARY KEY REFERENCES jobs(id), batch TEXT NOT NULL REFERENCES workflow_dispatches(batch));
        CREATE INDEX IF NOT EXISTS dispatched_batch ON dispatched_jobs(batch);
        CREATE VIEW IF NOT EXISTS workflow_job_details AS
        SELECT j.*,m.merge_oid,d.revision AS dispatch_oid FROM jobs j
        LEFT JOIN merge_check_jobs c ON c.job_id=j.id LEFT JOIN merge_revisions m ON m.pr_id=c.pr_id
        LEFT JOIN dispatched_jobs a ON a.job_id=j.id LEFT JOIN workflow_dispatches d ON d.batch=a.batch;")
        .execute(pool).await?;
    Ok(())
}

#[derive(Debug, serde::Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManualWorkflow {
    #[schema(pattern = "^[a-fA-F0-9]{32}$")]
    pub request_id: String,
    pub branch: String,
    pub revision: String,
    pub path: String,
}

#[derive(Clone, Copy)]
pub enum WorkflowSource<'a> {
    Direct {
        session: Option<&'a str>,
    },
    RequestedCheck {
        check: &'a CheckSource,
        session: Option<&'a str>,
    },
    Check(&'a CheckSource),
    Manual {
        request: &'a ManualWorkflow,
        batch: &'a str,
        session: &'a str,
    },
}

async fn workflow_access(
    tx: &mut Transaction<'_, Sqlite>,
    run: &str,
    member: Option<&str>,
    session: &str,
) -> Result<String, StoreError> {
    let actor = super::human_session(tx, session, member.is_none()).await?;
    if let Some(user) = member {
        if user != actor {
            return Err(StoreError::Forbidden);
        }
        super::server_access::check_run_server(tx, run, user, None, false).await?;
    }
    Ok(actor)
}

impl Store {
    pub async fn check_workflow_access(
        &self,
        run: &str,
        member: Option<&str>,
        session: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        workflow_access(&mut tx, run, member, session).await?;
        tx.commit().await?;
        Ok(())
    }
}

impl ManualWorkflow {
    // A lost response can be retried even if the branch has since advanced.
    // Recheck the caller's authority before returning any previously stored jobs.
    pub(super) async fn receipt_in(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        run: &str,
        delegated_by: Option<&str>,
        session: &str,
    ) -> Result<Option<Vec<JobRecord>>, StoreError> {
        if self.request_id.len() != 32 || !self.request_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StoreError::InvalidValue("workflow request_id".into()));
        }
        let actor = workflow_access(tx, run, delegated_by, session).await?;
        let previous: Option<(String,bool)> = sqlx::query_as("SELECT batch,run_id=? AND branch=? AND revision=? AND path=? FROM workflow_dispatches WHERE actor=? AND request_id=?")
            .bind(run).bind(&self.branch).bind(&self.revision).bind(&self.path).bind(&actor).bind(&self.request_id).fetch_optional(&mut **tx).await?;
        let Some((batch, same)) = previous else {
            return Ok(None);
        };
        if !same {
            return Err(StoreError::Conflict);
        }
        let items:Vec<JobRecord> = sqlx::query_as("SELECT j.* FROM dispatched_jobs a JOIN workflow_job_details j ON j.id=a.job_id
            WHERE a.batch=? AND (? IS NULL OR j.delegated_by=? AND EXISTS(SELECT 1 FROM authorized_jobs v WHERE v.id=j.id)) ORDER BY a.rowid")
            .bind(&batch).bind(delegated_by).bind(delegated_by).fetch_all(&mut **tx).await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM dispatched_jobs WHERE batch=?")
            .bind(batch)
            .fetch_one(&mut **tx)
            .await?;
        if items.is_empty() || items.len() as i64 != count {
            return Err(StoreError::Forbidden);
        }
        Ok(Some(items))
    }

    pub async fn receipt(
        &self,
        store: &Store,
        run: &str,
        member: Option<&str>,
        session: &str,
    ) -> Result<Option<Vec<JobRecord>>, StoreError> {
        let mut tx = store.pool.begin().await?;
        self.receipt_in(&mut tx, run, member, session).await
    }

    pub(super) async fn record(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        first: &CreateJobInput<'_>,
        batch: &str,
    ) -> Result<(), StoreError> {
        if first.workflow_name != self.path
            || first.trust_level != "presubmit"
            || first.runner_server_id.is_some()
        {
            return Err(StoreError::Forbidden);
        }
        let actor = audit_actor();
        let inserted = sqlx::query(
            "INSERT INTO workflow_dispatches(actor,request_id,run_id,branch,revision,path,batch)
            SELECT ?,?,r.id,p.default_branch,?,?,? FROM runs r JOIN tasks t ON t.id=r.task_id
            JOIN repositories p ON p.id=t.repository_id WHERE r.id=? AND p.default_branch=?",
        )
        .bind(&actor)
        .bind(&self.request_id)
        .bind(&self.revision)
        .bind(&self.path)
        .bind(batch)
        .bind(first.run_id)
        .bind(&self.branch)
        .execute(&mut **tx)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        let event = serde_json::json!({"event":"workflow.requested","trigger":"workflow_dispatch","actor":actor,"run_id":first.run_id,"batch":batch,"request":self});
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(event.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

#[derive(Debug, sqlx::FromRow)]
pub struct PendingCheck {
    pub attempt: String,
    pub run_id: String,
    pub pr_id: String,
    pub source_oid: String,
    pub target_oid: String,
    pub actor: String,
    pub delegated_by: Option<String>,
    pub failures: i64,
    pub merge_oid: Option<String>,
}

#[derive(Serialize)]
pub struct MergeCheck {
    pub attempt: String,
    pub oid: String,
    pub workflow_changed: bool,
}

#[derive(Serialize)]
pub struct CheckSource {
    pub pr_id: String,
    pub edit_revision: i64,
    pub source_oid: String,
    pub target_oid: String,
    pub path: String,
    pub batch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge: Option<MergeCheck>,
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct CheckRun {
    pub id: String,
    pub title: String,
    pub state: String,
}

// Ordinary PRs can attach job history to a Run without becoming managed PRs.
// Never fall back to manual routing for an unrecognized agent branch.
macro_rules! manual_runs {
    ($suffix:literal) => { concat!("SELECT r.id,t.title,r.state FROM forge_pulls p
    JOIN repositories repo ON repo.id=p.repository_id AND repo.default_branch=p.target_branch
    JOIN tasks t ON t.repository_id=p.repository_id JOIN runs r ON r.task_id=t.id
    WHERE p.id=? AND p.state='open' AND p.imported_at IS NULL AND p.source_branch NOT GLOB 'agent/*'
    AND r.state IN (SELECT name FROM run_state_names) ", $suffix) };
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct WorkflowCheck {
    pub job_id: String,
    pub run_id: String,
    pub path: String,
    pub instance: String,
    pub state: String,
    pub attempts: i64,
    pub finished_at: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CheckSnapshot {
    pub dispatch: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<CheckRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<super::pr_watches::Watch>)]
    pub watch: Option<Option<super::pr_watches::Watch>>,
    pub discovery_pending: bool,
    pub items: Vec<WorkflowCheck>,
}

impl CheckSource {
    pub(super) async fn already_queued(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workflow_checks WHERE
            pr_id=? AND source_oid=? AND target_oid=? AND path=?)",
        )
        .bind(&self.pr_id)
        .bind(&self.source_oid)
        .bind(&self.target_oid)
        .bind(&self.path)
        .fetch_one(&mut **tx)
        .await?)
    }

    pub(super) async fn validate(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        first: &CreateJobInput<'_>,
        delegated_by: Option<&str>,
    ) -> Result<(), StoreError> {
        if self.path != first.workflow_name {
            return Err(StoreError::Forbidden);
        }
        let actor = audit_actor();
        if let Some(run) = Store::pr_run(tx, &self.pr_id).await? {
            if run.id != first.run_id {
                return Err(StoreError::Forbidden);
            }
        } else {
            // enqueue_workflow_in has already checked the member's exact worker
            // grant. Recheck the actor and repository under the same write lock.
            if self.merge.is_some()
                || self.publication.is_some()
                || delegated_by.is_some_and(|id| id != actor)
            {
                return Err(StoreError::Forbidden);
            }
            let eligible = sqlx::query(manual_runs!(
                "AND r.id=? AND EXISTS(
                SELECT 1 FROM users WHERE id=? AND kind='human' AND (is_superadmin OR id=?))"
            ))
            .bind(&self.pr_id)
            .bind(first.run_id)
            .bind(&actor)
            .bind(delegated_by)
            .fetch_optional(&mut **tx)
            .await?;
            if eligible.is_none() {
                return Err(StoreError::Forbidden);
            }
        }
        if let Some(merge) = &self.merge {
            if first.trust_level != "postsubmit"
                || delegated_by.is_some()
                || self.publication.is_some()
                || first.runner_server_id.is_some()
            {
                return Err(StoreError::Forbidden);
            }
            let current: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM merge_check_subscriptions s
                JOIN users u ON u.id=s.actor JOIN agent_dispatch a USING(run_id)
                JOIN forge_pulls p ON p.id=s.pr_id JOIN merge_revisions m ON m.pr_id=p.id
                WHERE s.run_id=? AND s.attempt=? AND s.pr_id=? AND s.actor=? AND u.is_superadmin AND u.kind='human'
                AND s.due IS NOT NULL AND a.delegated_by IS NULL AND a.pr_id=p.id
                AND p.imported_at IS NULL AND p.state='merged'
                AND m.source_oid=? AND m.target_oid=? AND m.merge_oid=?)",
            )
            .bind(first.run_id)
            .bind(&merge.attempt)
            .bind(&self.pr_id)
            .bind(&actor)
            .bind(&self.source_oid)
            .bind(&self.target_oid)
            .bind(&merge.oid)
            .fetch_one(&mut **tx)
            .await?;
            if !current {
                return Err(StoreError::Forbidden);
            }
            let duplicate: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM merge_check_jobs WHERE pr_id=? AND path=?)",
            )
            .bind(&self.pr_id)
            .bind(&self.path)
            .fetch_one(&mut **tx)
            .await?;
            if duplicate {
                return Err(StoreError::Conflict);
            }
        } else if first.trust_level != "presubmit" {
            return Err(StoreError::Forbidden);
        }
        if let Some(attempt) = &self.publication {
            // A rework can supersede an event while the server reads Git. Never
            // accept a stale batch or let a member's dispatch become privileged.
            let current: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pending_checks e
                JOIN check_subscriptions s USING(run_id) JOIN agent_dispatch a USING(run_id)
                JOIN users u ON u.id=s.actor JOIN runs r ON r.id=e.run_id
                WHERE e.attempt=? AND e.run_id=? AND e.pr_id=? AND a.pr_id=e.pr_id
                AND e.source_oid=? AND e.target_oid=? AND s.actor=? AND a.delegated_by IS ?
                AND (a.delegated_by=s.actor OR (a.delegated_by IS NULL AND u.is_superadmin))
                AND r.state IN ('Reviewing','Approved') AND a.phase='review')",
            )
            .bind(attempt)
            .bind(first.run_id)
            .bind(&self.pr_id)
            .bind(&self.source_oid)
            .bind(&self.target_oid)
            .bind(&actor)
            .bind(delegated_by)
            .fetch_one(&mut **tx)
            .await?;
            if !current {
                return Err(StoreError::Forbidden);
            }
        }
        // Deduplicate by definition even when a newer parser expands a matrix
        // to a completely different set of instance names after a restart.
        if self.merge.is_none() && self.already_queued(tx).await? {
            return Err(StoreError::Conflict);
        }
        let (trigger, state) = if self.merge.is_some() {
            ("jewel.merged", "merged")
        } else {
            ("pull_request", "open")
        };
        let event = serde_json::json!({"event":"workflow.requested","trigger":trigger,"actor":actor,"run_id":first.run_id,"check":self});
        let inserted=sqlx::query("INSERT INTO audit_log(event) SELECT ? FROM forge_pulls WHERE id=? AND state=? AND edit_revision=? AND imported_at IS NULL")
            .bind(event.to_string()).bind(&self.pr_id).bind(state).bind(self.edit_revision).execute(&mut **tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    pub(super) async fn attach(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        key: &str,
    ) -> Result<(), StoreError> {
        let instance = key
            .strip_prefix(&self.batch)
            .and_then(|k| k.strip_prefix(':'))
            .ok_or_else(|| StoreError::InvalidValue("workflow batch".into()))?;
        let inserted = if self.merge.is_some() {
            sqlx::query("INSERT INTO merge_check_jobs(job_id,pr_id,path,instance) VALUES(?,?,?,?) ON CONFLICT DO NOTHING")
                .bind(id).bind(&self.pr_id).bind(&self.path).bind(instance).execute(&mut **tx).await?
        } else {
            sqlx::query("INSERT INTO workflow_checks(job_id,pr_id,source_oid,target_oid,path,instance) VALUES(?,?,?,?,?,?) ON CONFLICT DO NOTHING")
                .bind(id).bind(&self.pr_id).bind(&self.source_oid).bind(&self.target_oid).bind(&self.path).bind(instance).execute(&mut **tx).await?
        };
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        if let Some(merge) = self.merge.as_ref().filter(|m| !m.workflow_changed) {
            let job = instance.split('[').next().unwrap_or_default();
            // A grant is scoped to exactly one initial target commit, workflow
            // and run. A changed target or workflow always runs without values.
            sqlx::query(
                "INSERT INTO trusted_jobs(job_id,run_id,job,attempt,source_oid,merge_oid)
                SELECT j.id,j.run_id,?1,?2,?3,?4 FROM jobs j JOIN live_workflow_grants g USING(run_id)
                WHERE j.id=?5 AND g.revision=?6 AND g.path=j.workflow_name
                AND EXISTS(SELECT 1 FROM workflow_bindings b WHERE b.run_id=j.run_id AND b.job=?1)",
            )
            .bind(job)
            .bind(&merge.attempt)
            .bind(&self.source_oid)
            .bind(&merge.oid)
            .bind(id)
            .bind(&self.target_oid)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
}

impl Store {
    pub async fn pending_checks(&self) -> Result<Vec<PendingCheck>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT e.attempt,e.run_id,e.pr_id,e.source_oid,e.target_oid,e.failures,e.due,s.actor,a.delegated_by,NULL AS merge_oid FROM pending_checks e
            JOIN check_subscriptions s USING(run_id) JOIN agent_dispatch a USING(run_id)
            WHERE e.due<=CURRENT_TIMESTAMP
            UNION ALL SELECT s.attempt,s.run_id,s.pr_id,m.source_oid,m.target_oid,s.failures,s.due,s.actor,NULL,m.merge_oid
            FROM merge_check_subscriptions s JOIN merge_revisions m USING(pr_id)
            WHERE s.due<=CURRENT_TIMESTAMP ORDER BY due,attempt LIMIT 8",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// A receipt only consumes the attempt it observed. An interrupted sweep
    /// may revisit a committed graph; the definition key makes that harmless.
    pub async fn finish_check_event(
        &self,
        event: &PendingCheck,
        outcome: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let merged = event.merge_oid.is_some();
        let backoff = if merged {
            "UPDATE merge_check_subscriptions SET failures=failures+1,
            due=datetime('now','+'||(1 << failures)||' seconds') WHERE attempt=? AND failures=? AND failures<5 AND due IS NOT NULL"
        } else {
            "UPDATE pending_checks SET failures=failures+1,
            due=datetime('now','+'||(1 << failures)||' seconds') WHERE attempt=? AND failures=? AND failures<5"
        };
        if outcome == "unavailable"
            && sqlx::query(backoff)
                .bind(&event.attempt)
                .bind(event.failures)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                == 1
        {
            tx.commit().await?;
            return Ok(());
        }
        let consume = if merged {
            sqlx::query("UPDATE merge_check_subscriptions SET due=NULL,outcome=? WHERE due IS NOT NULL AND attempt=? AND failures=?").bind(outcome)
        } else {
            sqlx::query("DELETE FROM pending_checks WHERE attempt=? AND failures=?")
        };
        if consume
            .bind(&event.attempt)
            .bind(event.failures)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1
        {
            let mut receipt = serde_json::json!({"event":"workflow.discovery","actor":event.actor,
                "run_id":event.run_id,"pr_id":event.pr_id,
                "source_oid":event.source_oid,"target_oid":event.target_oid,"outcome":outcome});
            if let Some(oid) = &event.merge_oid {
                receipt["trigger"] = "jewel.merged".into();
                receipt["merge_attempt"] = event.attempt.clone().into();
                receipt["merge_oid"] = oid.clone().into();
            } else {
                receipt["trigger"] = "pull_request".into();
                receipt["publication"] = event.attempt.clone().into();
            }
            sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
                .bind(receipt.to_string())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn check_pr_reader(
        tx: &mut Transaction<'_, Sqlite>,
        pr: &str,
        session: Option<&str>,
    ) -> Result<Operator, StoreError> {
        let operator = Operator::resolve(tx, session).await?;
        if let Some(user) = operator.member() {
            sqlx::query("SELECT 1 FROM forge_pulls p JOIN users u ON u.username=p.repository_owner
                WHERE p.id=? AND u.id=? AND NOT EXISTS(SELECT 1 FROM organizations WHERE slug=u.username)")
                .bind(pr).bind(user).fetch_optional(&mut **tx).await?.ok_or(StoreError::Forbidden)?;
        } else {
            sqlx::query("SELECT 1 FROM pull_requests WHERE id=?")
                .bind(pr)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        }
        Ok(operator)
    }

    /// Advisory only. Enqueue repeats both checks under its write lock.
    async fn workflow_check_access(
        tx: &mut Transaction<'_, Sqlite>,
        pr: &str,
        member: Option<&str>,
        human: bool,
        results_only: bool,
    ) -> Result<(&'static str, Vec<CheckRun>), StoreError> {
        let Some(run) = Self::pr_run(tx, pr).await? else {
            if !human {
                return Ok(("unlinked", vec![]));
            }
            let mut runs: Vec<CheckRun> =
                sqlx::query_as(manual_runs!("ORDER BY r.created_at DESC,r.id DESC LIMIT ?"))
                    .bind(pr)
                    .bind(if results_only { 1 } else { 50 })
                    .fetch_all(&mut **tx)
                    .await?;
            let Some(first) = runs.first() else {
                return Ok(("unlinked", vec![]));
            };
            // All options belong to the same repository; worker grants are
            // per user/server, never per individual Run.
            if let Some(user) = member {
                match super::server_access::check_run_server(tx, &first.id, user, None, false).await
                {
                    Err(StoreError::Forbidden) => return Ok(("forbidden", vec![])),
                    result => result?,
                }
            }
            if results_only {
                runs.clear();
            }
            return Ok(("select_run", runs));
        };
        if let Some(user) = member {
            match super::server_access::check_run_server(tx, &run.id, user, None, false).await {
                Err(StoreError::Forbidden) => return Ok(("forbidden", vec![])),
                result => result?,
            }
        }
        Ok(("available", vec![]))
    }

    pub async fn workflow_checks(
        &self,
        snapshot: &super::PullRequestRecord,
        source: &str,
        target: &str,
        session: Option<&str>,
        results_only: bool,
    ) -> Result<CheckSnapshot, StoreError> {
        // Read both sides of the handoff from one snapshot. A poll must not
        // see the old empty job list and then miss the just-consumed event.
        let mut tx = self.pool.begin().await?;
        let pr = &snapshot.id;
        let operator = Self::check_pr_reader(&mut tx, pr, session).await?;
        let member = operator.member();
        // Git discovery can take time. Never attach its results to an edited or closed PR.
        sqlx::query(
            "SELECT 1 FROM pull_requests WHERE id=? AND repository_id=? AND edit_revision=?
            AND state=? AND source_branch=? AND target_branch=?",
        )
        .bind(pr)
        .bind(&snapshot.repository_id)
        .bind(snapshot.edit_revision)
        .bind(&snapshot.state)
        .bind(&snapshot.source_branch)
        .bind(&snapshot.target_branch)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::PullRequestChanged)?;
        let open = snapshot.state == "open";
        let (dispatch, runs) = if open {
            Self::workflow_check_access(&mut tx, pr, member, session.is_some(), results_only)
                .await?
        } else {
            ("closed", vec![])
        };
        let watch = if dispatch == "select_run" {
            Some(Self::pr_watch_in(&mut tx, pr).await?)
        } else {
            None
        };
        let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_checks e
            JOIN agent_dispatch a USING(run_id) WHERE e.pr_id=? AND e.source_oid=? AND e.target_oid=?
            AND (? IS NULL OR (a.delegated_by=? AND EXISTS(SELECT 1 FROM authorized_run_servers g
                WHERE g.run_id=e.run_id AND g.user_id=a.delegated_by AND g.can_use))))")
            .bind(pr).bind(source).bind(target).bind(member).bind(member).fetch_one(&mut *tx).await?;
        let checks = sqlx::query_as("SELECT c.job_id,j.run_id,c.path,c.instance,j.state,j.attempts,j.finished_at
            FROM workflow_checks c JOIN jobs j ON j.id=c.job_id WHERE c.pr_id=? AND c.source_oid=? AND c.target_oid=?
            AND (? IS NULL OR EXISTS(SELECT 1 FROM authorized_jobs a WHERE a.id=j.id AND a.delegated_by=?))
            ORDER BY c.path,c.rowid").bind(pr).bind(source).bind(target).bind(member).bind(member).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(CheckSnapshot {
            dispatch,
            runs,
            watch,
            discovery_pending: open && pending,
            items: checks,
        })
    }

    pub(super) async fn is_workflow_check_in(
        tx: &mut Transaction<'_, Sqlite>,
        job: &str,
    ) -> Result<bool, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_checks WHERE job_id=?1
                UNION ALL SELECT 1 FROM merge_check_jobs WHERE job_id=?1
                UNION ALL SELECT 1 FROM trusted_jobs WHERE job_id=?1
                UNION ALL SELECT 1 FROM dispatched_jobs WHERE job_id=?1
                UNION ALL SELECT 1 FROM jobs WHERE id=?1 AND (run_oid IS NOT NULL OR schedule_oid IS NOT NULL OR push_oid IS NOT NULL))")
                .bind(job)
                .fetch_one(&mut **tx)
                .await?,
        )
    }
}
