// SPDX-License-Identifier: GPL-3.0-or-later
//! Journal for direct checkpoint appends. Native publications own both refs
//! and use their separate PR journal; neither may overtake an unresolved append.
use super::{ReplayReader, Store, StoreError, TaskRecord};
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS checkpoint_intents (
        attempt TEXT PRIMARY KEY, run_id TEXT UNIQUE NOT NULL REFERENCES runs(id),
        repository_id TEXT NOT NULL REFERENCES repositories(id), actor TEXT NOT NULL,
        business_commit TEXT NOT NULL, previous_commit TEXT, checkpoint TEXT NOT NULL,
        redactions INTEGER NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow, PartialEq, Eq)]
pub struct CheckpointIntent {
    pub run_id: String,
    pub repository_id: String,
    pub business_commit: String,
    pub previous_commit: Option<String>,
    pub checkpoint: String,
    pub redactions: i64,
}

async fn authorized(
    tx: &mut Transaction<'_, Sqlite>,
    reader: &ReplayReader,
    run: &str,
    write: bool,
) -> Result<TaskRecord, StoreError> {
    if reader.check_run(tx, run).await?.member().is_some() && write {
        return Err(StoreError::Forbidden);
    }
    if write {
        Store::run_in(tx, run).await?;
    }
    Store::task_for_run_in(tx, run).await
}

impl Store {
    pub async fn checkpoint_task(
        &self,
        reader: &ReplayReader,
        run: &str,
        write: bool,
    ) -> Result<TaskRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        authorized(&mut tx, reader, run, write).await
    }

    /// Called only after Git has prepared both ref locks. Commit this decision
    /// before allowing Git to publish, even if the HTTP client disconnects.
    pub async fn reserve_checkpoint(
        &self,
        reader: &ReplayReader,
        task: &TaskRecord,
        intent: &CheckpointIntent,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if authorized(&mut tx, reader, &intent.run_id, true).await? != *task
            || task.repository_id != intent.repository_id
        {
            return Err(StoreError::RunChanged);
        }
        let attempt = uuid::Uuid::now_v7().to_string();
        let inserted = sqlx::query("INSERT INTO checkpoint_intents(attempt,run_id,repository_id,actor,business_commit,previous_commit,checkpoint,redactions)
            SELECT ?1,?2,?3,?4,?5,?6,?7,?8 WHERE NOT EXISTS(SELECT 1 FROM publication_intents WHERE run_id=?2)
            AND NOT EXISTS(SELECT 1 FROM switching_repositories WHERE repository_id=?3)
            ON CONFLICT(run_id) DO NOTHING")
            .bind(&attempt).bind(&intent.run_id).bind(&intent.repository_id).bind(reader.actor())
            .bind(&intent.business_commit).bind(&intent.previous_commit).bind(&intent.checkpoint)
            .bind(intent.redactions).execute(&mut *tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::RunChanged);
        }
        tx.commit().await?;
        Ok(attempt)
    }

    pub async fn pending_checkpoints(&self, startup: bool) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT attempt FROM checkpoint_intents WHERE ? OR created_at<=datetime('now','-30 seconds') ORDER BY rowid")
            .bind(startup).fetch_all(&self.pool).await?)
    }

    /// Finalization records a decision already made. It never authorizes new
    /// Git writes and must remain possible after the original session expires.
    pub async fn resolve_checkpoint(
        &self,
        attempt: &str,
        inspect: impl FnOnce(&TaskRecord, &CheckpointIntent) -> Result<bool, StoreError>,
    ) -> Result<(), StoreError> {
        // The intent excludes both publishers. Do not hold SQLite's writer
        // lock (or even an open read transaction) while probing Git on disk.
        let mut tx = self.pool.begin().await?;
        let Some(intent) = sqlx::query_as::<_, CheckpointIntent>(
            "SELECT * FROM checkpoint_intents WHERE attempt=?",
        )
        .bind(attempt)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(());
        };
        let run = &intent.run_id;
        let task = Self::task_for_run_in(&mut tx, run).await?;
        if task.repository_id != intent.repository_id {
            return Err(StoreError::RunChanged);
        }
        tx.commit().await?;
        let published = inspect(&task, &intent)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(current) = sqlx::query_as::<_, CheckpointIntent>(
            "SELECT * FROM checkpoint_intents WHERE attempt=?",
        )
        .bind(attempt)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(()); // A concurrent finalizer already consumed this attempt.
        };
        if current != intent || Self::task_for_run_in(&mut tx, run).await? != task {
            return Err(StoreError::RunChanged);
        }
        if published {
            // Never copy an unknown state into the event log. Preserve the
            // intent for reconciliation after the run has been repaired.
            Self::run_in(&mut tx, run).await?;
            let event = serde_json::json!({"kind":"checkpoint.appended", "run_id":run,
                "business_commit":intent.business_commit, "checkpoint":intent.checkpoint,
                "redactions":intent.redactions})
            .to_string();
            sqlx::query("INSERT INTO run_events(run_id,sequence,state,message)
                SELECT id, (SELECT coalesce(max(sequence), -1)+1 FROM run_events WHERE run_id=r.id), state, ?
                FROM runs r WHERE id=?").bind(&event).bind(run).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO audit_log(event) SELECT json_set(?, '$.actor', actor) FROM checkpoint_intents WHERE attempt=?")
                .bind(event).bind(attempt).execute(&mut *tx).await?;
        }
        sqlx::query("DELETE FROM checkpoint_intents WHERE attempt=?")
            .bind(attempt)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
