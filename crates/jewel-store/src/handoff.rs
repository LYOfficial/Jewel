// SPDX-License-Identifier: GPL-3.0-or-later
//! A workspace binding lives no longer than either of its two leases. It is
//! never recreated from the current holder or from a worker name on reconnect.
use super::{
    audit_actor, AgentClaim, ReplayReader, RunTakeoverRecord, SqlitePool, Store, StoreError,
};

#[derive(sqlx::FromRow)]
pub struct PendingHandoff {
    pub takeover_id: String,
    pub original: String,
    pub revision: String,
}

pub struct WorkspaceReturn<'a> {
    pub lease: &'a str,
    pub holder: &'a str,
    pub note: &'a str,
    pub base: &'a str,
    pub revision: &'a str,
    pub summary: &'a str,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // Only the commit transaction records an attempt. Older clients may have
    // supplied commit_id and diff_summary on an ordinary return.
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_takeovers') WHERE name='workspace_attempt')",
    )
    .fetch_one(pool)
    .await?
    {
        sqlx::query("ALTER TABLE run_takeovers ADD COLUMN workspace_attempt TEXT")
            .execute(pool)
            .await?;
    }
    sqlx::query("CREATE TABLE IF NOT EXISTS pending_handoffs(
        run_id TEXT PRIMARY KEY REFERENCES agent_dispatch(run_id), takeover_id TEXT UNIQUE NOT NULL REFERENCES run_takeovers(id),
        original TEXT NOT NULL, revision TEXT NOT NULL)").execute(pool).await?;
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
    pub async fn pending_handoff(&self, run: &str) -> Result<Option<PendingHandoff>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT takeover_id,original,revision FROM pending_handoffs WHERE run_id=?",
        )
        .bind(run)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Only the database chooses the private Git pin that a new attempt can
    /// adopt. A plain return (including a legacy commit_id) has no such power.
    pub async fn return_workspace(
        &self,
        claim: &AgentClaim,
        reader: &ReplayReader,
        handoff: WorkspaceReturn<'_>,
        pin: impl FnOnce(&str, &str) -> Result<(), StoreError>,
    ) -> Result<RunTakeoverRecord, StoreError> {
        let WorkspaceReturn {
            lease,
            holder,
            note,
            base,
            revision,
            summary,
        } = handoff;
        if note.len() > 20_000 || summary.len() > 20_000 || base == revision {
            return Err(StoreError::InvalidValue("workspace return".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = &claim.run_id;
        let actor = audit_actor();
        reader.controller(&mut tx, run).await?;
        if actor != reader.actor() || Self::username_in(&mut tx, &actor).await? != holder {
            return Err(StoreError::Forbidden);
        }
        let branch:String = sqlx::query_scalar("SELECT CASE WHEN a.pr_id IS NULL THEN repo.default_branch ELSE 'agent/'||a.run_id END
            FROM live_workspaces w JOIN agent_dispatch a ON a.run_id=w.run_id JOIN runs r ON r.id=a.run_id
            JOIN tasks t ON t.id=r.task_id JOIN repositories repo ON repo.id=t.repository_id
            WHERE w.run_id=? AND w.takeover_id=? AND w.attempt=? AND w.worker=? AND w.actor=? AND a.pr_id IS ?
            AND NOT EXISTS(SELECT 1 FROM revoked_coding_runs x WHERE x.run_id=w.run_id)")
            .bind(run).bind(lease).bind(&claim.attempt).bind(&claim.worker).bind(&actor).bind(&claim.pr_id)
            .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        let original =
            sqlx::query_scalar::<_, String>("SELECT original FROM pending_handoffs WHERE run_id=?")
                .bind(run)
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or_else(|| base.to_owned());
        let written=sqlx::query("INSERT INTO pending_handoffs(run_id,takeover_id,original,revision) VALUES(?,?,?,?)
            ON CONFLICT(run_id) DO UPDATE SET takeover_id=excluded.takeover_id, revision=excluded.revision WHERE pending_handoffs.revision=?")
            .bind(run).bind(lease).bind(&original).bind(revision).bind(base).execute(&mut *tx).await?;
        if written.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        pin(&branch, &original)?;
        sqlx::query("UPDATE run_takeovers SET workspace_attempt=? WHERE id=? AND run_id=?")
            .bind(&claim.attempt)
            .bind(lease)
            .bind(run)
            .execute(&mut *tx)
            .await?;
        let event = serde_json::json!({"kind":"workspace.committed","takeover_id":lease,"attempt":claim.attempt,
            "actor":actor,"holder":holder,"base":base,"commit_id":revision,"diff_summary":summary});
        Self::lease_event(&mut tx, run, &event, &actor).await?;
        let result =
            Self::return_in(&mut tx, run, lease, holder, note, Some(revision), summary).await?;
        tx.commit().await?;
        Ok(result)
    }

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

    pub async fn check_workspace(
        &self,
        run: &str,
        lease: &str,
        attempt: &str,
        reader: &ReplayReader,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        reader.controller(&mut tx, run).await?;
        if Self::workspace_attempt_in(&mut tx, run, lease, reader.actor())
            .await?
            .as_deref()
            != Some(attempt)
        {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    /// A successful commit has already detached the checkout. Authorize its
    /// receipt against the immutable return, not a later lease on the Run.
    pub async fn check_handoff_receipt(
        &self,
        claim: &AgentClaim,
        reader: &ReplayReader,
        lease: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        reader.controller(&mut tx, &claim.run_id).await?;
        sqlx::query("SELECT 1 FROM run_takeovers WHERE run_id=? AND id=? AND actor=? AND workspace_attempt=? AND status='returned'")
            .bind(&claim.run_id).bind(lease).bind(reader.actor()).bind(&claim.attempt)
            .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        tx.commit().await?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn workspace_attempt(
        &self,
        run: &str,
        lease: &str,
        actor: &str,
    ) -> Result<Option<String>, StoreError> {
        Self::workspace_attempt_in(&mut *self.pool.acquire().await?, run, lease, actor).await
    }

    pub(super) async fn workspace_attempt_in(
        db: &mut sqlx::SqliteConnection,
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
        .fetch_optional(db)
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
