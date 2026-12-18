// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve the original caller, state and control rights against one snapshot.
use super::{
    job_control::Operator, CreateTaskInput, RunRecord, Store, StoreError, TakeoverPreview,
    TaskRecord,
};
use jewel_core::RunState;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use utoipa::ToSchema;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runs') WHERE name='state_version')",
    )
    .fetch_one(pool)
    .await?
    {
        sqlx::query("ALTER TABLE runs ADD COLUMN state_version INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }
    // Include background transitions, but not heartbeats, logs or progress events.
    sqlx::query(
        "CREATE TRIGGER IF NOT EXISTS advance_run_version AFTER UPDATE OF state ON runs
        WHEN NEW.state != OLD.state BEGIN
        UPDATE runs SET state_version=OLD.state_version+1 WHERE id=NEW.id; END",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Serialize, ToSchema)]
pub struct RunDetail {
    #[serde(flatten)]
    pub run: RunRecord,
    pub can_control: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_resume: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub takeover_preview: Option<TakeoverPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<GuidanceTargets>,
}

#[derive(Serialize, ToSchema)]
pub struct GuidanceTargets {
    pub attempt: String,
    pub roles: Vec<String>,
}

#[derive(Debug, Deserialize, Default, ToSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WorkflowAction {
    #[default]
    Advance,
    Approve,
    RequestChanges,
    ResolveConflict,
    FailHealth,
    Rollback,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum RunWorkflowReceipt {
    Advanced(RunRecord),
    RolledBack {
        run: RunRecord,
        follow_up_task: Box<TaskRecord>,
    },
}

impl WorkflowAction {
    fn target(
        &self,
        state: &str,
        policy: &str,
        human_approved: bool,
        healthy: bool,
    ) -> Result<(RunState, &'static str), StoreError> {
        use WorkflowAction::*;
        Ok(match (self, state) {
            (Advance, "Created") => (RunState::Queued, "workflow queued"),
            (Advance, "Queued") => (RunState::Planning, "workflow planning"),
            (Advance, "Planning") => (RunState::Working, "agent started"),
            (Advance, "Working") => (RunState::PrCreated, "pull request created"),
            (Advance, "PrCreated") => (RunState::Reviewing, "review started"),
            (Advance, "Rework") => (RunState::Working, "agent resumed rework"),
            (Advance, "Reviewing") => {
                return Err(StoreError::InvalidValue(
                    "review approval requires the approve action".into(),
                ))
            }
            (Advance, "Approved")
                if matches!(policy, "human_required" | "agent_plus_human") && !human_approved =>
            {
                return Err(StoreError::InvalidValue(
                    "human approval is required before merge".into(),
                ));
            }
            (Advance, "Approved") => (RunState::Merging, "merge started"),
            (Advance, "Merging") => (RunState::Merged, "merged atomically"),
            (Advance, "Merged") => (RunState::Deploying, "deployment started"),
            (Advance, "Deploying") => (RunState::Verifying, "health check started"),
            (Advance, "Verifying") if healthy => (RunState::Succeeded, "health check passed"),
            (Advance | FailHealth, "Verifying") => (RunState::VerifyFailed, "health check failed"),
            (Advance | Rollback, "VerifyFailed") => (RunState::RollingBack, "rollback started"),
            (Advance, "RollingBack") => (RunState::RolledBack, "rollback completed"),
            (Advance, _) => {
                return Err(StoreError::InvalidTransition(
                    "workflow cannot advance from the current state".into(),
                ))
            }
            (Approve, "Reviewing") => (RunState::Approved, "review approved"),
            (RequestChanges, "Reviewing") => (RunState::Rework, "review requested changes"),
            (ResolveConflict, "MergeConflict") => {
                (RunState::Rework, "conflict resolution requested")
            }
            _ => {
                return Err(StoreError::InvalidValue(
                    "workflow action or current state".into(),
                ))
            }
        })
    }
}

impl Store {
    pub async fn run_detail(
        &self,
        id: &str,
        session: Option<&str>,
    ) -> Result<RunDetail, StoreError> {
        let mut tx = self.pool.begin().await?;
        let operator = super::ReplayReader::capture(session)?
            .check_run(&mut tx, id)
            .await?;
        let run = Self::run_in(&mut tx, id).await?;
        let allowed = match operator.member() {
            Some(user) => Self::dispatch_owner_in(&mut tx, id, user).await?,
            None => true,
        };
        let can_control = allowed && Self::allows_control_in(&mut tx, &run).await?;
        let can_resume = if run.state == "Paused" {
            Some(can_control && Self::can_resume_in(&mut tx, id).await?)
        } else {
            None
        };
        let interactive = can_control && session.is_some();
        let takeover_preview = if interactive && run.state != "Created" {
            TakeoverPreview::read(&mut tx, id).await?
        } else {
            None
        };
        let guidance = if interactive && run.state == "Working" {
            let targets = Self::guidance_targets_in(&mut tx, id).await?;
            let attempt = targets.first().map(|t| t.0.clone());
            attempt.map(|attempt| GuidanceTargets {
                attempt,
                roles: targets.into_iter().map(|(_, role)| role).collect(),
            })
        } else {
            None
        };
        tx.commit().await?;
        Ok(RunDetail {
            run,
            can_control,
            can_resume,
            takeover_preview,
            guidance,
        })
    }

    pub async fn request_transition(
        &self,
        id: &str,
        next: RunState,
        message: &str,
        expected: Option<i64>,
        session: Option<&str>,
    ) -> Result<RunRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Operator::Member(user) = Operator::resolve(&mut tx, session).await? {
            if !matches!(
                next,
                RunState::Paused | RunState::Queued | RunState::Cancelled
            ) || !Self::dispatch_owner_in(&mut tx, id, &user).await?
            {
                return Err(StoreError::Forbidden);
            }
        }
        let current = Self::run_in(&mut tx, id).await?;
        if expected.is_some_and(|version| current.state_version != version) {
            return Err(StoreError::RunChanged);
        }
        let run = Self::apply_transition(&mut tx, id, next, message).await?;
        tx.commit().await?;
        Ok(run)
    }

    pub async fn request_workflow(
        &self,
        id: &str,
        action: WorkflowAction,
        human_approved: bool,
        healthy: bool,
        expected: Option<i64>,
        session: Option<&str>,
    ) -> Result<RunWorkflowReceipt, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if Operator::resolve(&mut tx, session)
            .await?
            .member()
            .is_some()
        {
            return Err(StoreError::Forbidden);
        }
        let current = Self::run_in(&mut tx, id).await?;
        if expected.is_some_and(|v| v != current.state_version) {
            return Err(StoreError::RunChanged);
        }
        let task = Self::task_for_run_in(&mut tx, id).await?;
        let (next, message) =
            action.target(&current.state, &task.merge_policy, human_approved, healthy)?;
        let run = Self::apply_transition(&mut tx, id, next, message).await?;
        let receipt = if run.state == "RolledBack" {
            let follow_up_task = Self::insert_task(
                &mut tx,
                &uuid::Uuid::now_v7().to_string(),
                &CreateTaskInput {
                    owner: &task.repository_owner,
                    repository: &task.repository_name,
                    title: "Investigate failed deployment",
                    description: "Automatically generated from a failed health check and rollback.",
                    mode: "single",
                    merge_policy: &task.merge_policy,
                    max_rework: task.max_rework as u8,
                },
            )
            .await?;
            RunWorkflowReceipt::RolledBack {
                run,
                follow_up_task: Box::new(follow_up_task),
            }
        } else {
            RunWorkflowReceipt::Advanced(run)
        };
        tx.commit().await?;
        Ok(receipt)
    }
}
