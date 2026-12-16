// SPDX-License-Identifier: GPL-3.0-or-later
//! A proxy verdict belongs to the SSH channel that started this executor.
//! Never release the execution lock or reconstruct a rollback plan from disk.
use super::*;
use serde_json::{json, Value};

pub(super) struct Gate {
    ready: oneshot::Sender<Value>,
    decision: oneshot::Receiver<bool>,
}

impl Gate {
    pub(super) async fn verify(self, journal: &DeploymentJournal) -> Result<(), String> {
        self.ready
            .send(json!(journal))
            .map_err(|_| "proxy verification disconnected")?;
        match tokio::time::timeout(Duration::from_secs(20), self.decision).await {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err("proxy health check failed".into()),
            Ok(Err(_)) => Err("proxy verification disconnected".into()),
            Err(_) => Err("proxy verification timed out".into()),
        }
    }
}

pub(super) struct Waiting {
    identity: DeployIdentity,
    decision: oneshot::Sender<bool>,
    task: tokio::task::JoinHandle<Result<Value, String>>,
}

impl Waiting {
    pub(super) async fn finish(self, passed: bool) -> Result<Value, String> {
        let _ = self.decision.send(passed);
        self.task.await.map_err(|_| "deployment executor stopped")?
    }
}

fn reply(id: u64, result: Result<Value, String>) -> RpcResponse {
    match result {
        Ok(value) => RpcResponse {
            id,
            result: Some(value),
            error: None,
        },
        Err(message) => RpcResponse {
            id,
            result: None,
            error: Some(RpcError {
                code: -32000,
                message,
            }),
        },
    }
}

pub(super) async fn start(slot: &mut Option<Waiting>, request: RpcRequest) -> RpcResponse {
    let id = request.id;
    let Ok(params) = serde_json::from_value::<DeployPlanRequest>(request.params) else {
        return invalid_params_response(id, "invalid proxy deployment".into());
    };
    if params.plan.plan_id != format!("release-{}", params.deployment_id)
        || params.plan.health_check.is_none()
        || params.plan.rollback_steps.is_empty()
        || params.plan.rollback_health_check.is_none()
    {
        return invalid_params_response(id, "managed release with rollback required".into());
    }
    let identity = DeployIdentity {
        deployment_id: params.deployment_id.clone(),
        plan_id: params.plan.plan_id.clone(),
        revision: params.plan.revision.clone(),
    };
    let (ready, pending) = oneshot::channel();
    let (decision, verdict) = oneshot::channel();
    let task = tokio::spawn(execute_plan(
        params,
        Some(Gate {
            ready,
            decision: verdict,
        }),
    ));
    match pending.await {
        Ok(journal) => {
            *slot = Some(Waiting {
                identity,
                decision,
                task,
            });
            reply(id, Ok(journal))
        }
        // Preflight failure, local health failure, or a journal replay.
        Err(_) => reply(
            id,
            task.await
                .unwrap_or_else(|_| Err("deployment executor stopped".into())),
        ),
    }
}

pub(super) async fn respond(slot: &mut Option<Waiting>, request: RpcRequest) -> RpcResponse {
    let waiting = slot.as_ref().expect("pending proxy gate");
    let p = &request.params;
    if request.method != "deploy.proxy_result"
        || p["deployment_id"] != waiting.identity.deployment_id
        || p["plan_id"] != waiting.identity.plan_id
        || p["revision"] != waiting.identity.revision
        || !p["passed"].is_boolean()
    {
        return invalid_params_response(request.id, "matching proxy verdict required".into());
    }
    let waiting = slot.take().expect("pending proxy gate");
    reply(request.id, waiting.finish(p["passed"] == true).await)
}
