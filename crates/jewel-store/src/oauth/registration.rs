// SPDX-License-Identifier: GPL-3.0-or-later
//! One redemption per stable provider ID, even after unlinking.
use super::{
    add_link, check_client, random_token, record_oauth, ProviderProfile, Store, StoreError,
};
use crate::hash_password;
use sqlx::{Sqlite, SqlitePool, Transaction};

#[cfg(test)]
mod tests;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // Deliberately no cascading reference to the link. Its version changes on
    // delete/reinsert. Clear the pin permanently on local identity or credential
    // changes, so a later password reset cannot reopen first-time registration.
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS oauth_registrations (
            provider TEXT NOT NULL, external_id TEXT NOT NULL,
            user_id TEXT NOT NULL UNIQUE REFERENCES users(id), username TEXT NOT NULL,
            expires_at INTEGER NOT NULL, link_version TEXT,
            consumed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            PRIMARY KEY(provider,external_id));
         CREATE TRIGGER IF NOT EXISTS oauth_registration_identity
         AFTER UPDATE OF username,kind,is_superadmin ON users
         WHEN OLD.username IS NOT NEW.username OR OLD.kind IS NOT NEW.kind
            OR OLD.is_superadmin IS NOT NEW.is_superadmin BEGIN
            UPDATE oauth_registrations SET link_version=NULL WHERE user_id=OLD.id;
         END;
         CREATE TRIGGER IF NOT EXISTS oauth_registration_credentials
         AFTER UPDATE OF user_id,password_hash,must_change_password ON auth_accounts
         WHEN OLD.user_id IS NOT NEW.user_id OR OLD.password_hash IS NOT NEW.password_hash
            OR OLD.must_change_password IS NOT NEW.must_change_password BEGIN
            UPDATE oauth_registrations SET link_version=NULL WHERE user_id IN (OLD.user_id,NEW.user_id);
         END;
         CREATE TRIGGER IF NOT EXISTS oauth_registration_account_replaced
         AFTER INSERT ON auth_accounts BEGIN
            UPDATE oauth_registrations SET link_version=NULL WHERE user_id=NEW.user_id;
         END;
         CREATE TRIGGER IF NOT EXISTS oauth_registration_link_changed
         AFTER UPDATE OF provider,external_id,user_id ON oauth_links
         WHEN OLD.provider IS NOT NEW.provider OR OLD.external_id IS NOT NEW.external_id
            OR OLD.user_id IS NOT NEW.user_id BEGIN
            UPDATE oauth_registrations SET link_version=NULL
            WHERE provider=OLD.provider AND external_id=OLD.external_id;
         END;",
    )
    .execute(pool)
    .await?;
    Ok(())
}

fn allowed_username(name: &str) -> bool {
    (3..=39).contains(&name.len())
        && !matches!(name, "admin" | "root")
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

async fn check_namespace(
    tx: &mut Transaction<'_, Sqlite>,
    username: &str,
    resuming: Option<&str>,
) -> Result<(), StoreError> {
    // Recycled repositories keep their row. Include pending publications and
    // old clone paths, which may not have an active repository at this address.
    let occupied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE username=?1 COLLATE NOCASE AND (?2 IS NULL OR id IS NOT ?2))
          OR EXISTS(SELECT 1 FROM organizations WHERE slug=?1 COLLATE NOCASE)
          OR EXISTS(SELECT 1 FROM repositories WHERE owner=?1 COLLATE NOCASE)
          OR EXISTS(SELECT 1 FROM reserved_repository_names WHERE owner=?1 COLLATE NOCASE)
          OR EXISTS(SELECT 1 FROM repository_creations WHERE owner=?1 COLLATE NOCASE)
          OR EXISTS(SELECT 1 FROM import_items i WHERE i.target_owner=?1 COLLATE NOCASE
              AND (i.state IN ('queued','running','succeeded') OR EXISTS(
                  SELECT 1 FROM import_installs WHERE item_id=i.id)))",
    )
    .bind(username)
    .bind(resuming)
    .fetch_one(&mut **tx)
    .await?;
    if occupied {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

async fn resume_user(
    tx: &mut Transaction<'_, Sqlite>,
    provider: &str,
    external_id: &str,
    username: &str,
    expires_at: i64,
) -> Result<Option<String>, StoreError> {
    // Distinguish an unused invitation from a consumed one with a broken link.
    let consumed: Option<(String, bool)> = sqlx::query_as(
        "SELECT r.user_id, EXISTS(
            SELECT 1 FROM oauth_links l JOIN oauth_link_versions v USING(user_id,provider)
            JOIN users u ON u.id=l.user_id JOIN auth_accounts a ON a.user_id=u.id
            WHERE l.provider=r.provider AND l.external_id=r.external_id AND l.user_id=r.user_id
              AND v.version=r.link_version AND r.username=?3 AND u.username=r.username
              AND (r.expires_at=?4 OR r.expires_at<=unixepoch())
              AND u.kind='human' AND u.is_superadmin=0 AND a.must_change_password=1)
         FROM oauth_registrations r WHERE r.provider=?1 AND r.external_id=?2",
    )
    .bind(provider)
    .bind(external_id)
    .bind(username)
    .bind(expires_at)
    .fetch_optional(&mut **tx)
    .await?;
    match consumed {
        Some((user, true)) => Ok(Some(user)),
        Some((_, false)) => Err(StoreError::Conflict),
        None => Ok(None),
    }
}

impl Store {
    /// The caller must match the verified provider ID against a local invite.
    /// `expires_at` is the invite's absolute Unix timestamp in seconds.
    pub async fn register_oauth(
        &self,
        provider: &str,
        generation: &str,
        profile: ProviderProfile,
        username: &str,
        expires_at: i64,
    ) -> Result<String, StoreError> {
        let password_hash = self.password_work(&random_token(32), hash_password).await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if expires_at
            <= sqlx::query_scalar::<_, i64>("SELECT unixepoch()")
                .fetch_one(&mut *tx)
                .await?
        {
            return Err(StoreError::Forbidden);
        }
        check_client(&mut tx, provider, generation).await?;
        let id = &profile.external_id;
        if !allowed_username(username)
            || !id
                .parse::<u64>()
                .is_ok_and(|n| n > 0 && n.to_string() == *id)
        {
            return Err(StoreError::Conflict);
        }
        let existing = resume_user(&mut tx, provider, id, username, expires_at).await?;
        check_namespace(&mut tx, username, existing.as_deref()).await?;
        let (user, kind) = if let Some(user) = existing {
            // A local administrator may renew an expired invitation for the
            // same unfinished identity. Pin the renewed expiry in this commit.
            sqlx::query("UPDATE oauth_registrations SET expires_at=? WHERE user_id=? RETURNING 1")
                .bind(expires_at)
                .bind(&user)
                .fetch_one(&mut *tx)
                .await?;
            (user, "oauth.resume")
        } else {
            let user = uuid::Uuid::now_v7().to_string();
            sqlx::query(
                "INSERT INTO users(id,username,display_name,kind,is_superadmin)
                 VALUES(?1,?2,?2,'human',0) ON CONFLICT DO NOTHING RETURNING id",
            )
            .bind(&user)
            .bind(username)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::Conflict)?;
            sqlx::query("INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES(?,?,1) RETURNING user_id")
                .bind(&user).bind(password_hash).fetch_one(&mut *tx).await?;
            add_link(&mut tx, provider, &profile, &user).await?;
            sqlx::query("INSERT INTO oauth_registrations(provider,external_id,user_id,username,expires_at,link_version)
                         SELECT provider,?1,user_id,?2,?3,version FROM oauth_link_versions
                         WHERE user_id=?4 AND provider=?5 ON CONFLICT DO NOTHING RETURNING user_id")
                .bind(id).bind(username).bind(expires_at).bind(&user).bind(provider)
                .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
            (user, "oauth.register")
        };
        let token = random_token(32);
        record_oauth(&mut tx, provider, profile, &user, kind, Some(&token)).await?;
        tx.commit().await?;
        Ok(token)
    }
}
