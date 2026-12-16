// SPDX-License-Identifier: GPL-3.0-or-later
use super::{SqlitePool, Store, StoreError};
use jewel_core::{allows, Permission, Role};
use serde::Serialize;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS git_keys (
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id),
        title TEXT NOT NULL, fingerprint TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct GitKey {
    id: String,
    title: String,
    fingerprint: String,
    created_at: String,
}

impl Store {
    pub async fn git_keys(&self, user: &str) -> Result<Vec<GitKey>, StoreError> {
        Ok(sqlx::query_as("SELECT id,title,fingerprint,created_at FROM git_keys WHERE user_id=? ORDER BY rowid DESC")
            .bind(user).fetch_all(&self.pool).await?)
    }

    pub async fn add_git_key(
        &self,
        user: &str,
        title: &str,
        fingerprint: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = sqlx::query(
            "INSERT OR IGNORE INTO git_keys(id,user_id,title,fingerprint)
            SELECT ?,?,?,? WHERE (SELECT count(*) FROM git_keys WHERE user_id=?) < 32",
        )
        .bind(uuid::Uuid::now_v7().to_string())
        .bind(user)
        .bind(title)
        .bind(fingerprint)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','git.key.add','actor',?,'fingerprint',?))")
            .bind(user).bind(fingerprint).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn remove_git_key(&self, user: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let fp: String = sqlx::query_scalar(
            "DELETE FROM git_keys WHERE user_id=? AND id=? RETURNING fingerprint",
        )
        .bind(user)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','git.key.remove','actor',?,'fingerprint',?))")
            .bind(user).bind(fp).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn git_key_owner(&self, fp: &str) -> Result<Option<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT k.user_id FROM git_keys k JOIN auth_accounts a ON a.user_id=k.user_id JOIN users u ON u.id=k.user_id
            WHERE k.fingerprint=? AND a.must_change_password=0 AND u.kind='human'").bind(fp).fetch_optional(&self.pool).await?)
    }

    pub async fn git_access(
        &self,
        user: &str,
        owner: &str,
        name: &str,
        write: bool,
    ) -> Result<bool, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::git_access_in(&mut conn, user, owner, name, write).await
    }

    pub(super) async fn git_access_in(
        conn: &mut sqlx::SqliteConnection,
        user: &str,
        owner: &str,
        name: &str,
        write: bool,
    ) -> Result<bool, StoreError> {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT CASE
            WHEN u.is_superadmin OR (o.id IS NULL AND u.username=r.owner) THEN 'owner'
            WHEN m.role IS NOT NULL THEN m.role WHEN r.visibility IN ('public','internal') THEN 'guest'
            ELSE 'none' END FROM repositories r JOIN users u ON u.id=? AND u.kind='human'
            LEFT JOIN organizations o ON o.slug=r.owner
            LEFT JOIN organization_memberships m ON m.organization_id=o.id AND m.user_id=u.id
            WHERE r.owner=? AND r.name=?",
        )
        .bind(user)
        .bind(owner)
        .bind(name)
        .fetch_optional(conn)
        .await?;
        let role = match role.as_deref() {
            Some("owner" | "admin") => Role::Owner,
            Some("maintainer") => Role::Maintainer,
            Some("developer" | "write") => Role::Developer,
            Some("reporter" | "read") => Role::Reporter,
            Some("guest") => Role::Guest,
            _ => return Ok(false),
        };
        Ok(allows(
            role,
            if write {
                Permission::Push
            } else {
                Permission::Read
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn git_access_respects_org_roles_visibility_and_account_kind() {
        let path = std::env::temp_dir().join(format!("jewel-git-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        sqlx::query("INSERT INTO users(id,username,display_name,kind) VALUES ('a','alice','Alice','human'),('b','bot','Bot','agent')").execute(&store.pool).await.unwrap();
        store
            .create_repository("1", "alice", "site", "main", "private")
            .await
            .unwrap();
        store
            .create_repository("2", "team", "site", "main", "private")
            .await
            .unwrap();
        store
            .create_repository("3", "team", "docs", "main", "public")
            .await
            .unwrap();
        sqlx::query("INSERT INTO organizations(id,slug,name) VALUES ('org','team','Team')")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.git_access("a", "alice", "site", true).await.unwrap());
        assert!(!store.git_access("a", "team", "site", false).await.unwrap());
        assert!(store.git_access("a", "team", "docs", false).await.unwrap());
        assert!(!store.git_access("a", "team", "docs", true).await.unwrap());
        sqlx::query("INSERT INTO organization_memberships VALUES ('org','a','reporter'),('org','b','owner')").execute(&store.pool).await.unwrap();
        assert!(store.git_access("a", "team", "site", false).await.unwrap());
        assert!(!store.git_access("a", "team", "site", true).await.unwrap());
        assert!(!store.git_access("b", "team", "site", true).await.unwrap());
        sqlx::query("UPDATE organization_memberships SET role='developer' WHERE user_id='a'")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.git_access("a", "team", "site", true).await.unwrap());
        store.pool.close().await;
        std::fs::remove_file(path).unwrap();
    }
}
