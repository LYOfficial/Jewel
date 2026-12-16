// SPDX-License-Identifier: GPL-3.0-or-later
//! Operator actions are fenced by the version displayed to the operator.
use super::{audit_actor, validate_job_commands, AuthUserRecord, JobRecord, Store, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, Transaction};

#[derive(Deserialize, Serialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct JobVersion {
    pub id: String,
    pub state_version: i64,
}

#[derive(Serialize, sqlx::FromRow)]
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

#[derive(Serialize)]
pub struct RetryGroup {
    pub expected: Vec<JobVersion>,
    pub targets: Vec<GroupMember>,
}

fn stale() -> StoreError {
    StoreError::InvalidTransition("job changed or workflow timeout".into())
}

// Read every member, including the ones we will leave running or skip. Filtering
// invisible rows would turn a partial view into authority over a whole graph.
async fn group_in(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    session: Option<&AuthUserRecord>,
) -> Result<RetryGroup, StoreError> {
    let members: Vec<GroupMember> = sqlx::query_as(
        "SELECT j.id,j.job_key,j.state,j.state_version,j.attempts,j.max_attempts,
            x.job_id IS NOT NULL AS trusted,
            (EXISTS(SELECT 1 FROM authorized_jobs a WHERE a.id=j.id) AND
                (?2 IS NULL OR EXISTS(SELECT 1 FROM users WHERE id=?2 AND is_superadmin AND ?3)
                 OR j.delegated_by IS ?2)) AS allowed,
            (j.workflow_deadline>unixepoch() AND (j.auto_assign OR NOT EXISTS(
                SELECT 1 FROM servers WHERE id=j.runner_server_id AND status IN ('revoking','revoked')))
             AND (x.job_id IS NULL OR EXISTS(
                SELECT 1 FROM live_trusted_jobs l WHERE l.job_id=j.id))) AS live
         FROM jobs j LEFT JOIN trusted_jobs x ON x.job_id=j.id
         WHERE j.graph_id=(SELECT graph_id FROM jobs WHERE id=?1) ORDER BY j.id LIMIT 257",
    )
    .bind(id)
    .bind(session.map(|s| &s.user.id))
    .bind(session.is_some_and(|s| s.is_superadmin))
    .fetch_all(&mut **tx)
    .await?;
    if members.iter().any(|j| !j.allowed) {
        return Err(StoreError::Forbidden);
    }
    if members.iter().any(|j| j.trusted) {
        let actor = super::schedules::admin(tx).await?;
        if !session.is_some_and(|s| s.is_superadmin && s.user.id == actor) {
            return Err(StoreError::Forbidden);
        }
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

impl Store {
    pub async fn preview_group_retry(
        &self,
        id: &str,
        session: Option<&AuthUserRecord>,
    ) -> Result<RetryGroup, StoreError> {
        let mut tx = self.pool.begin().await?;
        let group = group_in(&mut tx, id, session).await?;
        tx.commit().await?;
        Ok(group)
    }

    pub async fn retry_group(
        &self,
        id: &str,
        expected: &[JobVersion],
        session: Option<&AuthUserRecord>,
    ) -> Result<Vec<JobVersion>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let group = group_in(&mut tx, id, session).await?;
        if expected != group.expected || group.targets.iter().any(|j| j.attempts >= j.max_attempts)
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
                session,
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
        session: Option<&AuthUserRecord>,
    ) -> Result<JobRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let job = Self::control_job_in(&mut tx, id, action, expected_version, session).await?;
        tx.commit().await?;
        Ok(job)
    }

    async fn control_job_in(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        action: JobAction,
        expected_version: i64,
        session: Option<&AuthUserRecord>,
    ) -> Result<JobRecord, StoreError> {
        // The worker may have been assigned or revoked since route authorization.
        if let Some(user) = session {
            let allowed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND is_superadmin AND ?)
                 OR EXISTS(SELECT 1 FROM authorized_jobs WHERE id=? AND delegated_by=?)",
            )
            .bind(&user.user.id)
            .bind(user.is_superadmin)
            .bind(id)
            .bind(&user.user.id)
            .fetch_one(&mut **tx)
            .await?;
            if !allowed {
                return Err(StoreError::Forbidden);
            }
        }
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
            let actor = super::schedules::admin(tx).await?;
            if !session.is_some_and(|s| s.user.id == actor && s.is_superadmin) {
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
