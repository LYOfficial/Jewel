// SPDX-License-Identifier: GPL-3.0-or-later
//! A workspace binding lives no longer than either of its two leases. It is
//! never recreated from the current holder or from a worker name on reconnect.
use super::{AgentClaim, SqlitePool, Store, StoreError};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS takeover_workspaces(
        takeover_id TEXT PRIMARY KEY REFERENCES run_takeovers(id), attempt TEXT NOT NULL UNIQUE)",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS detach_workspace AFTER UPDATE OF status ON run_takeovers
        WHEN NEW.status!='active' BEGIN DELETE FROM takeover_workspaces WHERE takeover_id=NEW.id; END")
        .execute(pool).await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS forget_workspace AFTER UPDATE OF attempt ON agent_dispatch
        WHEN OLD.attempt IS NOT NEW.attempt BEGIN DELETE FROM takeover_workspaces WHERE attempt=OLD.attempt; END")
        .execute(pool).await?;
    sqlx::query("CREATE VIEW IF NOT EXISTS live_workspaces AS
        SELECT w.takeover_id,w.attempt,a.run_id,a.worker,l.actor FROM takeover_workspaces w
        JOIN run_takeovers l ON l.id=w.takeover_id AND l.status='active' AND l.expires_at>CURRENT_TIMESTAMP
        JOIN users u ON u.id=l.actor AND u.username=l.holder AND u.kind='human'
        JOIN auth_accounts h ON h.user_id=u.id AND NOT h.must_change_password
        JOIN agent_dispatch a ON a.run_id=l.run_id AND a.attempt=w.attempt
        JOIN runs r ON r.id=a.run_id AND r.state='Paused'
        JOIN servers s ON s.id=a.worker AND s.host_key_confirmed AND s.role='worker'
        WHERE a.phase='paused' AND a.expires>CURRENT_TIMESTAMP
        AND (u.is_superadmin OR u.id=a.delegated_by)
        AND (a.delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers g
            WHERE g.run_id=a.run_id AND g.user_id=a.delegated_by AND g.server_id=a.worker AND g.can_use))")
        .execute(pool).await?;
    Ok(())
}

impl Store {
    pub(super) async fn bind_workspace(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        lease: &str,
        attempt: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO takeover_workspaces(takeover_id,attempt)
            SELECT l.id,a.attempt FROM run_takeovers l JOIN agent_dispatch a ON a.run_id=l.run_id
            JOIN runs r ON r.id=a.run_id JOIN tasks t ON t.id=r.task_id
            WHERE l.id=? AND a.attempt=? AND a.phase='paused' AND a.expires>CURRENT_TIMESTAMP AND t.mode='single'")
            .bind(lease).bind(attempt).execute(&mut **tx).await?;
        Ok(())
    }

    /// Renew only the worker reservation, never the human deadline. The normal
    /// heartbeat, event append and publication paths still require `running`.
    pub async fn retain_workspace(&self, claim: &AgentClaim) -> Result<Option<String>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let lease: Option<String> = sqlx::query_scalar(
            "SELECT takeover_id FROM live_workspaces
            WHERE run_id=? AND attempt=? AND worker=?",
        )
        .bind(&claim.run_id)
        .bind(&claim.attempt)
        .bind(&claim.worker)
        .fetch_optional(&mut *tx)
        .await?;
        if lease.is_some() {
            sqlx::query(
                "UPDATE agent_dispatch SET expires=datetime('now','+120 seconds') WHERE attempt=?",
            )
            .bind(&claim.attempt)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(lease)
    }

    pub async fn workspace_attempt(
        &self,
        run: &str,
        lease: &str,
        actor: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT attempt FROM live_workspaces WHERE run_id=? AND takeover_id=? AND actor=?",
        )
        .bind(run)
        .bind(lease)
        .bind(actor)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn workspace_event(
        &self,
        claim: &AgentClaim,
        lease: &str,
        actor: Option<&str>,
        message: &serde_json::Value,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM live_workspaces
            WHERE run_id=? AND takeover_id=? AND attempt=? AND worker=? AND (? IS NULL OR actor=?))")
            .bind(&claim.run_id).bind(lease).bind(&claim.attempt).bind(&claim.worker).bind(actor).bind(actor)
            .fetch_one(&mut *tx).await?;
        if !active || message["takeover_id"] != lease || message["attempt"] != claim.attempt {
            return Err(StoreError::Conflict);
        }
        Self::lease_event(&mut tx, &claim.run_id, message, actor.unwrap_or("system")).await?;
        tx.commit().await?;
        Ok(())
    }
}
