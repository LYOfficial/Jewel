// SPDX-License-Identifier: GPL-3.0-or-later
//! Durable path decisions for the single volume owner and standalone receive hooks.
use super::*;
use sqlx::{Connection, SqliteConnection};

impl Store {
    pub async fn recycled_repositories(&self) -> Result<Vec<RepositoryRecord>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let rows = sqlx::query_as::<_, RepositoryRecord>(
            "SELECT r.* FROM repository_trash t JOIN repositories r ON r.id=t.repository_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM repository_trash")
            .fetch_one(&mut *tx)
            .await?;
        if count != rows.len() as i64 {
            return Err(StoreError::Conflict);
        }
        for repo in &rows {
            repository_trash::check_idle(&mut tx, &repo.id, &repo.owner, &repo.name).await?;
        }
        Ok(rows)
    }

    /// Wait out any uncertain COMMIT before releasing the exclusive lease.
    pub async fn repository_path_state(
        &self,
        id: &str,
    ) -> Result<(RepositoryRecord, bool), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query_as("SELECT * FROM repositories WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        let hidden = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM repository_trash WHERE repository_id=?)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        Ok((row, hidden))
    }

    pub async fn has_trash_history(path: &Path) -> Result<bool, StoreError> {
        let mut db = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(path).read_only(true),
        )
        .await?;
        let migrated: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name IN ('repository_trash','repository_trash_versions'))",
        ).fetch_one(&mut db).await?;
        if !migrated {
            return Ok(false);
        }
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM repository_trash) OR EXISTS(SELECT 1 FROM repository_trash_versions)",
        ).fetch_one(&mut db).await?)
    }

    pub async fn receive_pin(&self, owner: &str, name: &str) -> Result<String, StoreError> {
        active_pin(&mut *self.pool.acquire().await?, owner, name).await
    }

    pub async fn check_receive_pin(
        path: &Path,
        owner: &str,
        name: &str,
        expected: &str,
    ) -> Result<bool, StoreError> {
        let mut db = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(path).read_only(true),
        )
        .await?;
        Ok(active_pin(&mut db, owner, name).await? == expected)
    }
}

async fn active_pin(
    db: &mut SqliteConnection,
    owner: &str,
    name: &str,
) -> Result<String, StoreError> {
    let pin: String = sqlx::query_scalar(
        "SELECT json_array(r.id,r.owner,r.name,v.generation) FROM active_repositories r
        LEFT JOIN repository_trash_versions v ON v.repository_id=r.id WHERE r.owner=? AND r.name=?",
    )
    .bind(owner)
    .bind(name)
    .fetch_optional(db)
    .await?
    .ok_or(StoreError::NotFound)?;
    Ok(hash_token(&pin))
}
