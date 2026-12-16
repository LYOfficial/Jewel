// SPDX-License-Identifier: GPL-3.0-or-later
//! Operator actions are fenced by the version displayed to the operator.
use super::{audit_actor, validate_job_commands, AuthUserRecord, JobRecord, Store, StoreError};
use serde_json::json;

#[derive(Clone, Copy)]
pub enum JobAction {
    Cancel,
    Retry { force: bool },
}

impl Store {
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
            .fetch_one(&mut *tx)
            .await?;
            if !allowed {
                return Err(StoreError::Forbidden);
            }
        }
        let current: JobRecord = sqlx::query_as("SELECT * FROM jobs WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        let stale = || StoreError::InvalidTransition("job changed or workflow timeout".into());
        if expected_version != current.state_version {
            return Err(stale());
        }
        if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM trusted_jobs WHERE job_id=?)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
        {
            let actor = super::schedules::admin(&mut tx).await?;
            if !session.is_some_and(|s| s.user.id == actor && s.is_superadmin) {
                return Err(StoreError::Forbidden);
            }
            if matches!(action, JobAction::Retry { .. })
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM live_trusted_jobs WHERE job_id=?)",
                )
                .bind(id)
                .fetch_one(&mut *tx)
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
            ).bind(id).execute(&mut *tx).await?),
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
                     WHERE id=? AND (workflow_deadline IS NULL OR workflow_deadline>unixepoch())",
                ).bind(jewel_core::MAX_WORKFLOW_MINUTES * 60).bind(id).execute(&mut *tx).await?;
                (if force { "job.retry.force" } else { "job.retry" }, changed)
            }
        };
        if changed.rows_affected() != 1 {
            return Err(stale());
        }
        let job: JobRecord = sqlx::query_as("SELECT * FROM workflow_job_details WHERE id=?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let event = json!({"kind":kind,"actor":audit_actor(),"job_id":id,"run_id":job.run_id,
            "from":current.state,"to":job.state,"attempt":job.attempts,"state_version":job.state_version});
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(event.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(job)
    }
}
