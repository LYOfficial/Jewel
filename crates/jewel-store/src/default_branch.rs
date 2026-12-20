// SPDX-License-Identifier: GPL-3.0-or-later
//! SQLite decides whether a HEAD replacement committed. The journal survives
//! both a cancelled request and an ambiguous COMMIT, and is never replayed.
use super::{hash_token, job_control::Operator, schedules::audit, ReplayReader, Store, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS default_branch_versions(
        repository_id TEXT PRIMARY KEY REFERENCES repositories(id) ON DELETE CASCADE, version TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS default_branch_changed AFTER UPDATE OF default_branch ON repositories
        WHEN OLD.default_branch<>NEW.default_branch BEGIN
          INSERT INTO default_branch_versions VALUES(NEW.id,hex(randomblob(16)))
          ON CONFLICT(repository_id) DO UPDATE SET version=excluded.version;
        END;
        CREATE TABLE IF NOT EXISTS default_branch_intents(
        repository_id TEXT PRIMARY KEY REFERENCES repositories(id), nonce TEXT NOT NULL UNIQUE,
        owner TEXT NOT NULL, name TEXT NOT NULL, previous TEXT NOT NULL, target TEXT NOT NULL,
        previous_oid TEXT NOT NULL, target_oid TEXT NOT NULL, revision TEXT NOT NULL,
        actor TEXT NOT NULL, committed INTEGER NOT NULL DEFAULT 0 CHECK(committed IN (0,1)));
        CREATE VIEW IF NOT EXISTS switching_runs AS
          SELECT r.id FROM runs r JOIN tasks t ON t.id=r.task_id
          JOIN default_branch_intents d ON d.repository_id=t.repository_id;
        CREATE TABLE IF NOT EXISTS default_checkout_versions(
          job_id TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE, version TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS capture_default_checkout AFTER INSERT ON jobs
          WHEN json_valid(NEW.commands) AND NEW.commands->>'$[0][0]'='__jewel_checkout__'
            AND coalesce(NEW.commands->>'$[0][1]','')='' BEGIN
          INSERT INTO default_checkout_versions SELECT NEW.id,v.version
            FROM runs r JOIN tasks t ON t.id=r.task_id JOIN default_branch_versions v USING(repository_id)
            WHERE r.id=NEW.run_id;
        END;
        CREATE VIEW IF NOT EXISTS stale_default_checkouts AS
          SELECT j.id FROM jobs j JOIN runs r ON r.id=j.run_id JOIN tasks t ON t.id=r.task_id
          JOIN default_branch_versions v USING(repository_id)
          LEFT JOIN default_checkout_versions c ON c.job_id=j.id
          WHERE c.version IS NOT v.version AND j.commands->>'$[0][0]'='__jewel_checkout__'
            AND coalesce(j.commands->>'$[0][1]','')='';")
        .execute(pool).await?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DefaultBranchChange {
    pub repository_id: String,
    pub previous: String,
    pub previous_oid: String,
    pub target: String,
    pub target_oid: String,
    pub revision: String,
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct Intent {
    pub repository_id: String,
    pub nonce: String,
    pub owner: String,
    pub name: String,
    pub previous: String,
    pub target: String,
    pub previous_oid: String,
    pub target_oid: String,
    pub revision: String,
    pub actor: String,
    pub committed: bool,
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct Snapshot {
    pub owner: String,
    pub name: String,
    pub default_branch: String,
    pub revision: String,
}

pub(super) async fn available(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> Result<(), StoreError> {
    if sqlx::query("SELECT 1 FROM switching_repositories WHERE repository_id=?")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .is_some()
    {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

pub(super) async fn snapshot(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> Result<Snapshot, StoreError> {
    let mut row: Snapshot = sqlx::query_as(
        "SELECT r.owner,r.name,r.default_branch,
        json_array(r.id,r.owner,r.name,r.default_branch,v.version) AS revision FROM active_repositories r
        LEFT JOIN default_branch_versions v ON v.repository_id=r.id WHERE r.id=?",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    row.revision = hash_token(&row.revision);
    Ok(row)
}

async fn authorized(
    tx: &mut Transaction<'_, Sqlite>,
    reader: &ReplayReader,
    id: &str,
) -> Result<Snapshot, StoreError> {
    if matches!(reader.operator(tx).await?, Operator::Automation)
        || sqlx::query(
            "SELECT 1 FROM repository_git_access WHERE id=? AND user_id=? AND project_access",
        )
        .bind(id)
        .bind(reader.actor())
        .fetch_optional(&mut **tx)
        .await?
        .is_none()
    {
        return Err(StoreError::Forbidden);
    }
    snapshot(tx, id).await
}

// A Created Run can still acquire an agent or deployment. A Merged Run
// cannot acquire a new binding, but its existing delivery may still be live.
pub(super) async fn idle(tx: &mut Transaction<'_, Sqlite>, id: &str) -> Result<(), StoreError> {
    let blocker: Option<String> = sqlx::query_scalar("WITH project AS MATERIALIZED (
        SELECT r.id,r.state FROM runs r JOIN tasks t ON t.id=r.task_id WHERE t.repository_id=?1)
        SELECT CASE
        WHEN EXISTS(SELECT 1 FROM repository_creations WHERE id=?1)
          OR EXISTS(SELECT 1 FROM import_installs x JOIN import_items i ON i.id=x.item_id
            JOIN repositories r ON r.owner=i.target_owner AND r.name=i.target_name WHERE r.id=?1)
          OR EXISTS(SELECT 1 FROM merge_intents WHERE repository_id=?1)
          OR EXISTS(SELECT 1 FROM checkpoint_intents WHERE repository_id=?1)
          OR EXISTS(SELECT 1 FROM publication_intents WHERE run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM pending_handoffs WHERE run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM run_takeovers WHERE status='active' AND expires_at>CURRENT_TIMESTAMP AND run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM agent_dispatch WHERE worker IS NOT NULL AND run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM agent_reviews WHERE phase IN ('pending','running') AND run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM forge_pulls WHERE repository_id=?1 AND state='open' AND imported_at IS NULL AND source_branch GLOB 'agent/*')
          OR EXISTS(SELECT 1 FROM project WHERE state NOT IN ('Merged','Succeeded','Cancelled','RolledBack'))
          OR EXISTS(SELECT 1 FROM run_releases b JOIN project r ON r.id=b.run_id WHERE b.phase!='finished'
             AND NOT (b.phase='bound' AND b.deployment_id IS NULL AND r.state='Cancelled'))
          OR EXISTS(SELECT 1 FROM deployments WHERE run_id IN (SELECT id FROM project) AND state NOT IN ('succeeded','failed','rolled_back','rejected'))
          OR EXISTS(SELECT 1 FROM jobs WHERE run_id IN (SELECT id FROM project) AND state IN ('queued','running'))
          THEN 'default_branch_busy'
        WHEN EXISTS(SELECT 1 FROM workflow_schedules WHERE repository_id=?1 AND due IS NOT NULL)
          OR EXISTS(SELECT 1 FROM push_grants g WHERE repository_id=?1 AND (NOT paused OR EXISTS(
             SELECT 1 FROM pending_pushes p WHERE p.grant_id=g.id AND (NOT done OR unresolved))))
          OR EXISTS(SELECT 1 FROM pr_watches WHERE due IS NOT NULL AND run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM pending_checks WHERE run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM merge_check_subscriptions WHERE due IS NOT NULL AND run_id IN (SELECT id FROM project))
          OR EXISTS(SELECT 1 FROM workflow_grants WHERE repository_id=?1 AND revoked IS NULL)
          THEN 'default_branch_workflows' END").bind(id).fetch_one(&mut **tx).await?;
    if let Some(code) = blocker {
        return Err(StoreError::InvalidTransition(code));
    }
    Ok(())
}

impl Store {
    pub async fn default_snapshot(
        &self,
        reader: &ReplayReader,
        id: &str,
    ) -> Result<Snapshot, StoreError> {
        let mut tx = self.pool.begin().await?;
        let current = authorized(&mut tx, reader, id).await?;
        available(&mut tx, id).await?;
        Ok(current)
    }

    pub async fn reserve_default(
        &self,
        reader: &ReplayReader,
        expected: &Snapshot,
        pin: &DefaultBranchChange,
    ) -> Result<Intent, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let id = &pin.repository_id;
        let current = authorized(&mut tx, reader, id).await?;
        if current != *expected
            || current.default_branch != pin.previous
            || current.revision != pin.revision
            || pin.target == pin.previous
        {
            return Err(StoreError::Conflict);
        }
        available(&mut tx, id).await?;
        idle(&mut tx, id).await?;
        let intent = sqlx::query_as(
            "INSERT INTO default_branch_intents
            (repository_id,nonce,owner,name,previous,target,previous_oid,target_oid,revision,actor)
            VALUES(?,lower(hex(randomblob(32))),?,?,?,?,?,?,?,?) RETURNING *",
        )
        .bind(id)
        .bind(&current.owner)
        .bind(&current.name)
        .bind(&pin.previous)
        .bind(&pin.target)
        .bind(&pin.previous_oid)
        .bind(&pin.target_oid)
        .bind(&pin.revision)
        .bind(reader.actor())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(intent)
    }

    pub async fn publish_default(
        &self,
        reader: &ReplayReader,
        intent: &Intent,
        replace: impl FnOnce() -> Result<(), StoreError>,
    ) -> Result<Snapshot, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let id = &intent.repository_id;
        let before = authorized(&mut tx, reader, id).await?;
        let pending: Intent =
            sqlx::query_as("SELECT * FROM default_branch_intents WHERE repository_id=?")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if pending != *intent
            || pending.committed
            || reader.actor() != intent.actor
            || before.revision != intent.revision
            || before.default_branch != intent.previous
        {
            return Err(StoreError::Conflict);
        }
        idle(&mut tx, id).await?;
        sqlx::query("UPDATE repositories SET default_branch=? WHERE id=?")
            .bind(&intent.target)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let after = snapshot(&mut tx, id).await?;
        if after.default_branch != intent.target || after.revision == before.revision {
            return Err(StoreError::Conflict);
        }
        sqlx::query("UPDATE default_branch_intents SET committed=1 WHERE repository_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        audit(&mut tx, json!({"event":"repository.default_branch", "actor":intent.actor, "repository_id":id,
            "previous":intent.previous,"previous_oid":intent.previous_oid,"target":intent.target,"target_oid":intent.target_oid,
            "revision":after.revision})).await?;
        replace()?;
        tx.commit().await?;
        Ok(after)
    }

    pub async fn pending_defaults(&self) -> Result<Vec<Intent>, StoreError> {
        Ok(sqlx::query_as("SELECT * FROM default_branch_intents")
            .fetch_all(&self.pool)
            .await?)
    }

    /// Serialize with any outstanding COMMIT before inspecting the filesystem.
    pub async fn resolve_default(
        &self,
        nonce: &str,
        resolve: impl FnOnce(&Intent) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(intent): Option<Intent> =
            sqlx::query_as("SELECT * FROM default_branch_intents WHERE nonce=?")
                .bind(nonce)
                .fetch_optional(&mut *tx)
                .await?
        else {
            // A periodic scan may have observed an active publisher before it finished.
            return Ok(());
        };
        let current = snapshot(&mut tx, &intent.repository_id).await?;
        let expected = if intent.committed {
            &intent.target
        } else {
            &intent.previous
        };
        if current.owner != intent.owner
            || current.name != intent.name
            || &current.default_branch != expected
            || (current.revision == intent.revision) == intent.committed
        {
            return Err(StoreError::Conflict);
        }
        resolve(&intent)?;
        sqlx::query("DELETE FROM default_branch_intents WHERE nonce=?")
            .bind(nonce)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
