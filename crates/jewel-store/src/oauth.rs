// SPDX-License-Identifier: GPL-3.0-or-later
//! Only provider-verified links participate in authentication and attribution.
use super::{admin_session, hash_token, human_session, random_token, MasterKey, Store, StoreError};
use sqlx::{Sqlite, SqlitePool, Transaction};

mod registration;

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
    // Deleting a client or a link must not restore the version of an older
    // disabled/unlinked state. Keep tombstones, never credentials, for CAS.
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS oauth_disabled_versions(
        provider TEXT PRIMARY KEY, version TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS oauth_client_removed AFTER DELETE ON oauth_clients BEGIN
            INSERT INTO oauth_disabled_versions VALUES(OLD.provider,hex(randomblob(32)))
            ON CONFLICT(provider) DO UPDATE SET version=excluded.version;
        END;
        CREATE TABLE IF NOT EXISTS oauth_link_versions(
            user_id TEXT REFERENCES users(id) ON DELETE CASCADE,provider TEXT NOT NULL,
            version TEXT NOT NULL,PRIMARY KEY(user_id,provider));
        CREATE TRIGGER IF NOT EXISTS oauth_link_added AFTER INSERT ON oauth_links BEGIN
            INSERT INTO oauth_link_versions VALUES(NEW.user_id,NEW.provider,hex(randomblob(32)))
            ON CONFLICT(user_id,provider) DO UPDATE SET version=excluded.version;
        END;
        CREATE TRIGGER IF NOT EXISTS oauth_link_removed AFTER DELETE ON oauth_links BEGIN
            INSERT INTO oauth_link_versions VALUES(OLD.user_id,OLD.provider,hex(randomblob(32)))
            ON CONFLICT(user_id,provider) DO UPDATE SET version=excluded.version;
        END;
        CREATE VIEW IF NOT EXISTS oauth_settings AS
            SELECT p.provider,c.client_id,coalesce(c.generation,v.version,'') AS generation
            FROM (SELECT 'github' AS provider UNION ALL SELECT 'gitee') p
            LEFT JOIN oauth_clients c USING(provider) LEFT JOIN oauth_disabled_versions v USING(provider);")
        .execute(pool).await?;
    registration::migrate(pool).await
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

#[derive(serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct OAuthLink {
    #[schema(value_type = jewel_core::ExternalProvider)]
    provider: String,
    external_id: String,
    login: String,
    linked_at: String,
    aliases: i64,
    revision: String,
}

#[derive(PartialEq, Eq)]
pub struct OAuthLinkPin {
    pub(super) user: String,
    pub(super) session_hash: String,
    external_id: Option<String>,
    revision: String,
}

impl OAuthLinkPin {
    pub fn external_id(&self) -> Option<&str> {
        self.external_id.as_deref()
    }
}

fn revision(owner: &str, provider: &str, generation: &str) -> String {
    hash_token(&serde_json::json!([owner, provider, generation]).to_string())
}

pub(super) async fn link_pin(
    tx: &mut Transaction<'_, Sqlite>,
    token: &str,
    provider: &str,
) -> Result<OAuthLinkPin, StoreError> {
    // The public callback has no middleware actor. Pin both the original
    // human identity and the link generation before leaving for the provider.
    let session_hash = hash_token(token);
    let (user, generation, external_id): (String, String, Option<String>) = sqlx::query_as("SELECT s.user_id,coalesce(v.version,''),l.external_id
        FROM auth_sessions s JOIN auth_accounts a USING(user_id) JOIN users u ON u.id=s.user_id
        LEFT JOIN oauth_link_versions v ON v.user_id=s.user_id AND v.provider=?1
        LEFT JOIN oauth_links l ON l.user_id=s.user_id AND l.provider=?1
        WHERE s.token_hash=?2 AND s.expires_at>CURRENT_TIMESTAMP AND NOT a.must_change_password AND u.kind='human'")
        .bind(provider).bind(&session_hash).fetch_optional(&mut **tx).await?.ok_or(StoreError::Forbidden)?;
    Ok(OAuthLinkPin {
        session_hash,
        external_id,
        revision: revision(&user, provider, &generation),
        user,
    })
}

async fn check_client(
    tx: &mut Transaction<'_, Sqlite>,
    provider: &str,
    generation: &str,
) -> Result<(), StoreError> {
    sqlx::query("SELECT 1 FROM oauth_clients WHERE provider=? AND generation=?")
        .bind(provider)
        .bind(generation)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::Conflict)?;
    Ok(())
}

async fn add_link(
    tx: &mut Transaction<'_, Sqlite>,
    provider: &str,
    profile: &ProviderProfile,
    user: &str,
) -> Result<(), StoreError> {
    let result = sqlx::query(
        "INSERT OR IGNORE INTO oauth_links(provider,external_id,user_id,login) VALUES(?,?,?,?)",
    )
    .bind(provider)
    .bind(&profile.external_id)
    .bind(user)
    .bind(&profile.login)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

// Only called after the stable link and the account state have been checked
// under the write lock. Provider login and email are mutable metadata.
async fn record_oauth(
    tx: &mut Transaction<'_, Sqlite>,
    provider: &str,
    profile: ProviderProfile,
    user: &str,
    kind: &str,
    token: Option<&str>,
) -> Result<(), StoreError> {
    let id = &profile.external_id;
    sqlx::query("UPDATE oauth_links SET login=? WHERE provider=? AND external_id=?")
        .bind(&profile.login)
        .bind(provider)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM contributor_aliases WHERE provider=? AND external_id=?")
        .bind(provider)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    for address in profile.verified_emails {
        sqlx::query(
            "INSERT OR IGNORE INTO contributor_aliases(provider,external_id,email) VALUES(?,?,?)",
        )
        .bind(provider)
        .bind(id)
        .bind(address.to_ascii_lowercase())
        .execute(&mut **tx)
        .await?;
    }
    if let Some(token) = token {
        sqlx::query("INSERT INTO auth_sessions(token_hash,user_id,expires_at) VALUES(?,?,datetime('now','+30 days')) RETURNING 1")
            .bind(hash_token(token)).bind(user).fetch_one(&mut **tx).await?;
    }
    sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind',?,'actor',?,'provider',?,'external_id',?)) RETURNING id")
        .bind(kind).bind(user).bind(provider).bind(id).fetch_one(&mut **tx).await?;
    Ok(())
}

impl Store {
    pub async fn oauth_settings(
        &self,
        session: &str,
    ) -> Result<Vec<(String, Option<String>, String)>, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        let mut rows: Vec<(String, Option<String>, String)> =
            sqlx::query_as("SELECT * FROM oauth_settings ORDER BY provider DESC")
                .fetch_all(&mut *tx)
                .await?;
        for (provider, _, generation) in &mut rows {
            *generation = revision("client", provider, generation);
        }
        Ok(rows)
    }

    pub async fn enabled_oauth(&self) -> Result<Vec<String>, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT provider FROM oauth_clients ORDER BY provider DESC")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn oauth_link_pin(
        &self,
        session: &str,
        provider: &str,
    ) -> Result<OAuthLinkPin, StoreError> {
        let mut tx = self.pool.begin().await?;
        link_pin(&mut tx, session, provider).await
    }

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
        session: &str,
        provider: &str,
        expected: &str,
        credentials: Option<(&str, &str, &MasterKey)>,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let current: String =
            sqlx::query_scalar("SELECT generation FROM oauth_settings WHERE provider=?")
                .bind(provider)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        if revision("client", provider, &current) != expected {
            return Err(StoreError::Conflict);
        }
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
        let after: String =
            sqlx::query_scalar("SELECT generation FROM oauth_settings WHERE provider=?")
                .bind(provider)
                .fetch_one(&mut *tx)
                .await?;
        if after == current {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(revision("client", provider, &after))
    }

    pub async fn oauth_links(&self, session: &str) -> Result<Vec<OAuthLink>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let user = human_session(&mut tx, session, false).await?;
        let mut links: Vec<OAuthLink> = sqlx::query_as("SELECT l.*,coalesce(v.version,'') AS revision,
            (SELECT count(*) FROM contributor_aliases a WHERE a.provider=l.provider AND a.external_id=l.external_id) AS aliases
            FROM oauth_links l LEFT JOIN oauth_link_versions v USING(user_id,provider)
            WHERE l.user_id=? ORDER BY l.provider").bind(&user).fetch_all(&mut *tx).await?;
        for link in &mut links {
            link.revision = revision(&user, &link.provider, &link.revision);
        }
        Ok(links)
    }

    pub async fn unlink_oauth(
        &self,
        session: &str,
        provider: &str,
        expected: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user = human_session(&mut tx, session, false).await?;
        if link_pin(&mut tx, session, provider).await?.revision != expected {
            return Err(StoreError::Conflict);
        }
        let result = sqlx::query("DELETE FROM oauth_links WHERE user_id=? AND provider=? AND (
            EXISTS(SELECT 1 FROM auth_accounts WHERE user_id=?) OR EXISTS(
            SELECT 1 FROM oauth_links JOIN oauth_clients USING(provider) WHERE user_id=? AND provider<>?))")
            .bind(&user).bind(provider).bind(&user).bind(&user).bind(provider).execute(&mut *tx).await?;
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
        session: Option<(&str, &OAuthLinkPin)>,
    ) -> Result<Option<String>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        check_client(&mut tx, provider, generation).await?;
        let id = &profile.external_id;
        let linked: Option<String> = sqlx::query_scalar(
            "SELECT user_id FROM oauth_links WHERE provider=? AND external_id=?",
        )
        .bind(provider)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let user = if let Some((token, expected)) = session {
            let current = link_pin(&mut tx, token, provider).await?;
            if &current != expected {
                return Err(StoreError::Conflict);
            }
            let user = current.user;
            if linked.as_ref().is_some_and(|v| v != &user) {
                return Err(StoreError::Conflict);
            }
            if linked.is_none() {
                add_link(&mut tx, provider, &profile, &user).await?;
            }
            user
        } else {
            let user = linked.ok_or(StoreError::NotFound)?;
            sqlx::query("SELECT 1 FROM users u JOIN auth_accounts a ON a.user_id=u.id WHERE u.id=? AND u.kind='human' AND NOT a.must_change_password")
                .bind(&user).fetch_optional(&mut *tx).await?.ok_or(StoreError::Forbidden)?;
            user
        };
        let token = session.is_none().then(|| random_token(32));
        let kind = if session.is_none() {
            "oauth.login"
        } else {
            "oauth.link"
        };
        record_oauth(&mut tx, provider, profile, &user, kind, token.as_deref()).await?;
        tx.commit().await?;
        Ok(token)
    }
}
