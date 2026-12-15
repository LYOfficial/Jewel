// SPDX-License-Identifier: GPL-3.0-or-later
use super::{MasterKey, SqlitePool, Store, StoreError};
use serde::Serialize;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn vault_is_owner_bound_and_rejects_swapped_ciphertext() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-keys-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let master = MasterKey::generate();
        for user in ["alice", "bob"] {
            store
                .create_user(
                    user,
                    &crate::CreateUserInput {
                        username: user,
                        display_name: user,
                        kind: "human",
                    },
                )
                .await?;
        }
        let a = store
            .save_personal_key("alice", "first", "fp", "pub", b"private-material", &master)
            .await?;
        assert!(store.personal_keys("bob").await?.is_empty());
        assert!(matches!(
            store.personal_key("bob", &a.id, &master).await,
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            store.remove_personal_key("bob", &a.id).await,
            Err(StoreError::NotFound)
        ));
        let b = store
            .save_personal_key("bob", "first", "fp", "pub", b"private-material", &master)
            .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(
            store.personal_key("alice", &a.id, &master).await?,
            b"private-material"
        );
        sqlx::query("UPDATE personal_ssh_keys SET ciphertext=(SELECT ciphertext FROM personal_ssh_keys WHERE id=?) WHERE id=?").bind(&a.id).bind(&b.id).execute(store.pool()).await?;
        assert!(matches!(
            store.personal_key("bob", &b.id, &master).await,
            Err(StoreError::Encryption)
        ));
        store.remove_personal_key("alice", &a.id).await?;
        assert!(matches!(
            store.personal_key("alice", &a.id, &master).await,
            Err(StoreError::NotFound)
        ));
        store.pool.close().await;
        let _ = std::fs::remove_file(path);
        Ok(())
    }
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS personal_ssh_keys (
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id),
        title TEXT NOT NULL, fingerprint TEXT NOT NULL, public_key TEXT NOT NULL,
        ciphertext BLOB NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        UNIQUE(user_id,title), UNIQUE(user_id,fingerprint))",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PersonalKey {
    pub id: String,
    title: String,
    fingerprint: String,
    public_key: String,
    created_at: String,
}

impl Store {
    pub async fn personal_keys(&self, user: &str) -> Result<Vec<PersonalKey>, StoreError> {
        Ok(sqlx::query_as("SELECT id,title,fingerprint,public_key,created_at FROM personal_ssh_keys WHERE user_id=? ORDER BY rowid DESC")
            .bind(user).fetch_all(&self.pool).await?)
    }

    pub async fn save_personal_key(
        &self,
        user: &str,
        title: &str,
        fingerprint: &str,
        public: &str,
        secret: &[u8],
        master: &MasterKey,
    ) -> Result<PersonalKey, StoreError> {
        let id = uuid::Uuid::now_v7().to_string();
        let encrypted = master.seal(secret, format!("personal-ssh:{user}:{id}").as_bytes())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let key = sqlx::query_as("INSERT OR IGNORE INTO personal_ssh_keys(id,user_id,title,fingerprint,public_key,ciphertext)
            SELECT ?,?,?,?,?,? WHERE (SELECT count(*) FROM personal_ssh_keys WHERE user_id=?)<32
            RETURNING id,title,fingerprint,public_key,created_at")
            .bind(&id).bind(user).bind(title).bind(fingerprint).bind(public).bind(encrypted).bind(user)
            .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','ssh.key.add','actor',?,'key_id',?))")
            .bind(user).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(key)
    }

    pub async fn personal_key(
        &self,
        user: &str,
        id: &str,
        master: &MasterKey,
    ) -> Result<Vec<u8>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let encrypted: Vec<u8> =
            sqlx::query_scalar("SELECT ciphertext FROM personal_ssh_keys WHERE user_id=? AND id=?")
                .bind(user)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        let key = master.open(&encrypted, format!("personal-ssh:{user}:{id}").as_bytes())?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','ssh.key.use','actor',?,'key_id',?))")
            .bind(user).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(key)
    }

    pub async fn remove_personal_key(&self, user: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if sqlx::query("DELETE FROM personal_ssh_keys WHERE user_id=? AND id=?")
            .bind(user)
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            != 1
        {
            return Err(StoreError::NotFound);
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','ssh.key.remove','actor',?,'key_id',?))")
            .bind(user).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
