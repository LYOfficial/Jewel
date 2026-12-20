// SPDX-License-Identifier: GPL-3.0-or-later
//! Durable handoff between the final review decision and the Git ref transaction.
use super::{with_request_actor, Store, StoreError};
use jewel_core::{MergeMethod, RunState};
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS merge_intents(
        attempt TEXT PRIMARY KEY,pr_id TEXT NOT NULL UNIQUE REFERENCES pull_requests(id),
        repository_id TEXT NOT NULL REFERENCES repositories(id),target_branch TEXT NOT NULL,
        run_id TEXT UNIQUE REFERENCES runs(id),actor TEXT NOT NULL,
        source_oid TEXT NOT NULL,target_oid TEXT NOT NULL,tree_oid TEXT NOT NULL,merge_oid TEXT NOT NULL,
        approvals TEXT NOT NULL,job_id TEXT REFERENCES jobs(id),created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        UNIQUE(repository_id,target_branch))").execute(pool).await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('merge_intents') WHERE name='run_version')",
    )
    .fetch_one(pool)
    .await?
    {
        sqlx::query("ALTER TABLE merge_intents ADD COLUMN run_version INTEGER")
            .execute(pool)
            .await?;
    }
    Ok(())
}

pub struct PreparedMerge {
    pub method: MergeMethod,
    pub tree_oid: String,
    pub merge_oid: String,
}

#[derive(sqlx::FromRow)]
pub struct MergeIntent {
    pub attempt: String,
    #[sqlx(try_from = "String")]
    pub method: MergeMethod,
    edit_revision: i64,
    pub pr_id: String,
    pub owner: String,
    pub repository: String,
    pub source_branch: String,
    pub target_branch: String,
    pub source_oid: String,
    pub target_oid: String,
    pub tree_oid: String,
    pub merge_oid: String,
    run_id: Option<String>,
    run_version: Option<i64>,
    actor: String,
    approvals: sqlx::types::Json<serde_json::Value>,
    job_id: Option<String>,
}

impl Store {
    pub(super) async fn merge_pending(
        tx: &mut Transaction<'_, Sqlite>,
        run: &str,
    ) -> Result<bool, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_intents WHERE run_id=?)")
                .bind(run)
                .fetch_one(&mut **tx)
                .await?,
        )
    }

    pub(super) async fn begin_merge(
        tx: &mut Transaction<'_, Sqlite>,
        run: &str,
    ) -> Result<(), StoreError> {
        Self::transition_in(
            tx,
            run,
            RunState::Approved,
            "PR approved for current source and target",
        )
        .await?;
        Self::transition_in(tx, run, RunState::Merging, "publishing reviewed PR").await
    }

    pub async fn pending_merges(&self, startup: bool) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT attempt FROM merge_intents m WHERE ? OR
            (created_at<=datetime('now','-30 seconds') AND NOT EXISTS(
              SELECT 1 FROM runs r WHERE r.id=m.run_id AND r.state NOT IN (SELECT name FROM run_state_names))) ORDER BY rowid")
            .bind(startup).fetch_all(&self.pool).await?)
    }

    /// Only the live owner may publish. Recovery's callback just inspects Git.
    /// Delete the reservation *inside* this transaction to unfreeze Run changes;
    /// rollback restores it along with all PR, event and deployment state.
    pub async fn resolve_merge(
        &self,
        attempt: &str,
        recovery: bool,
        resolve: impl FnOnce(&MergeIntent) -> Result<bool, StoreError>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let intent:Option<MergeIntent>=sqlx::query_as("SELECT m.*,r.owner,r.name repository,p.source_branch
            FROM merge_intents m JOIN repositories r ON r.id=m.repository_id
            JOIN pull_requests p ON p.id=m.pr_id AND p.repository_id=m.repository_id AND p.target_branch=m.target_branch
            WHERE m.attempt=? AND p.state='open' AND p.edit_revision=m.edit_revision")
            .bind(attempt).fetch_optional(&mut *tx).await?;
        let Some(m) = intent else {
            if recovery
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM merge_intents WHERE attempt=?)",
                )
                .bind(attempt)
                .fetch_one(&mut *tx)
                .await?
            {
                return Ok(false);
            }
            return Err(StoreError::Conflict);
        };
        // The callback can advance the target branch irreversibly. Recheck
        // before calling it, including a change away from Reviewing and back.
        // Recovery only inspects Git, including receipts from older versions.
        if let Some(run) = &m.run_id {
            let current = match Self::run_in(&mut tx, run).await {
                Err(StoreError::CorruptRunState) if recovery => {
                    resolve(&m)?;
                    return Err(StoreError::CorruptRunState);
                }
                result => result?,
            };
            if current.state != "Reviewing"
                || (!recovery && m.run_version != Some(current.state_version))
            {
                return Err(StoreError::Conflict);
            }
        }
        // The policy is frozen by the intent, but a team can lose its reviewer
        // or repository grant between reservation and this write transaction.
        // Require the exact signer in the receipt. Recovery only observes Git.
        let revoked = !recovery && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM merge_intents m, json_each(m.approvals) a
             WHERE m.attempt=? AND instr(a.value->>'$.username','/')>0 AND NOT EXISTS (
                SELECT 1 FROM team_signatures s JOIN eligible_team_approvers e USING(repository_id,team_id,user_id)
                JOIN users u ON u.id=s.user_id JOIN path_policies v USING(repository_id)
                WHERE s.pr_id=m.pr_id AND s.repository_id=m.repository_id AND s.edit_revision=m.edit_revision
                  AND s.source_oid=m.source_oid AND s.target_oid=m.target_oid
                  AND s.policy_revision=m.team_policy_revision AND v.revision=s.policy_revision
                  AND s.pattern=a.value->>'$.pattern' AND e.username=a.value->>'$.username'
                  AND u.username=a.value->>'$.signed_by'))",
        ).bind(attempt).fetch_one(&mut *tx).await?;
        let published = !revoked && resolve(&m)?;
        sqlx::query("DELETE FROM merge_intents WHERE attempt=?")
            .bind(attempt)
            .execute(&mut *tx)
            .await?;
        if published {
            if let Some(run) = &m.run_id {
                with_request_actor(m.actor.clone(), async {
                    Self::begin_merge(&mut tx, run).await?;
                    Self::record_merge(&mut tx, run, &m.merge_oid).await
                })
                .await?;
            }
            sqlx::query(
                "UPDATE pull_requests SET state='merged',updated_at=CURRENT_TIMESTAMP WHERE id=?",
            )
            .bind(&m.pr_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query("INSERT INTO merge_revisions(pr_id,source_oid,target_oid,merge_oid,method) VALUES(?,?,?,?,?)")
                .bind(&m.pr_id).bind(&m.source_oid).bind(&m.target_oid).bind(&m.merge_oid)
                .bind(m.method.as_str()).execute(&mut *tx).await?;
            if let Some(run) = &m.run_id {
                sqlx::query("UPDATE merge_check_subscriptions SET attempt=?,pr_id=?,due=CURRENT_TIMESTAMP
                    WHERE run_id=? AND attempt IS NULL AND EXISTS (
                        SELECT 1 FROM forge_pulls p JOIN agent_dispatch a ON a.pr_id=p.id
                        WHERE a.run_id=? AND p.id=? AND p.imported_at IS NULL AND p.state='merged')")
                    .bind(attempt).bind(&m.pr_id).bind(run).bind(run).bind(&m.pr_id)
                    .execute(&mut *tx).await?;
            }
        }
        let event = if published {
            "pull_request.merged"
        } else {
            "pull_request.merge_aborted"
        };
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)").bind(json!({"event":event,"id":m.pr_id,
            "actor":m.actor,"attempt":attempt,"recovered":recovery,"edit_revision":m.edit_revision,"source_oid":m.source_oid,"target_oid":m.target_oid,
            "tree_oid":m.tree_oid,"merge_oid":m.merge_oid,"method":m.method,"path_approvals":m.approvals.0,"job_id":m.job_id}).to_string())
            .execute(&mut *tx).await?;
        tx.commit().await?;
        if revoked {
            return Err(StoreError::PathApprovalRequired);
        }
        Ok(published)
    }
}
