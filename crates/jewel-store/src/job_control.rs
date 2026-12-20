// SPDX-License-Identifier: GPL-3.0-or-later
//! Operator actions are fenced by the version displayed to the operator.
use super::{
    audit_actor, hash_token, session_admin, validate_job_commands, JobRecord, Store, StoreError,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, Transaction};

#[derive(Deserialize, Serialize, Debug, PartialEq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct JobVersion {
    pub id: String,
    pub state_version: i64,
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct GroupMember {
    id: String,
    job_key: String,
    state: String,
    state_version: i64,
    attempts: i64,
    max_attempts: i64,
    trusted: bool,
    #[serde(skip)]
    allowed: bool,
    #[serde(skip)]
    live: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RetryGroup {
    #[schema(min_items = 2, max_items = 256)]
    pub expected: Vec<JobVersion>,
    #[schema(min_items = 1, max_items = 256)]
    pub targets: Vec<GroupMember>,
}

fn stale() -> StoreError {
    StoreError::InvalidTransition("job changed or workflow timeout".into())
}

// Resolve the caller once per transaction, never from the middleware snapshot.
pub(super) enum Operator {
    Automation,
    Admin,
    Member(String),
}

/// Streams and queued operations outlive the request task. Pin the identity,
/// never a bearer or a role.
#[derive(Clone)]
pub struct ReplayReader {
    actor: String,
    token_hash: Option<String>,
}

impl ReplayReader {
    pub(super) fn session_hash(&self) -> Result<&str, StoreError> {
        self.token_hash.as_deref().ok_or(StoreError::Forbidden)
    }

    pub fn actor(&self) -> &str {
        &self.actor
    }

    pub(super) async fn controller(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        run: &str,
    ) -> Result<(), StoreError> {
        match self.operator(tx).await? {
            Operator::Admin => Ok(()),
            Operator::Member(id) if Store::dispatch_owner_in(tx, run, &id).await? => Ok(()),
            _ => Err(StoreError::Forbidden),
        }
    }

    pub fn capture(session: Option<&str>) -> Result<Self, StoreError> {
        let actor = audit_actor();
        if session.is_none() && actor != "api-token" && !(cfg!(test) && actor == "system") {
            return Err(StoreError::Forbidden);
        }
        Ok(Self {
            actor,
            token_hash: session.map(hash_token),
        })
    }

    pub(super) async fn operator(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
    ) -> Result<Operator, StoreError> {
        let Some(hash) = &self.token_hash else {
            return Ok(Operator::Automation);
        };
        Ok(if session_admin(tx, &self.actor, hash).await? {
            Operator::Admin
        } else {
            Operator::Member(self.actor.clone())
        })
    }

    pub(super) async fn check_job(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
    ) -> Result<Operator, StoreError> {
        let operator = self.operator(tx).await?;
        if operator.member().is_some() {
            operator.check(tx, id).await?;
        } else {
            sqlx::query("SELECT 1 FROM jobs WHERE id=?")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        }
        Ok(operator)
    }

    pub(super) async fn check_run(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
    ) -> Result<Operator, StoreError> {
        let operator = self.operator(tx).await?;
        if let Some(user) = operator.member() {
            sqlx::query("SELECT 1 FROM personal_runs WHERE run_id=? AND user_id=?")
                .bind(id)
                .bind(user)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::Forbidden)?;
        } else {
            sqlx::query("SELECT 1 FROM runs WHERE id=?")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        }
        Ok(operator)
    }
}

impl Operator {
    pub(super) async fn resolve(
        tx: &mut Transaction<'_, Sqlite>,
        session: Option<&str>,
    ) -> Result<Self, StoreError> {
        ReplayReader::capture(session)?.operator(tx).await
    }

    pub(super) fn member(&self) -> Option<&str> {
        match self {
            Self::Member(id) => Some(id),
            _ => None,
        }
    }

    pub(super) async fn check(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
    ) -> Result<(), StoreError> {
        if let Some(user) = self.member() {
            let allowed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM authorized_jobs WHERE id=? AND delegated_by=?)",
            )
            .bind(id)
            .bind(user)
            .fetch_one(&mut **tx)
            .await?;
            if !allowed {
                return Err(StoreError::Forbidden);
            }
        }
        Ok(())
    }
}

// Read every member, including the ones we will leave running or skip. Filtering
// invisible rows would turn a partial view into authority over a whole graph.
async fn group_in(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    operator: &Operator,
) -> Result<RetryGroup, StoreError> {
    let members: Vec<GroupMember> = sqlx::query_as(
        "SELECT j.id,j.job_key,j.state,j.state_version,j.attempts,j.max_attempts,
            x.job_id IS NOT NULL AS trusted,
            (EXISTS(SELECT 1 FROM authorized_jobs a WHERE a.id=j.id) AND
                (?2 IS NULL OR j.delegated_by IS ?2)) AS allowed,
            (j.workflow_deadline>unixepoch() AND (j.auto_assign OR NOT EXISTS(
                SELECT 1 FROM servers WHERE id=j.runner_server_id AND status IN ('revoking','revoked')))
             AND NOT EXISTS(SELECT 1 FROM switching_runs WHERE id=j.run_id)
             AND NOT EXISTS(SELECT 1 FROM stale_default_checkouts WHERE id=j.id)
             AND (x.job_id IS NULL OR EXISTS(
                SELECT 1 FROM live_trusted_jobs l WHERE l.job_id=j.id))) AS live
         FROM jobs j LEFT JOIN trusted_jobs x ON x.job_id=j.id
         WHERE j.graph_id=(SELECT graph_id FROM jobs WHERE id=?1) ORDER BY j.id LIMIT 257",
    )
    .bind(id)
    .bind(operator.member())
    .fetch_all(&mut **tx)
    .await?;
    if members.iter().any(|j| !j.allowed) {
        return Err(StoreError::Forbidden);
    }
    if members.iter().any(|j| j.trusted) && !matches!(operator, Operator::Admin) {
        return Err(StoreError::Forbidden);
    }
    if !(2..=256).contains(&members.len()) || members.iter().any(|j| !j.live) {
        return Err(stale());
    }
    let expected = members
        .iter()
        .map(|j| JobVersion {
            id: j.id.clone(),
            state_version: j.state_version,
        })
        .collect();
    let targets: Vec<_> = members
        .into_iter()
        .filter(|j| matches!(j.state.as_str(), "failed" | "cancelled"))
        .collect();
    if !targets.iter().any(|j| j.id == id) {
        return Err(stale());
    }
    Ok(RetryGroup { expected, targets })
}

#[derive(Clone, Copy)]
pub enum JobAction {
    Cancel,
    Retry { force: bool },
}

struct ManualClaim<'a> {
    reader: &'a ReplayReader,
    expected_version: Option<i64>,
}

impl Store {
    /// Background dispatch uses the committed plan, never a caller override.
    pub async fn claim_job(&self, id: &str) -> Result<JobRecord, StoreError> {
        self.claim_job_for(id, None).await
    }

    pub async fn claim_manual_job(
        &self,
        id: &str,
        expected_version: Option<i64>,
        reader: &ReplayReader,
    ) -> Result<JobRecord, StoreError> {
        self.claim_job_for(
            id,
            Some(ManualClaim {
                reader,
                expected_version,
            }),
        )
        .await
    }

    // Check the caller, plan, dependencies and capacity under the same write
    // lock as the attempt and audit. No SQLite lock spans worker I/O.
    async fn claim_job_for(
        &self,
        id: &str,
        manual: Option<ManualClaim<'_>>,
    ) -> Result<JobRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(request) = &manual {
            request
                .reader
                .operator(&mut tx)
                .await?
                .check(&mut tx, id)
                .await?;
        }
        let current: JobRecord = sqlx::query_as("SELECT * FROM jobs WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        if current.state != "queued" {
            return Err(StoreError::Conflict);
        }
        if let Some(request) = &manual {
            if current.workflow_name == "Jewel required"
                && current.job_key == format!("required-{id}")
            {
                return Err(StoreError::InvalidTransition(
                    "platform check: use /retest on the PR".into(),
                ));
            }
            if Self::is_workflow_check_in(&mut tx, id).await? {
                return Err(StoreError::InvalidTransition(
                    "repository checks use the committed plan".into(),
                ));
            }
            if request
                .expected_version
                .ok_or(StoreError::JobVersionRequired)?
                != current.state_version
            {
                return Err(stale());
            }
        }
        validate_job_commands(&current.commands)?;
        if current.attempts >= current.max_attempts {
            return Err(StoreError::InvalidTransition(
                "job retry budget exhausted".into(),
            ));
        }
        let (blocked, worker): (bool, Option<String>) =
            sqlx::query_as("SELECT blocked,worker FROM job_dispatch_v10 WHERE id=?")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if blocked {
            return Err(StoreError::InvalidTransition(
                "job dependencies have not succeeded".into(),
            ));
        }
        let worker = worker.ok_or(StoreError::Conflict)?;
        if self.max_parallel_per_workflow != 0 {
            // Queue selection is a snapshot. Recheck under BEGIN IMMEDIATE for both claim paths.
            let running: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM jobs WHERE state='running'
                 AND graph_id=(SELECT nullif(graph_id,'') FROM jobs WHERE id=?)",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            if running >= i64::from(self.max_parallel_per_workflow) {
                return Err(StoreError::Conflict);
            }
        }
        let job: JobRecord = sqlx::query_as(
            "UPDATE jobs SET runner_server_id=?, state = 'running', attempts = attempts + 1, state_version=state_version+1, error = NULL,
                started_at = COALESCE(started_at, CURRENT_TIMESTAMP), heartbeat_at = CURRENT_TIMESTAMP,
                attempt_deadline=min(workflow_deadline,unixepoch()+timeout_minutes*60)
             WHERE id = ? AND state = 'queued' AND workflow_deadline>unixepoch() RETURNING *",
        )
        .bind(worker)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?.ok_or(StoreError::Conflict)?;
        super::job_attempts::record(&mut tx, &job).await?;
        if let Some(request) = manual {
            super::schedules::audit(
                &mut tx,
                json!({"kind":"job.execute","actor":request.reader.actor,
                "job_id":id,"run_id":job.run_id,"server_id":job.runner_server_id,
                "attempt":job.attempts,"state_version":job.state_version}),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(job)
    }

    pub async fn job_detail(
        &self,
        id: &str,
        session: Option<&str>,
    ) -> Result<JobRecord, StoreError> {
        self.read_job(id, &ReplayReader::capture(session)?).await
    }

    pub async fn read_job(&self, id: &str, reader: &ReplayReader) -> Result<JobRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        reader.operator(&mut tx).await?.check(&mut tx, id).await?;
        let job = sqlx::query_as("SELECT * FROM workflow_job_details WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        tx.commit().await?;
        Ok(job)
    }

    pub async fn preview_group_retry(
        &self,
        id: &str,
        session: Option<&str>,
    ) -> Result<RetryGroup, StoreError> {
        let mut tx = self.pool.begin().await?;
        let operator = Operator::resolve(&mut tx, session).await?;
        let group = group_in(&mut tx, id, &operator).await?;
        tx.commit().await?;
        Ok(group)
    }

    pub async fn retry_group(
        &self,
        id: &str,
        expected: &[JobVersion],
        target_ids: Option<&[String]>,
        session: Option<&str>,
    ) -> Result<Vec<JobVersion>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let operator = Operator::resolve(&mut tx, session).await?;
        let group = group_in(&mut tx, id, &operator).await?;
        if expected != group.expected
            || target_ids.is_some_and(|ids| ids.iter().ne(group.targets.iter().map(|j| &j.id)))
            || group.targets.iter().any(|j| j.attempts >= j.max_attempts)
        {
            return Err(stale());
        }
        let mut queued = Vec::with_capacity(group.targets.len());
        for target in group.targets {
            let job = Self::control_job_in(
                &mut tx,
                &target.id,
                JobAction::Retry { force: false },
                target.state_version,
                &operator,
            )
            .await?;
            queued.push(JobVersion {
                id: job.id,
                state_version: job.state_version,
            });
        }
        super::schedules::audit(
            &mut tx,
            json!({"kind":"workflow.retry","actor":audit_actor(),"job_id":id,"queued":queued}),
        )
        .await?;
        tx.commit().await?;
        Ok(queued)
    }

    #[cfg(test)]
    pub(super) async fn cancel_job(&self, id: &str) -> Result<JobRecord, StoreError> {
        let version = self.job(id).await?.state_version;
        self.control_job(id, JobAction::Cancel, version, None).await
    }

    #[cfg(test)]
    pub(super) async fn retry_job(&self, id: &str) -> Result<JobRecord, StoreError> {
        let version = self.job(id).await?.state_version;
        self.control_job(id, JobAction::Retry { force: false }, version, None)
            .await
    }

    pub async fn control_job(
        &self,
        id: &str,
        action: JobAction,
        expected_version: i64,
        session: Option<&str>,
    ) -> Result<JobRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let operator = Operator::resolve(&mut tx, session).await?;
        let job = Self::control_job_in(&mut tx, id, action, expected_version, &operator).await?;
        tx.commit().await?;
        Ok(job)
    }

    async fn control_job_in(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        action: JobAction,
        expected_version: i64,
        operator: &Operator,
    ) -> Result<JobRecord, StoreError> {
        // The worker may have been assigned or revoked since route authorization.
        operator.check(tx, id).await?;
        let current: JobRecord = sqlx::query_as("SELECT * FROM jobs WHERE id=?")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        if expected_version != current.state_version {
            return Err(stale());
        }
        if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM trusted_jobs WHERE job_id=?)")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?
        {
            if !matches!(operator, Operator::Admin) {
                return Err(StoreError::Forbidden);
            }
            if matches!(action, JobAction::Retry { .. })
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM live_trusted_jobs WHERE job_id=?)",
                )
                .bind(id)
                .fetch_one(&mut **tx)
                .await?
            {
                return Err(stale());
            }
        }
        let (kind, changed) = match action {
            JobAction::Cancel => ("job.cancelled", sqlx::query(
                "UPDATE jobs SET state='cancelled',error='cancelled by operator',finished_at=CURRENT_TIMESTAMP,heartbeat_at=NULL
                 WHERE id=? AND state IN ('queued','running') AND workflow_deadline>unixepoch()
                 AND (state='queued' OR attempt_deadline>unixepoch())",
            ).bind(id).execute(&mut **tx).await?),
            JobAction::Retry { force } => {
                if current.workflow_name == "Jewel required" && current.job_key == format!("required-{id}") {
                    return Err(StoreError::InvalidTransition("platform check: use /retest on the PR".into()));
                }
                if !matches!(current.state.as_str(), "failed" | "cancelled") || current.attempts >= current.max_attempts {
                    return Err(stale());
                }
                validate_job_commands(&current.commands)?;
                // Only pre-migration terminal jobs lack a workflow deadline.
                let changed = sqlx::query(
                    "UPDATE jobs SET state='queued',error=NULL,finished_at=NULL,heartbeat_at=NULL,attempt_deadline=NULL,
                     workflow_deadline=coalesce(workflow_deadline,unixepoch()+?)
                      WHERE id=? AND (workflow_deadline IS NULL OR workflow_deadline>unixepoch())
                      AND NOT EXISTS(SELECT 1 FROM switching_runs WHERE id=jobs.run_id)
                      AND NOT EXISTS(SELECT 1 FROM stale_default_checkouts WHERE id=jobs.id)
                      AND (auto_assign OR NOT EXISTS(SELECT 1 FROM servers WHERE id=jobs.runner_server_id AND status IN ('revoking','revoked')))",
                ).bind(jewel_core::MAX_WORKFLOW_MINUTES * 60).bind(id).execute(&mut **tx).await?;
                (if force { "job.retry.force" } else { "job.retry" }, changed)
            }
        };
        if changed.rows_affected() != 1 {
            return Err(stale());
        }
        let job: JobRecord = sqlx::query_as("SELECT * FROM workflow_job_details WHERE id=?")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
        let event = json!({"kind":kind,"actor":audit_actor(),"job_id":id,"run_id":job.run_id,
            "from":current.state,"to":job.state,"attempt":job.attempts,"state_version":job.state_version});
        super::schedules::audit(tx, event).await?;
        Ok(job)
    }
}
