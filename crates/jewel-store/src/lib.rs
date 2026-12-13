// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent storage foundations used by Jewel.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqlitePool,
};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("invalid master key: expected 32 raw bytes encoded as base64")]
    InvalidMasterKey,
    #[error("encryption failed")]
    Encryption,
    #[error("record not found")]
    NotFound,
    #[error("record already exists")]
    Conflict,
    #[error("invalid value: {0}")]
    InvalidValue(String),
    #[error("invalid run transition: {0}")]
    InvalidTransition(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct RepositoryRecord {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub default_branch: String,
    pub visibility: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct TaskRecord {
    pub id: String,
    pub repository_id: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub title: String,
    pub description: String,
    pub mode: String,
    pub merge_policy: String,
    pub max_rework: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct RunRecord {
    pub id: String,
    pub task_id: String,
    pub state: String,
    pub rework_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct RunEventRecord {
    pub sequence: i64,
    pub state: String,
    pub message: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct CreateTaskInput<'a> {
    pub owner: &'a str,
    pub repository: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub mode: &'a str,
    pub merge_policy: &'a str,
    pub max_rework: u8,
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}
impl Store {
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path.as_ref())
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&pool)
            .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS audit_log (id INTEGER PRIMARY KEY AUTOINCREMENT, event TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS repositories (id TEXT PRIMARY KEY, owner TEXT NOT NULL, name TEXT NOT NULL, default_branch TEXT NOT NULL, visibility TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, UNIQUE(owner, name))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS tasks (id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id), title TEXT NOT NULL, description TEXT NOT NULL, mode TEXT NOT NULL, merge_policy TEXT NOT NULL, max_rework INTEGER NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS runs (id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), state TEXT NOT NULL, rework_count INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS run_events (run_id TEXT NOT NULL REFERENCES runs(id), sequence INTEGER NOT NULL, state TEXT NOT NULL, message TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY(run_id, sequence))").execute(&pool).await?;
        Ok(Self { pool })
    }
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
    pub async fn append_audit(&self, event: &str) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO audit_log (event) VALUES (?)")
            .bind(event)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Flush the WAL before an operator copies the database for a backup.
    pub async fn checkpoint(&self) -> Result<(), StoreError> {
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn create_repository(
        &self,
        id: &str,
        owner: &str,
        name: &str,
        default_branch: &str,
        visibility: &str,
    ) -> Result<RepositoryRecord, StoreError> {
        validate_name(owner, "owner")?;
        validate_name(name, "repository name")?;
        if default_branch.is_empty() || default_branch.contains(' ') {
            return Err(StoreError::InvalidValue("default branch".into()));
        }
        if !matches!(visibility, "private" | "internal" | "public") {
            return Err(StoreError::InvalidValue("visibility".into()));
        }
        let result = sqlx::query("INSERT INTO repositories (id, owner, name, default_branch, visibility) VALUES (?, ?, ?, ?, ?)")
            .bind(id).bind(owner).bind(name).bind(default_branch).bind(visibility)
            .execute(&self.pool).await;
        match result {
            Ok(_) => self.repository(id).await,
            Err(sqlx::Error::Database(error))
                if error.message().to_ascii_lowercase().contains("unique") =>
            {
                Err(StoreError::Conflict)
            }
            Err(error) => Err(StoreError::Database(error)),
        }
    }

    pub async fn repository(&self, id: &str) -> Result<RepositoryRecord, StoreError> {
        sqlx::query_as("SELECT id, owner, name, default_branch, visibility, created_at FROM repositories WHERE id = ?")
            .bind(id).fetch_optional(&self.pool).await?.ok_or(StoreError::NotFound)
    }

    pub async fn repositories(&self) -> Result<Vec<RepositoryRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT id, owner, name, default_branch, visibility, created_at FROM repositories ORDER BY created_at DESC")
            .fetch_all(&self.pool).await?)
    }

    pub async fn create_task(
        &self,
        id: &str,
        input: &CreateTaskInput<'_>,
    ) -> Result<TaskRecord, StoreError> {
        if input.title.trim().is_empty()
            || input.title.len() > 200
            || input.description.len() > 100_000
        {
            return Err(StoreError::InvalidValue("task title or description".into()));
        }
        if !matches!(input.mode, "single" | "group") {
            return Err(StoreError::InvalidValue("task mode".into()));
        }
        if !matches!(
            input.merge_policy,
            "auto" | "human_required" | "agent_plus_human"
        ) {
            return Err(StoreError::InvalidValue("merge policy".into()));
        }
        if input.max_rework > 20 {
            return Err(StoreError::InvalidValue("max rework".into()));
        }
        let repository: (String, String, String) =
            sqlx::query_as("SELECT id, owner, name FROM repositories WHERE owner = ? AND name = ?")
                .bind(input.owner)
                .bind(input.repository)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(StoreError::NotFound)?;
        sqlx::query("INSERT INTO tasks (id, repository_id, title, description, mode, merge_policy, max_rework) VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(id)
            .bind(repository.0)
            .bind(input.title)
            .bind(input.description)
            .bind(input.mode)
            .bind(input.merge_policy)
            .bind(input.max_rework)
            .execute(&self.pool).await?;
        self.task(id).await
    }

    pub async fn task(&self, id: &str) -> Result<TaskRecord, StoreError> {
        sqlx::query_as("SELECT t.id, t.repository_id, r.owner AS repository_owner, r.name AS repository_name, t.title, t.description, t.mode, t.merge_policy, t.max_rework, t.created_at FROM tasks t JOIN repositories r ON r.id = t.repository_id WHERE t.id = ?")
            .bind(id).fetch_optional(&self.pool).await?.ok_or(StoreError::NotFound)
    }

    pub async fn tasks(&self) -> Result<Vec<TaskRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT t.id, t.repository_id, r.owner AS repository_owner, r.name AS repository_name, t.title, t.description, t.mode, t.merge_policy, t.max_rework, t.created_at FROM tasks t JOIN repositories r ON r.id = t.repository_id ORDER BY t.created_at DESC")
            .fetch_all(&self.pool).await?)
    }

    pub async fn create_run(&self, id: &str, task_id: &str) -> Result<RunRecord, StoreError> {
        self.task(task_id).await?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query("INSERT INTO runs (id, task_id, state) VALUES (?, ?, 'Created')")
            .bind(id)
            .bind(task_id)
            .execute(&mut *transaction)
            .await?;
        sqlx::query("INSERT INTO run_events (run_id, sequence, state, message) VALUES (?, 0, 'Created', 'run created')")
            .bind(id).execute(&mut *transaction).await?;
        transaction.commit().await?;
        self.run(id).await
    }

    pub async fn run(&self, id: &str) -> Result<RunRecord, StoreError> {
        sqlx::query_as("SELECT id, task_id, state, rework_count, created_at, updated_at FROM runs WHERE id = ?")
            .bind(id).fetch_optional(&self.pool).await?.ok_or(StoreError::NotFound)
    }

    pub async fn runs(&self) -> Result<Vec<RunRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT id, task_id, state, rework_count, created_at, updated_at FROM runs ORDER BY created_at DESC")
            .fetch_all(&self.pool).await?)
    }

    pub async fn run_events(&self, id: &str) -> Result<Vec<RunEventRecord>, StoreError> {
        self.run(id).await?;
        Ok(sqlx::query_as("SELECT sequence, state, message, created_at FROM run_events WHERE run_id = ? ORDER BY sequence")
            .bind(id).fetch_all(&self.pool).await?)
    }

    pub async fn transition_run(
        &self,
        id: &str,
        next: jewel_core::RunState,
        message: &str,
    ) -> Result<RunRecord, StoreError> {
        let mut transaction = self.pool.begin().await?;
        let current: RunRecord = sqlx::query_as(
            "SELECT id, task_id, state, rework_count, created_at, updated_at FROM runs WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(StoreError::NotFound)?;
        let current_state = parse_run_state(&current.state)?;
        jewel_core::transition(current_state, next)
            .map_err(|error| StoreError::InvalidTransition(error.to_string()))?;
        let state = serde_json::to_string(&next)
            .map_err(|error| StoreError::InvalidValue(error.to_string()))?
            .trim_matches('"')
            .to_owned();
        let sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence), -1) + 1 FROM run_events WHERE run_id = ?",
        )
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        sqlx::query("UPDATE runs SET state = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
            .bind(&state)
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        sqlx::query(
            "INSERT INTO run_events (run_id, sequence, state, message) VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(sequence)
        .bind(&state)
        .bind(message)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        self.run(id).await
    }
}

fn parse_run_state(value: &str) -> Result<jewel_core::RunState, StoreError> {
    serde_json::from_str(&format!("\"{value}\""))
        .map_err(|error| StoreError::InvalidValue(error.to_string()))
}

fn validate_name(value: &str, field: &str) -> Result<(), StoreError> {
    if value.is_empty()
        || value.len() > 100
        || value == "."
        || value == ".."
        || value.chars().any(|character| {
            !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
        })
    {
        return Err(StoreError::InvalidValue(field.into()));
    }
    Ok(())
}

#[derive(Clone)]
pub struct MasterKey([u8; 32]);
impl MasterKey {
    pub fn from_base64(value: &str) -> Result<Self, StoreError> {
        BASE64
            .decode(value)
            .map_err(|_| StoreError::InvalidMasterKey)?
            .try_into()
            .map(Self)
            .map_err(|_| StoreError::InvalidMasterKey)
    }
    pub fn generate() -> Self {
        let mut key = [0; 32];
        rand::thread_rng().fill_bytes(&mut key);
        Self(key)
    }
    pub fn to_base64(&self) -> String {
        BASE64.encode(self.0)
    }
    pub fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, StoreError> {
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        let mut nonce = [0; 24];
        rand::thread_rng().fill_bytes(&mut nonce);
        let encrypted = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                chacha20poly1305::aead::Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| StoreError::Encryption)?;
        Ok([nonce.as_slice(), encrypted.as_slice()].concat())
    }
    pub fn open(&self, ciphertext: &[u8], aad: &[u8]) -> Result<Vec<u8>, StoreError> {
        if ciphertext.len() < 24 {
            return Err(StoreError::Encryption);
        }
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        cipher
            .decrypt(
                XNonce::from_slice(&ciphertext[..24]),
                chacha20poly1305::aead::Payload {
                    msg: &ciphertext[24..],
                    aad,
                },
            )
            .map_err(|_| StoreError::Encryption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn sqlite_is_repeatable() {
        let path = std::env::temp_dir().join(format!("jewel-store-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store.append_audit("test").await.unwrap();
        drop(store);
        let store = Store::connect(&path).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 1);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn repository_task_run_records_are_replayable() {
        let path = std::env::temp_dir().join(format!("jewel-records-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        let repository = store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        assert_eq!(repository.name, "api");
        let task = store
            .create_task(
                "task-1",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "Add health version",
                    description: "Expose a version from healthz",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await
            .unwrap();
        let run = store.create_run("run-1", &task.id).await.unwrap();
        assert_eq!(run.state, "Created");
        store
            .transition_run("run-1", jewel_core::RunState::Queued, "queued")
            .await
            .unwrap();
        let events = store.run_events("run-1").await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].state, "Queued");
        assert!(store
            .transition_run("run-1", jewel_core::RunState::Succeeded, "invalid")
            .await
            .is_err());
        drop(store);
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn encryption_round_trip_and_tamper_detection() {
        let key = MasterKey::generate();
        let sealed = key.seal(b"payload", b"repo").unwrap();
        assert_eq!(key.open(&sealed, b"repo").unwrap(), b"payload");
        assert!(key.open(&sealed, b"other").is_err());
        let mut tampered = sealed;
        tampered[24] ^= 1;
        assert!(key.open(&tampered, b"repo").is_err());
    }
}
