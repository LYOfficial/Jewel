// SPDX-License-Identifier: GPL-3.0-or-later
//! Only provider-verified links participate in authentication and attribution.
use super::{hash_token, random_token, MasterKey, Store, StoreError};
use sqlx::SqlitePool;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // Do not promote legacy, caller-supplied external_identities to login methods.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS oauth_clients (
        provider TEXT PRIMARY KEY CHECK(provider IN ('github','gitee')),
        client_id TEXT NOT NULL, secret BLOB NOT NULL, generation TEXT NOT NULL)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS oauth_links (
        provider TEXT NOT NULL CHECK(provider IN ('github','gitee')), external_id TEXT NOT NULL,
        user_id TEXT NOT NULL REFERENCES users(id), login TEXT NOT NULL,
        linked_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY(provider, external_id),
        UNIQUE(user_id, provider))",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS contributor_aliases (
        provider TEXT NOT NULL, external_id TEXT NOT NULL, email TEXT NOT NULL COLLATE NOCASE,
        PRIMARY KEY(provider, external_id, email), FOREIGN KEY(provider,external_id)
        REFERENCES oauth_links(provider,external_id) ON DELETE CASCADE)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct OAuthClient {
    pub client_id: String,
    pub generation: String,
    secret: Vec<u8>,
}

impl OAuthClient {
    pub fn secret(&self, provider: &str, key: &MasterKey) -> Result<String, StoreError> {
        let aad = format!("oauth:{provider}:{}", self.client_id);
        String::from_utf8(key.open(&self.secret, aad.as_bytes())?)
            .map_err(|_| StoreError::Encryption)
    }
}

pub struct ProviderProfile {
    pub external_id: String,
    pub login: String,
    pub verified_emails: Vec<String>,
}

#[derive(serde::Serialize, sqlx::FromRow)]
pub struct Link {
    provider: String,
    external_id: String,
    login: String,
    linked_at: String,
    aliases: i64,
}

impl Store {
    pub async fn oauth_client(&self, provider: &str) -> Result<Option<OAuthClient>, StoreError> {
        Ok(
            sqlx::query_as(
                "SELECT client_id,generation,secret FROM oauth_clients WHERE provider=?",
            )
            .bind(provider)
            .fetch_optional(&self.pool)
            .await?,
        )
    }

    pub async fn configure_oauth(
        &self,
        actor: &str,
        provider: &str,
        credentials: Option<(&str, &str, &MasterKey)>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some((client, secret, key)) = credentials {
            let aad = format!("oauth:{provider}:{client}");
            let ciphertext = key.seal(secret.as_bytes(), aad.as_bytes())?;
            sqlx::query("INSERT INTO oauth_clients(provider,client_id,secret,generation) VALUES(?,?,?,?)
                ON CONFLICT(provider) DO UPDATE SET client_id=excluded.client_id,secret=excluded.secret,generation=excluded.generation")
                .bind(provider).bind(client).bind(ciphertext).bind(random_token(24)).execute(&mut *tx).await?;
        } else {
            sqlx::query("DELETE FROM oauth_clients WHERE provider=?")
                .bind(provider)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','oauth.config','actor',?,'provider',?,'enabled',?))")
            .bind(actor).bind(provider).bind(credentials.is_some()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn oauth_links(&self, user: &str) -> Result<Vec<Link>, StoreError> {
        Ok(sqlx::query_as("SELECT l.*,(SELECT count(*) FROM contributor_aliases a WHERE a.provider=l.provider AND a.external_id=l.external_id) AS aliases
            FROM oauth_links l WHERE l.user_id=? ORDER BY provider").bind(user).fetch_all(&self.pool).await?)
    }

    pub async fn unlink_oauth(&self, user: &str, provider: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = sqlx::query("DELETE FROM oauth_links WHERE user_id=? AND provider=? AND (
            EXISTS(SELECT 1 FROM auth_accounts WHERE user_id=?) OR EXISTS(
            SELECT 1 FROM oauth_links JOIN oauth_clients USING(provider) WHERE user_id=? AND provider<>?))")
            .bind(user).bind(provider).bind(user).bind(user).bind(provider).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidTransition(
                "关联不存在或是唯一的登录方式".into(),
            ));
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','oauth.unlink','actor',?,'provider',?))")
            .bind(user).bind(provider).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    // A link requires the original authenticated session. Login can only resolve
    // an existing stable ID, never a matching login name or email address.
    pub async fn finish_oauth(
        &self,
        provider: &str,
        generation: &str,
        profile: ProviderProfile,
        session: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM oauth_clients WHERE provider=? AND generation=?)",
        )
        .bind(provider)
        .bind(generation)
        .fetch_one(&mut *tx)
        .await?;
        if !current {
            return Err(StoreError::Conflict);
        }
        let id = &profile.external_id;
        let linked: Option<String> = sqlx::query_scalar(
            "SELECT user_id FROM oauth_links WHERE provider=? AND external_id=?",
        )
        .bind(provider)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let user = if let Some(token) = session {
            let user: String = sqlx::query_scalar("SELECT s.user_id FROM auth_sessions s JOIN auth_accounts a ON a.user_id=s.user_id WHERE token_hash=? AND expires_at>CURRENT_TIMESTAMP AND NOT must_change_password")
                .bind(hash_token(token)).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
            if linked.as_ref().is_some_and(|v| v != &user) {
                return Err(StoreError::Conflict);
            }
            if linked.is_none() {
                let result = sqlx::query("INSERT OR IGNORE INTO oauth_links(provider,external_id,user_id,login) VALUES(?,?,?,?)")
                    .bind(provider).bind(id).bind(&user).bind(&profile.login).execute(&mut *tx).await?;
                if result.rows_affected() != 1 {
                    return Err(StoreError::Conflict);
                }
            }
            user
        } else {
            linked.ok_or(StoreError::NotFound)?
        };
        sqlx::query("UPDATE oauth_links SET login=? WHERE provider=? AND external_id=?")
            .bind(&profile.login)
            .bind(provider)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM contributor_aliases WHERE provider=? AND external_id=?")
            .bind(provider)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for address in profile.verified_emails {
            sqlx::query("INSERT OR IGNORE INTO contributor_aliases(provider,external_id,email) VALUES(?,?,?)")
                .bind(provider).bind(id).bind(address.to_ascii_lowercase()).execute(&mut *tx).await?;
        }
        let token = if session.is_none() {
            let token = random_token(32);
            sqlx::query("INSERT INTO auth_sessions(token_hash,user_id,expires_at) VALUES(?,?,datetime('now','+30 days'))")
                .bind(hash_token(&token)).bind(&user).execute(&mut *tx).await?;
            Some(token)
        } else {
            None
        };
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind',?,'actor',?,'provider',?,'external_id',?))")
            .bind(if session.is_none() {"oauth.login"} else {"oauth.link"}).bind(user).bind(provider).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(token)
    }
}
