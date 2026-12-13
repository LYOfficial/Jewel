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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct PullRequestRecord {
    pub id: String,
    pub repository_id: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub title: String,
    pub body: String,
    pub source_branch: String,
    pub target_branch: String,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct ReviewRecord {
    pub id: String,
    pub pull_request_id: String,
    pub reviewer: String,
    pub decision: String,
    pub body: String,
    pub submitted_at: String,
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

#[derive(Debug, Clone)]
pub struct CreatePullRequestInput<'a> {
    pub owner: &'a str,
    pub repository: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub source_branch: &'a str,
    pub target_branch: &'a str,
}

#[derive(Debug, Clone)]
pub struct CreateReviewInput<'a> {
    pub pull_request_id: &'a str,
    pub reviewer: &'a str,
    pub decision: &'a str,
    pub body: &'a str,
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
        sqlx::query("CREATE TABLE IF NOT EXISTS pull_requests (id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id), title TEXT NOT NULL, body TEXT NOT NULL, source_branch TEXT NOT NULL, target_branch TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'open', created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS reviews (id TEXT PRIMARY KEY, pull_request_id TEXT NOT NULL REFERENCES pull_requests(id), reviewer TEXT NOT NULL, decision TEXT NOT NULL, body TEXT NOT NULL, submitted_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS external_identities (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, provider TEXT NOT NULL, provider_user_id TEXT NOT NULL, login TEXT NOT NULL, verified_emails TEXT NOT NULL DEFAULT '[]', linked_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, UNIQUE(provider, provider_user_id))").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS import_jobs (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, provider TEXT NOT NULL, state TEXT NOT NULL, cursor TEXT, imported INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0, failed INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS import_items (id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES import_jobs(id), source_url TEXT NOT NULL, target_owner TEXT NOT NULL, target_name TEXT NOT NULL, state TEXT NOT NULL, error TEXT, UNIQUE(job_id, source_url))").execute(&pool).await?;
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

    pub async fn create_pull_request(
        &self,
        id: &str,
        input: &CreatePullRequestInput<'_>,
    ) -> Result<PullRequestRecord, StoreError> {
        if input.title.trim().is_empty()
            || input.title.len() > 200
            || input.body.len() > 100_000
            || input.source_branch.is_empty()
            || input.target_branch.is_empty()
            || input.source_branch.contains(' ')
            || input.target_branch.contains(' ')
        {
            return Err(StoreError::InvalidValue("pull request fields".into()));
        }
        let repository_id: String =
            sqlx::query_scalar("SELECT id FROM repositories WHERE owner = ? AND name = ?")
                .bind(input.owner)
                .bind(input.repository)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(StoreError::NotFound)?;
        sqlx::query("INSERT INTO pull_requests (id, repository_id, title, body, source_branch, target_branch) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(id)
            .bind(repository_id)
            .bind(input.title)
            .bind(input.body)
            .bind(input.source_branch)
            .bind(input.target_branch)
            .execute(&self.pool)
            .await
            .map_err(|error| match error {
                sqlx::Error::Database(database)
                    if database.message().to_ascii_lowercase().contains("unique") =>
                {
                    StoreError::Conflict
                }
                other => StoreError::Database(other),
            })?;
        self.pull_request(id).await
    }

    pub async fn pull_request(&self, id: &str) -> Result<PullRequestRecord, StoreError> {
        sqlx::query_as("SELECT p.id, p.repository_id, r.owner AS repository_owner, r.name AS repository_name, p.title, p.body, p.source_branch, p.target_branch, p.state, p.created_at, p.updated_at FROM pull_requests p JOIN repositories r ON r.id = p.repository_id WHERE p.id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn pull_requests(&self) -> Result<Vec<PullRequestRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT p.id, p.repository_id, r.owner AS repository_owner, r.name AS repository_name, p.title, p.body, p.source_branch, p.target_branch, p.state, p.created_at, p.updated_at FROM pull_requests p JOIN repositories r ON r.id = p.repository_id ORDER BY p.created_at DESC")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn create_review(
        &self,
        id: &str,
        input: &CreateReviewInput<'_>,
    ) -> Result<ReviewRecord, StoreError> {
        if input.reviewer.trim().is_empty()
            || input.reviewer.len() > 200
            || input.body.len() > 100_000
        {
            return Err(StoreError::InvalidValue("review fields".into()));
        }
        if !matches!(input.decision, "comment" | "approve" | "request_changes") {
            return Err(StoreError::InvalidValue("review decision".into()));
        }
        self.pull_request(input.pull_request_id).await?;
        sqlx::query("INSERT INTO reviews (id, pull_request_id, reviewer, decision, body) VALUES (?, ?, ?, ?, ?)")
            .bind(id)
            .bind(input.pull_request_id)
            .bind(input.reviewer)
            .bind(input.decision)
            .bind(input.body)
            .execute(&self.pool)
            .await?;
        self.review(id).await
    }

    pub async fn review(&self, id: &str) -> Result<ReviewRecord, StoreError> {
        sqlx::query_as("SELECT id, pull_request_id, reviewer, decision, body, submitted_at FROM reviews WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn reviews(&self, pull_request_id: &str) -> Result<Vec<ReviewRecord>, StoreError> {
        self.pull_request(pull_request_id).await?;
        Ok(sqlx::query_as("SELECT id, pull_request_id, reviewer, decision, body, submitted_at FROM reviews WHERE pull_request_id = ? ORDER BY submitted_at")
            .bind(pull_request_id)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn merge_pull_request(&self, id: &str) -> Result<PullRequestRecord, StoreError> {
        let mut transaction = self.pool.begin().await?;
        let state: String = sqlx::query_scalar("SELECT state FROM pull_requests WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(StoreError::NotFound)?;
        if state != "open" {
            return Err(StoreError::Conflict);
        }
        let approved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM reviews WHERE pull_request_id = ? AND decision = 'approve'",
        )
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        if approved == 0 {
            return Err(StoreError::InvalidTransition(
                "pull request requires an approving review".into(),
            ));
        }
        sqlx::query("UPDATE pull_requests SET state = 'merged', updated_at = CURRENT_TIMESTAMP WHERE id = ?")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.pull_request(id).await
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

    pub async fn task_for_run(&self, id: &str) -> Result<TaskRecord, StoreError> {
        sqlx::query_as(
            "SELECT t.id, t.repository_id, r.owner AS repository_owner, r.name AS repository_name, t.title, t.description, t.mode, t.merge_policy, t.max_rework, t.created_at FROM tasks t JOIN repositories r ON r.id = t.repository_id JOIN runs run ON run.task_id = t.id WHERE run.id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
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

    #[tokio::test]
    async fn pull_request_merge_requires_an_approval() {
        let path = std::env::temp_dir().join(format!("jewel-pr-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store
            .create_repository("repo-1", "acme", "api", "main", "private")
            .await
            .unwrap();
        let pull_request = store
            .create_pull_request(
                "pr-1",
                &CreatePullRequestInput {
                    owner: "acme",
                    repository: "api",
                    title: "Add health version",
                    body: "Expose a version from healthz",
                    source_branch: "feature/health",
                    target_branch: "main",
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            store.merge_pull_request(&pull_request.id).await,
            Err(StoreError::InvalidTransition(_))
        ));
        store
            .create_review(
                "review-1",
                &CreateReviewInput {
                    pull_request_id: &pull_request.id,
                    reviewer: "maintainer",
                    decision: "approve",
                    body: "looks good",
                },
            )
            .await
            .unwrap();
        let merged = store.merge_pull_request(&pull_request.id).await.unwrap();
        assert_eq!(merged.state, "merged");
        assert_eq!(store.reviews(&pull_request.id).await.unwrap().len(), 1);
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
