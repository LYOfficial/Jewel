// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic Run orchestration primitives.
//!
//! The store, node and Agent transports are injected at the application edge;
//! this crate owns the state machine and refuses to silently skip gates.

use jewel_core::{transition, DomainError, RunId, RunState, TaskId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use jewel_core::{DomainError as CoreDomainError, RunState as CoreRunState};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum TaskMode {
    Single,
    Group,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum MergePolicy {
    Auto,
    HumanRequired,
    AgentPlusHuman,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Escalate,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum GateKind {
    Conflict,
    Tests,
    ProtectedPaths,
    SecretScan,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct GateResult {
    pub kind: GateKind,
    pub passed: bool,
    pub message: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub verdict: ReviewVerdict,
    pub findings: Vec<String>,
    pub confidence: u8,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub title: String,
    pub description: String,
    pub mode: TaskMode,
    pub merge_policy: MergePolicy,
    pub max_rework: u8,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunEvent {
    pub sequence: u64,
    pub state: RunState,
    pub message: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: RunId,
    pub task_id: TaskId,
    pub state: RunState,
    pub rework_count: u8,
    pub gates: Vec<GateResult>,
    pub review: Option<ReviewResult>,
    pub events: Vec<RunEvent>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OrchestratorError {
    #[error("invalid state transition: {0}")]
    Transition(#[from] DomainError),
    #[error("run is not in review: {0:?}")]
    NotReviewing(RunState),
    #[error("deterministic gates are not all green")]
    GatesFailed,
    #[error("human approval is required before merge")]
    HumanApprovalRequired,
    #[error("rework limit exceeded")]
    ReworkLimitExceeded,
    #[error("reviewer did not approve the change")]
    ReviewNotApproved,
}

impl Run {
    pub fn new(task: &Task) -> Self {
        let mut run = Self {
            id: RunId::new(),
            task_id: task.id,
            state: RunState::Created,
            rework_count: 0,
            gates: Vec::new(),
            review: None,
            events: Vec::new(),
        };
        run.record("run created");
        run
    }

    pub fn move_to(
        &mut self,
        next: RunState,
        message: impl Into<String>,
    ) -> Result<(), OrchestratorError> {
        transition(self.state, next)?;
        self.state = next;
        self.record(message);
        Ok(())
    }

    fn record(&mut self, message: impl Into<String>) {
        self.events.push(RunEvent {
            sequence: self.events.len() as u64,
            state: self.state,
            message: message.into(),
        });
    }
}

pub fn begin_run(task: &Task) -> Result<Run, OrchestratorError> {
    let mut run = Run::new(task);
    run.move_to(RunState::Queued, "queued")?;
    run.move_to(RunState::Planning, "planning")?;
    run.move_to(RunState::Working, "agent started")?;
    Ok(run)
}

pub fn create_pr(run: &mut Run) -> Result<(), OrchestratorError> {
    run.move_to(RunState::PrCreated, "pull request created")?;
    run.move_to(RunState::Reviewing, "review started")
}

pub fn review(
    run: &mut Run,
    gates: Vec<GateResult>,
    result: ReviewResult,
    max_rework: u8,
) -> Result<(), OrchestratorError> {
    if run.state != RunState::Reviewing {
        return Err(OrchestratorError::NotReviewing(run.state));
    }
    let passed = gates.iter().all(|gate| gate.passed);
    run.gates = gates;
    run.review = Some(result.clone());
    if !passed {
        return Err(OrchestratorError::GatesFailed);
    }
    match result.verdict {
        ReviewVerdict::Approve => run.move_to(RunState::Approved, "review approved"),
        ReviewVerdict::RequestChanges => {
            if run.rework_count >= max_rework {
                run.move_to(RunState::NeedsHuman, "rework limit exceeded")?;
                return Err(OrchestratorError::ReworkLimitExceeded);
            }
            run.rework_count += 1;
            run.move_to(RunState::Rework, "review requested changes")
        }
        ReviewVerdict::Escalate => run.move_to(RunState::NeedsHuman, "review escalated"),
    }
}

pub fn continue_rework(run: &mut Run) -> Result<(), OrchestratorError> {
    run.move_to(RunState::Working, "agent resumed rework")
}

pub fn approve_and_merge(
    run: &mut Run,
    policy: MergePolicy,
    human_approved: bool,
) -> Result<(), OrchestratorError> {
    if run.state != RunState::Approved {
        return Err(OrchestratorError::ReviewNotApproved);
    }
    if matches!(
        policy,
        MergePolicy::HumanRequired | MergePolicy::AgentPlusHuman
    ) && !human_approved
    {
        return Err(OrchestratorError::HumanApprovalRequired);
    }
    run.move_to(RunState::Merging, "merge started")?;
    run.move_to(RunState::Merged, "merged atomically")
}

pub fn deploy(run: &mut Run, healthy: bool) -> Result<(), OrchestratorError> {
    if run.state != RunState::Merged {
        return Err(OrchestratorError::ReviewNotApproved);
    }
    run.move_to(RunState::Deploying, "deployment started")?;
    run.move_to(RunState::Verifying, "health check started")?;
    if healthy {
        run.move_to(RunState::Succeeded, "health check passed")
    } else {
        run.move_to(RunState::VerifyFailed, "health check failed")?;
        run.move_to(RunState::RollingBack, "rollback started")?;
        run.move_to(RunState::RolledBack, "rollback completed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn task(policy: MergePolicy) -> Task {
        Task {
            id: TaskId::new(),
            title: "health".into(),
            description: "version".into(),
            mode: TaskMode::Single,
            merge_policy: policy,
            max_rework: 2,
        }
    }
    fn green() -> Vec<GateResult> {
        vec![
            GateResult {
                kind: GateKind::Conflict,
                passed: true,
                message: "clean".into(),
            },
            GateResult {
                kind: GateKind::Tests,
                passed: true,
                message: "ok".into(),
            },
        ]
    }
    #[test]
    fn rework_then_human_approved_deploy_succeeds() {
        let task = task(MergePolicy::HumanRequired);
        let mut run = begin_run(&task).unwrap();
        create_pr(&mut run).unwrap();
        let rejected = review(
            &mut run,
            green(),
            ReviewResult {
                verdict: ReviewVerdict::RequestChanges,
                findings: vec!["missing test".into()],
                confidence: 90,
            },
            task.max_rework,
        );
        assert!(rejected.is_ok());
        continue_rework(&mut run).unwrap();
        create_pr(&mut run).unwrap();
        review(
            &mut run,
            green(),
            ReviewResult {
                verdict: ReviewVerdict::Approve,
                findings: vec![],
                confidence: 98,
            },
            task.max_rework,
        )
        .unwrap();
        assert_eq!(
            approve_and_merge(&mut run, task.merge_policy, false),
            Err(OrchestratorError::HumanApprovalRequired)
        );
        approve_and_merge(&mut run, task.merge_policy, true).unwrap();
        deploy(&mut run, true).unwrap();
        assert_eq!(run.state, RunState::Succeeded);
    }
    #[test]
    fn failed_health_check_rolls_back() {
        let task = task(MergePolicy::Auto);
        let mut run = begin_run(&task).unwrap();
        create_pr(&mut run).unwrap();
        review(
            &mut run,
            green(),
            ReviewResult {
                verdict: ReviewVerdict::Approve,
                findings: vec![],
                confidence: 100,
            },
            0,
        )
        .unwrap();
        approve_and_merge(&mut run, task.merge_policy, false).unwrap();
        deploy(&mut run, false).unwrap();
        assert_eq!(run.state, RunState::RolledBack);
    }
    #[test]
    fn failed_gate_cannot_be_overridden_by_reviewer() {
        let task = task(MergePolicy::Auto);
        let mut run = begin_run(&task).unwrap();
        create_pr(&mut run).unwrap();
        assert_eq!(
            review(
                &mut run,
                vec![GateResult {
                    kind: GateKind::SecretScan,
                    passed: false,
                    message: "secret".into()
                }],
                ReviewResult {
                    verdict: ReviewVerdict::Approve,
                    findings: vec![],
                    confidence: 100
                },
                0
            ),
            Err(OrchestratorError::GatesFailed)
        );
        assert_eq!(run.state, RunState::Reviewing);
    }
}
