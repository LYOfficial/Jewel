// SPDX-License-Identifier: GPL-3.0-or-later
//! Administrator-driven deployments. No database lock spans a Git or SSH call.
use super::{
    admin_session, hash_token, proxy, CreateDeploymentInput, DeploymentRecord, Store, StoreError,
};
use sqlx::{SqliteConnection, SqlitePool};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // Never store commands or environment values. A claim survives a lost reply
    // and permanently prevents another plan from taking over the same ID.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS manual_deployment_claims (
        deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
        plan_hash TEXT NOT NULL, block_ports INTEGER NOT NULL,
        steps_hash TEXT NOT NULL, rollback_hash TEXT NOT NULL)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeploymentControl {
    Status,
    Cancel,
    Renew,
    Inspect,
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
struct Claim {
    plan_hash: String,
    block_ports: bool,
    steps_hash: String,
    rollback_hash: String,
}

fn step_hash(steps: &[String]) -> String {
    hash_token(&serde_json::to_string(steps).expect("strings serialize"))
}

#[derive(PartialEq, Eq)]
pub struct DeploymentAccess {
    pub deployment: DeploymentRecord,
    pub managed: bool,
    claim: Option<Claim>,
}

impl DeploymentAccess {
    pub fn matches_plan(&self, plan: &str) -> bool {
        if self.managed {
            return plan == format!("release-{}", self.deployment.id);
        }
        // Pre-migration deployments have no plan hash. They can still be
        // inspected by deployment ID and revision, never claimed from status.
        !plan.trim().is_empty()
            && self
                .claim
                .as_ref()
                .is_none_or(|claim| claim.plan_hash == hash_token(plan))
    }

    pub fn block_ports(&self) -> Option<bool> {
        self.claim.as_ref().map(|claim| claim.block_ports)
    }

    pub fn matches_completed(&self, steps: &[String], rollback: bool) -> bool {
        self.claim.as_ref().is_none_or(|claim| {
            let expected = if rollback {
                &claim.rollback_hash
            } else {
                &claim.steps_hash
            };
            *expected == step_hash(steps)
        })
    }
}

async fn access(db: &mut SqliteConnection, id: &str) -> Result<DeploymentAccess, StoreError> {
    let deployment = Store::deployment_in(db, id).await?;
    let managed =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM run_releases WHERE deployment_id=?)")
            .bind(id)
            .fetch_one(&mut *db)
            .await?;
    let claim = sqlx::query_as("SELECT * FROM manual_deployment_claims WHERE deployment_id=?")
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(DeploymentAccess {
        deployment,
        managed,
        claim,
    })
}

async fn audit(
    db: &mut SqliteConnection,
    actor: &str,
    event: &str,
    item: &DeploymentRecord,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('event',?,'actor',?,'deployment_id',?,'run_id',?,'server_id',?,'state',?))")
        .bind(event).bind(actor).bind(&item.id).bind(&item.run_id).bind(&item.server_id).bind(&item.state).execute(db).await?;
    Ok(())
}

impl Store {
    pub async fn create_manual_deployment(
        &self,
        session: &str,
        input: &CreateDeploymentInput<'_>,
    ) -> Result<DeploymentRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let item =
            Self::insert_deployment(&mut tx, &uuid::Uuid::now_v7().to_string(), input).await?;
        audit(&mut tx, &actor, "deployment.created", &item).await?;
        tx.commit().await?;
        Ok(item)
    }

    pub async fn edit_manual_deployment(
        &self,
        session: &str,
        id: &str,
        state: &str,
        inspection: Option<&DeploymentAccess>,
    ) -> Result<DeploymentRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let current = access(&mut tx, id).await?;
        let previous = current.deployment.state.as_str();
        if current.managed
            || current.claim.is_some() != inspection.is_some()
            || inspection
                .is_some_and(|pin| pin != &current || previous != "deploying" || state != "failed")
        {
            return Err(StoreError::Conflict);
        }
        if state != previous
            && (matches!(previous, "succeeded" | "rolled_back")
                || previous == "failed" && state != "rolled_back"
                || state == "queued"
                || previous == "verifying" && state == "deploying")
        {
            return Err(StoreError::Conflict);
        }
        // A manually recorded success also changes which release is current.
        // Serialize it with real deployments even for a one-shot report.
        if previous == "queued" && matches!(state, "deploying" | "verifying" | "succeeded") {
            Self::claim_target(&mut tx, &current.deployment).await?;
            proxy::check_release(
                &mut tx,
                &current.deployment.server_id,
                &current.deployment.run_id,
                None,
            )
            .await?;
        }
        let item = Self::set_deployment_state(&mut tx, id, state).await?;
        audit(
            &mut tx,
            &actor,
            if inspection.is_some() {
                "deployment.inspected"
            } else {
                "deployment.state"
            },
            &item,
        )
        .await?;
        tx.commit().await?;
        Ok(item)
    }

    pub async fn deployment_access(
        &self,
        session: &str,
        id: &str,
    ) -> Result<DeploymentAccess, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        let pin = access(&mut tx, id).await?;
        tx.commit().await?;
        Ok(pin)
    }

    pub async fn claim_manual_deployment(
        &self,
        session: &str,
        pin: &DeploymentAccess,
        plan: &str,
        block: bool,
        steps: &[String],
        rollback: &[String],
    ) -> Result<DeploymentAccess, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let d = &pin.deployment;
        if pin.managed || pin.claim.is_some() || access(&mut tx, &d.id).await? != *pin {
            return Err(StoreError::Conflict);
        }
        let server = Self::server_in(&mut tx, &d.server_id).await?;
        if server.role != "deploy"
            || server.host_key_confirmed != 1
            || server.status != "ready"
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM switching_runs WHERE id=?)",
            )
            .bind(&d.run_id)
            .fetch_one(&mut *tx)
            .await?
        {
            return Err(StoreError::Conflict);
        }
        Self::claim_target(&mut tx, d).await?;
        proxy::check_release(&mut tx, &d.server_id, &d.run_id, None).await?;
        sqlx::query("INSERT INTO manual_deployment_claims(deployment_id,plan_hash,block_ports,steps_hash,rollback_hash) VALUES(?,?,?,?,?)")
            .bind(&d.id).bind(hash_token(plan)).bind(block).bind(step_hash(steps)).bind(step_hash(rollback)).execute(&mut *tx).await?;
        let receipt = access(&mut tx, &d.id).await?;
        audit(&mut tx, &actor, "deployment.claimed", &receipt.deployment).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    pub async fn authorize_deployment_control(
        &self,
        session: &str,
        pin: &DeploymentAccess,
        action: DeploymentControl,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        if access(&mut tx, &pin.deployment.id).await? != *pin {
            return Err(StoreError::Conflict);
        }
        if action != DeploymentControl::Status {
            if pin.managed || !matches!(pin.deployment.state.as_str(), "deploying" | "verifying") {
                return Err(StoreError::Conflict);
            }
            let event = match action {
                DeploymentControl::Cancel => "deployment.cancel_requested",
                DeploymentControl::Renew => "deployment.renew_requested",
                DeploymentControl::Inspect if pin.claim.is_some() => {
                    "deployment.inspection_requested"
                }
                _ => return Err(StoreError::Conflict),
            };
            audit(&mut tx, &actor, event, &pin.deployment).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Concurrent status, cancellation and execution can see different moments
    /// in the same journal. A late active receipt must never reopen a target.
    pub async fn deployment_receipt(
        &self,
        session: &str,
        pin: &DeploymentAccess,
        state: Option<&str>,
    ) -> Result<DeploymentRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let id = &pin.deployment.id;
        let current = access(&mut tx, id).await?;
        let mut item = current.deployment;
        if item.server_id != pin.deployment.server_id
            || item.revision != pin.deployment.revision
            || item.run_id != pin.deployment.run_id
            || current.claim != pin.claim
            || current.managed != pin.managed
        {
            return Err(StoreError::Conflict);
        }
        if let Some(state) = state.filter(|s| !pin.managed && *s != item.state) {
            if item != pin.deployment
                || !matches!(item.state.as_str(), "deploying" | "verifying")
                || !matches!(state, "succeeded" | "rolled_back" | "failed")
            {
                return Err(StoreError::Conflict);
            }
            item = Self::set_deployment_state(&mut tx, id, state).await?;
            audit(&mut tx, &actor, "deployment.reconciled", &item).await?;
        }
        tx.commit().await?;
        Ok(item)
    }
}
