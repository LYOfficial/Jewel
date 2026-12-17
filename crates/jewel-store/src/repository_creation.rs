// SPDX-License-Identifier: GPL-3.0-or-later
//! A creation intent outlives both a cancelled HTTP request and a failed COMMIT.
use super::*;
use sqlx::{Sqlite, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS repository_creations (
        id TEXT PRIMARY KEY, owner TEXT NOT NULL, name TEXT NOT NULL, default_branch TEXT NOT NULL,
        visibility TEXT NOT NULL, nonce TEXT UNIQUE NOT NULL, UNIQUE(owner COLLATE NOCASE,name COLLATE NOCASE))")
        .execute(pool).await?;
    Ok(())
}

#[derive(sqlx::FromRow, PartialEq)]
pub struct RepositoryCreation {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub default_branch: String,
    pub visibility: String,
    pub nonce: String,
}

async fn authorize(
    tx: &mut Transaction<'_, Sqlite>,
    session: Option<&str>,
    owner: &str,
) -> Result<(), StoreError> {
    let actor = audit_actor();
    let allowed = match session {
        Some(token) => {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM users u JOIN auth_sessions s ON s.user_id=u.id
             JOIN auth_accounts a ON a.user_id=u.id WHERE u.id=? AND u.kind='human'
             AND s.token_hash=? AND s.expires_at>CURRENT_TIMESTAMP AND NOT a.must_change_password
             AND (u.is_superadmin OR (u.username=? AND NOT EXISTS(
                 SELECT 1 FROM organizations o WHERE o.slug=u.username))))",
            )
            .bind(actor)
            .bind(hash_token(token))
            .bind(owner)
            .fetch_one(&mut **tx)
            .await?
        }
        None => matches!(actor.as_str(), "api-token" | "system"),
    };
    allowed.then_some(()).ok_or(StoreError::Forbidden)
}

fn validate(owner: &str, name: &str, branch: &str, visibility: &str) -> Result<(), StoreError> {
    validate_name(owner, "owner")?;
    validate_name(name, "repository name")?;
    if branch.is_empty() || branch.contains(' ') {
        return Err(StoreError::InvalidValue("default branch".into()));
    }
    repository_members::validate_visibility(visibility)
}

async fn insert(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    owner: &str,
    name: &str,
    branch: &str,
    visibility: &str,
) -> Result<RepositoryRecord, StoreError> {
    sqlx::query_as(
        "INSERT INTO repositories (id,owner,name,default_branch,visibility)
        SELECT ?1,?2,?3,?4,?5 WHERE NOT EXISTS(
            SELECT 1 FROM users WHERE username=?2 COLLATE NOCASE AND kind='agent')
        ON CONFLICT DO NOTHING RETURNING *",
    )
    .bind(id)
    .bind(owner)
    .bind(name)
    .bind(branch)
    .bind(visibility)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::Conflict)
}

impl Store {
    /// Internal fixtures without a filesystem. HTTP uses journaled publication below.
    pub async fn create_repository(
        &self,
        id: &str,
        owner: &str,
        name: &str,
        branch: &str,
        visibility: &str,
    ) -> Result<RepositoryRecord, StoreError> {
        if audit_actor() != "system" {
            return Err(StoreError::Forbidden);
        }
        validate(owner, name, branch, visibility)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = insert(&mut tx, id, owner, name, branch, visibility).await?;
        tx.commit().await?;
        Ok(row)
    }

    pub async fn begin_repository_creation(
        &self,
        session: Option<&str>,
        owner: &str,
        name: &str,
        branch: &str,
        visibility: &str,
    ) -> Result<RepositoryCreation, StoreError> {
        validate(owner, name, branch, visibility)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        authorize(&mut tx, session, owner).await?;
        let intent = sqlx::query_as("INSERT INTO repository_creations(id,owner,name,default_branch,visibility,nonce)
            SELECT ?1,?2,?3,?4,?5,lower(hex(randomblob(32)))
            WHERE NOT EXISTS(SELECT 1 FROM repositories WHERE owner=?2 COLLATE NOCASE AND name=?3 COLLATE NOCASE)
            AND NOT EXISTS(SELECT 1 FROM import_installs p JOIN import_items i ON p.item_id=i.id
                WHERE i.target_owner=?2 COLLATE NOCASE AND i.target_name=?3 COLLATE NOCASE)
            AND NOT EXISTS(SELECT 1 FROM users WHERE username=?2 COLLATE NOCASE AND kind='agent')
            ON CONFLICT DO NOTHING RETURNING *")
            .bind(uuid::Uuid::now_v7().to_string()).bind(owner).bind(name).bind(branch).bind(visibility)
            .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        tx.commit().await?;
        Ok(intent)
    }

    pub async fn publish_repository(
        &self,
        intent: &RepositoryCreation,
        session: Option<&str>,
        install: impl FnOnce() -> Result<(), StoreError>,
    ) -> Result<RepositoryRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        authorize(&mut tx, session, &intent.owner).await?;
        let current: Option<RepositoryCreation> =
            sqlx::query_as("SELECT * FROM repository_creations WHERE id=?")
                .bind(&intent.id)
                .fetch_optional(&mut *tx)
                .await?;
        if current.as_ref() != Some(intent) {
            return Err(StoreError::Conflict);
        }
        let row = insert(
            &mut tx,
            &intent.id,
            &intent.owner,
            &intent.name,
            &intent.default_branch,
            &intent.visibility,
        )
        .await?;
        schedules::audit(
            &mut tx,
            serde_json::json!({"event":"repository.created", "actor":audit_actor(),
            "repository_id":row.id, "owner":row.owner, "name":row.name,
            "default_branch":row.default_branch, "visibility":row.visibility}),
        )
        .await?;
        install()?;
        tx.commit().await?;
        Ok(row)
    }

    pub async fn pending_repository_creations(&self) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT id FROM repository_creations")
            .fetch_all(&self.pool)
            .await?)
    }

    // Wait for any outstanding SQLx COMMIT before deciding the fate of a renamed directory.
    pub async fn resolve_repository_creation(
        &self,
        id: &str,
        resolve: impl FnOnce(&RepositoryCreation, bool) -> Result<(), StoreError>,
    ) -> Result<Option<RepositoryCreation>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(intent): Option<RepositoryCreation> =
            sqlx::query_as("SELECT * FROM repository_creations WHERE id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        else {
            return Ok(None);
        };
        let rows: Vec<RepositoryRecord> = sqlx::query_as(
            "SELECT * FROM repositories WHERE id=?
            OR (owner=? COLLATE NOCASE AND name=? COLLATE NOCASE)",
        )
        .bind(id)
        .bind(&intent.owner)
        .bind(&intent.name)
        .fetch_all(&mut *tx)
        .await?;
        let published = match rows.as_slice() {
            [] => false,
            [r] if r.id == id
                && r.owner == intent.owner
                && r.name == intent.name
                && r.default_branch == intent.default_branch =>
            {
                true
            }
            _ => return Err(StoreError::Conflict),
        };
        resolve(&intent, published)?;
        tx.commit().await?;
        Ok(Some(intent))
    }

    pub async fn finish_repository_creation(
        &self,
        intent: &RepositoryCreation,
    ) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM repository_creations WHERE id=? AND nonce=?")
            .bind(&intent.id)
            .bind(&intent.nonce)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
