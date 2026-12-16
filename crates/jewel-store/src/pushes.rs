// SPDX-License-Identifier: GPL-3.0-or-later
//! An explicit grant binds one writer, feature branch and reviewed workflow.
//! The Git hook only records successful updates. Job creation and consumption
//! of that durable receipt are one transaction, including after a restart.
use super::{
    schedules::{admin, audit},
    CreateJobInput, Store, StoreError,
};
use serde::Serialize;
use serde_json::json;
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection, SqlitePool};
use uuid::Uuid;

pub(super) async fn migrate(pool: &SqlitePool, columns: &[String]) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (name, migration) in [
        ("push_oid", "ALTER TABLE jobs ADD COLUMN push_oid TEXT"),
        (
            "push_branch",
            "ALTER TABLE jobs ADD COLUMN push_branch TEXT",
        ),
    ] {
        if !columns.iter().any(|column| column == name) {
            sqlx::query(migration).execute(&mut *tx).await?;
        }
    }
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS push_grants (
        id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id), run_id TEXT NOT NULL REFERENCES runs(id),
        actor TEXT NOT NULL REFERENCES users(id), branch TEXT NOT NULL, revision TEXT NOT NULL,
        path TEXT NOT NULL, digest TEXT NOT NULL, watch TEXT NOT NULL, paused INTEGER NOT NULL DEFAULT 0,
        last_oid TEXT, outcome TEXT, UNIQUE(repository_id,watch,path));
        CREATE TABLE IF NOT EXISTS pending_pushes (
        id INTEGER PRIMARY KEY, receipt TEXT NOT NULL, grant_id TEXT NOT NULL REFERENCES push_grants(id) ON DELETE CASCADE,
        old_oid TEXT NOT NULL, new_oid TEXT NOT NULL, transport TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, UNIQUE(receipt,grant_id));
        CREATE INDEX IF NOT EXISTS pushes_by_grant ON pending_pushes(grant_id,done,id);
        CREATE INDEX IF NOT EXISTS pushes_due ON pending_pushes(id) WHERE done=0;
        CREATE TRIGGER IF NOT EXISTS revoke_pushes AFTER UPDATE OF is_superadmin,kind ON users
        WHEN NEW.is_superadmin=0 OR NEW.kind<>'human' BEGIN
          INSERT INTO audit_log(event) SELECT json_object('event','push.revoked','id',id,'actor',actor,'run_id',run_id)
            FROM push_grants WHERE actor=NEW.id AND NOT paused;
          UPDATE push_grants SET paused=1,outcome='revoked' WHERE actor=NEW.id AND NOT paused;
          DELETE FROM pending_pushes WHERE grant_id IN (SELECT id FROM push_grants WHERE actor=NEW.id);
        END;").execute(&mut *tx).await?;
    // Existing unconsumed receipts are immediately eligible after upgrade.
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_pushes') WHERE name='failures')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::raw_sql(
            "ALTER TABLE pending_pushes ADD COLUMN failures INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE pending_pushes ADD COLUMN due INTEGER NOT NULL DEFAULT 0;",
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Grant {
    pub id: String,
    pub run_id: String,
    pub actor: String,
    pub branch: String,
    pub revision: String,
    pub path: String,
    pub watch: String,
    pub paused: bool,
    pub last_oid: Option<String>,
    pub outcome: Option<String>,
}

#[derive(sqlx::FromRow, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: i64,
    pub failures: i64,
    pub receipt: String,
    pub transport: String,
    pub grant_id: String,
    pub run_id: String,
    pub actor: String,
    pub branch: String,
    pub watch: String,
    pub path: String,
    pub digest: String,
    pub old_oid: String,
    pub new_oid: String,
}

pub enum Outcome<'a> {
    Queue(&'a [(&'a str, CreateJobInput<'a>)]),
    Filtered,
    Changed,
    Unavailable,
}

impl Store {
    pub async fn push_grants(&self, run: &str) -> Result<Vec<Grant>, StoreError> {
        Ok(
            sqlx::query_as("SELECT * FROM push_grants WHERE run_id=? ORDER BY path,watch")
                .bind(run)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn enable_push(
        &self,
        run: &str,
        branch: &str,
        revision: &str,
        path: &str,
        digest: &str,
        watch: &str,
    ) -> Result<Grant, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin(&mut tx).await?;
        let grant:Grant=sqlx::query_as("INSERT INTO push_grants(id,repository_id,run_id,actor,branch,revision,path,digest,watch)
            SELECT ?,p.id,r.id,?,p.default_branch,?,?,?,? FROM runs r JOIN tasks t ON t.id=r.task_id JOIN repositories p ON p.id=t.repository_id
            WHERE r.id=? AND p.default_branch=? AND ? NOT IN ('main',p.default_branch)
            AND (SELECT count(*) FROM push_grants WHERE repository_id=p.id)<32 ON CONFLICT DO NOTHING RETURNING *")
            .bind(Uuid::now_v7().to_string()).bind(actor).bind(revision).bind(path).bind(digest).bind(watch).bind(run).bind(branch).bind(watch)
            .fetch_optional(&mut *tx).await?.ok_or_else(||StoreError::InvalidTransition("push grant conflict".into()))?;
        audit(
            &mut tx,
            json!({"event":"push.enabled","grant":grant,"digest":digest}),
        )
        .await?;
        tx.commit().await?;
        Ok(grant)
    }

    pub async fn stop_push(&self, run: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin(&mut tx).await?;
        let grant: Grant =
            sqlx::query_as("DELETE FROM push_grants WHERE run_id=? AND id=? RETURNING *")
                .bind(run)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        audit(
            &mut tx,
            json!({"event":"push.removed","actor":actor,"grant":grant}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    // Capture IDs before starting receive-pack. A later enable or re-enable
    // must not retroactively authorize an in-flight receive.
    pub async fn push_ids(
        &self,
        owner: &str,
        name: &str,
        user: &str,
    ) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT g.id FROM repositories p JOIN push_grants g ON p.id=g.repository_id
            WHERE p.owner=? AND p.name=? AND g.actor=? AND NOT g.paused",
        )
        .bind(owner)
        .bind(name)
        .bind(user)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn pending_pushes(&self) -> Result<Vec<Pending>, StoreError> {
        // A deferred receipt only blocks its own grant. Never let later pushes
        // on that grant pass it, or fill the page with ineligible successors.
        Ok(sqlx::query_as("SELECT e.*,g.run_id,g.actor,g.branch,g.watch,g.path,g.digest FROM pending_pushes e
            JOIN push_grants g ON g.id=e.grant_id WHERE e.done=0 AND NOT g.paused AND e.due<=unixepoch()
            AND NOT EXISTS(SELECT 1 FROM pending_pushes prev WHERE prev.grant_id=e.grant_id AND prev.done=0 AND prev.id<e.id)
            ORDER BY e.id LIMIT 8")
            .fetch_all(&self.pool).await?)
    }

    pub async fn finish_push(
        &self,
        event: &Pending,
        outcome: Outcome<'_>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current:Option<Pending>=sqlx::query_as("SELECT e.*,g.run_id,g.actor,g.branch,g.watch,g.path,g.digest FROM pending_pushes e
            JOIN push_grants g ON g.id=e.grant_id WHERE NOT g.paused AND e.id=? AND e.due<=unixepoch()
            AND e.id=(SELECT min(id) FROM pending_pushes WHERE grant_id=g.id AND done=0)")
            .bind(event.id).fetch_optional(&mut *tx).await?;
        if current.as_ref() != Some(event) {
            return Ok(());
        }
        let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM push_grants g JOIN users u ON u.id=g.actor
            JOIN runs r ON r.id=g.run_id JOIN tasks t ON t.id=r.task_id JOIN repositories p ON p.id=t.repository_id
            WHERE g.id=? AND u.kind='human' AND u.is_superadmin AND g.repository_id=p.id AND g.branch=p.default_branch AND g.watch NOT IN ('main',p.default_branch))")
            .bind(&event.grant_id).fetch_one(&mut *tx).await?;
        let mut ids = Vec::new();
        let result = if !allowed {
            "revoked"
        } else {
            match outcome {
                Outcome::Queue(jobs) => {
                    Self::validate_workflow(jobs, None)?;
                    let first = &jobs[0].1;
                    if first.run_id != event.run_id
                        || first.workflow_name != event.path
                        || first.trust_level != "presubmit"
                        || first.runner_server_id.is_some()
                    {
                        return Err(StoreError::Forbidden);
                    }
                    Self::enqueue_workflow_in(&mut tx, jobs, None, None, None).await?;
                    for (id, _) in jobs {
                        sqlx::query("UPDATE jobs SET push_oid=?,push_branch=? WHERE id=?")
                            .bind(&event.new_oid)
                            .bind(&event.watch)
                            .bind(*id)
                            .execute(&mut *tx)
                            .await?;
                        ids.push(*id);
                    }
                    "queued"
                }
                Outcome::Filtered => "filtered",
                Outcome::Changed => "changed",
                Outcome::Unavailable if event.failures < 5 => {
                    sqlx::query("UPDATE pending_pushes SET failures=failures+1,due=unixepoch()+(1 << failures) WHERE id=?")
                        .bind(event.id).execute(&mut *tx).await?;
                    tx.commit().await?;
                    return Ok(());
                }
                Outcome::Unavailable => "unavailable",
            }
        };
        let pause = matches!(result, "revoked" | "changed");
        sqlx::query("UPDATE pending_pushes SET done=1 WHERE grant_id=? AND done=0 AND (id=? OR ?)")
            .bind(&event.grant_id)
            .bind(event.id)
            .bind(pause)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE push_grants SET outcome=?,paused=?,last_oid=? WHERE id=?")
            .bind(result)
            .bind(pause)
            .bind(&event.new_oid)
            .bind(&event.grant_id)
            .execute(&mut *tx)
            .await?;
        audit(&mut tx,json!({"event":"push.processed","actor":event.actor,"run_id":event.run_id,"id":event.grant_id,
            "receipt":event.receipt,"retries":event.failures,"transport":event.transport,"path":event.path,"branch":event.watch,"old":event.old_oid,"new":event.new_oid,"outcome":result,"jobs":ids})).await?;
        tx.commit().await?;
        Ok(())
    }
}

// Called in the post-receive process. Never run migrations or create an empty
// database from a hook. Bind only the exact grant IDs from the parent process.
pub async fn record(
    db: &std::path::Path,
    ids: &[String],
    receipt: &str,
    transport: &str,
    updates: &std::collections::HashMap<String, (String, String)>,
) -> Result<(), StoreError> {
    let mut conn =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(db)).await?;
    let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
    for id in ids {
        let watch: Option<String> =
            sqlx::query_scalar("SELECT watch FROM push_grants WHERE id=? AND NOT paused")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((old, new)) = watch.as_ref().and_then(|w| updates.get(w)) else {
            continue;
        };
        sqlx::query("INSERT INTO pending_pushes(receipt,grant_id,old_oid,new_oid,transport) VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING")
            .bind(receipt).bind(id).bind(old).bind(new).bind(transport).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
