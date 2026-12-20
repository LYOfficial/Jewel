// SPDX-License-Identifier: GPL-3.0-or-later
//! A personal Git credential never authenticates an API session. Its scope is
//! intersected with live membership, including inside the receive hook.
use super::*;
use sqlx::{Connection, SqliteConnection};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS git_tokens(
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES auth_accounts(user_id) ON DELETE CASCADE,
        repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        title TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE, writable INTEGER NOT NULL CHECK(writable IN (0,1)),
        expires_at TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        UNIQUE(user_id,title));
        CREATE TABLE IF NOT EXISTS agent_git_tokens(
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        issuer TEXT NOT NULL REFERENCES auth_accounts(user_id) ON DELETE CASCADE,
        prefix TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE, expires_at TEXT NOT NULL,
        UNIQUE(repository_id,prefix));
        CREATE INDEX IF NOT EXISTS repo_owner_nocase ON repositories(owner COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS user_name_nocase ON users(username COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS org_slug_nocase ON organizations(slug COLLATE NOCASE);
        CREATE VIEW IF NOT EXISTS eligible_git_agents AS
            SELECT u.id,u.username FROM users u WHERE u.kind='agent' AND NOT u.is_superadmin
            AND u.id NOT LIKE 'system:%' AND NOT EXISTS(SELECT 1 FROM auth_accounts WHERE user_id=u.id)
            AND NOT EXISTS(SELECT 1 FROM users WHERE username=u.username COLLATE NOCASE AND id<>u.id)
            AND NOT EXISTS(SELECT 1 FROM organizations WHERE slug=u.username COLLATE NOCASE)
            AND NOT EXISTS(SELECT 1 FROM repositories WHERE owner=u.username COLLATE NOCASE);
        CREATE TRIGGER IF NOT EXISTS invalidate_agent_issuer AFTER UPDATE OF is_superadmin,kind ON users
        WHEN NEW.kind<>'human' OR NOT NEW.is_superadmin BEGIN
            INSERT INTO audit_log(event) SELECT json_object('event','agent_git.invalidated','agent',user_id,'token_id',id,'issuer',issuer)
                FROM agent_git_tokens WHERE issuer=NEW.id;
            DELETE FROM agent_git_tokens WHERE issuer=NEW.id;
        END;
        CREATE TRIGGER IF NOT EXISTS invalidate_agent_identity AFTER UPDATE OF username,kind,is_superadmin ON users
        WHEN OLD.kind='agent' BEGIN
            INSERT INTO audit_log(event) SELECT json_object('event','agent_git.invalidated','agent',user_id,'token_id',id,'issuer',issuer)
                FROM agent_git_tokens WHERE user_id=OLD.id;
            DELETE FROM agent_git_tokens WHERE user_id=OLD.id;
        END;").execute(pool).await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct GitToken {
    id: String,
    title: String,
    owner: String,
    name: String,
    writable: bool,
    expires_at: String,
}

// Only the token queries use FromRow. Sessions and SSH keys pin the original
// session digest or key registration ID, never a reusable credential.
#[derive(Clone, Default, Serialize, Deserialize)]
enum Credential {
    #[default]
    Token,
    Session(String),
    Ssh,
}

#[derive(Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct GitGrant {
    #[sqlx(skip)]
    credential: Credential,
    id: String,
    pub user_id: String,
    pub owner: String,
    pub name: String,
    pub agent_prefix: Option<String>,
}

impl GitGrant {
    pub fn session(session: &str, user: &UserRecord, owner: &str, name: &str) -> Self {
        Self {
            credential: Credential::Session(user.username.clone()),
            id: hash_token(session),
            user_id: user.id.clone(),
            owner: owner.into(),
            name: name.into(),
            agent_prefix: None,
        }
    }

    pub fn ssh(registration: &str, user: &str, owner: &str, name: &str) -> Self {
        Self {
            credential: Credential::Ssh,
            id: registration.into(),
            user_id: user.into(),
            owner: owner.into(),
            name: name.into(),
            agent_prefix: None,
        }
    }

    async fn valid(&self, db: &mut SqliteConnection, write: bool) -> Result<bool, StoreError> {
        if let Some(prefix) = &self.agent_prefix {
            if !matches!(self.credential, Credential::Token) {
                return Ok(false);
            }
            return Ok(sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM agent_git_tokens t
                JOIN eligible_git_agents u ON u.id=t.user_id JOIN active_repositories r ON r.id=t.repository_id
                JOIN users i ON i.id=t.issuer JOIN auth_accounts a ON a.user_id=t.issuer
                WHERE t.id=? AND t.user_id=? AND r.owner=? AND r.name=? AND t.prefix=?
                AND i.kind='human' AND i.is_superadmin AND NOT a.must_change_password AND t.expires_at>CURRENT_TIMESTAMP)",
            )
            .bind(&self.id)
            .bind(&self.user_id)
            .bind(&self.owner)
            .bind(&self.name)
            .bind(prefix)
            .fetch_one(db)
            .await?);
        }
        let current: bool = match &self.credential {
            Credential::Session(username) => sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM auth_sessions s JOIN auth_accounts a ON a.user_id=s.user_id
                 JOIN users u ON u.id=s.user_id WHERE s.token_hash=? AND s.user_id=? AND u.username=?
                 AND u.kind='human' AND NOT a.must_change_password AND s.expires_at>CURRENT_TIMESTAMP)",
            ).bind(&self.id).bind(&self.user_id).bind(username).fetch_one(&mut *db).await?,
            Credential::Ssh => sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM git_keys k JOIN auth_accounts a ON a.user_id=k.user_id
                 WHERE k.id=? AND k.user_id=? AND NOT a.must_change_password)",
            ).bind(&self.id).bind(&self.user_id).fetch_one(&mut *db).await?,
            Credential::Token => sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM git_tokens t
                 JOIN auth_accounts a ON a.user_id=t.user_id JOIN active_repositories r ON r.id=t.repository_id
                 WHERE t.id=? AND t.user_id=? AND r.owner=? AND r.name=? AND NOT a.must_change_password
                 AND expires_at>CURRENT_TIMESTAMP AND (NOT ? OR t.writable))",
            ).bind(&self.id).bind(&self.user_id).bind(&self.owner).bind(&self.name)
                .bind(write).fetch_one(&mut *db).await?,
        };
        Ok(current
            && Store::git_access_in(db, &self.user_id, &self.owner, &self.name, write).await?)
    }

    pub async fn check(&self, store: &Store, write: bool) -> Result<bool, StoreError> {
        let mut tx = store.pool.begin().await?;
        self.valid(&mut tx, write).await
    }

    /// Record the exact object authorized under Git's tag lock. This is an
    /// authorization record, not proof that Git subsequently committed it.
    pub async fn prepare_web_tag(
        &self,
        store: &Store,
        name: &str,
        object: &str,
        source: Option<(&str, &str)>,
    ) -> Result<(), StoreError> {
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !matches!(self.credential, Credential::Session(_)) || !self.valid(&mut tx, true).await? {
            return Err(StoreError::Forbidden);
        }
        schedules::audit(&mut tx, serde_json::json!({
            "event":"web_tag.prepared", "actor":self.user_id, "owner":self.owner, "repository":self.name,
            "action":if source.is_some() {"create"} else {"delete"}, "name":name, "object_id":object,
            "branch":source.map(|s|s.0), "head":source.map(|s|s.1)
        })).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn check_receive(&self, path: &Path) -> Result<bool, StoreError> {
        let options = SqliteConnectOptions::new().filename(path).read_only(true);
        let mut db = SqliteConnection::connect_with(&options).await?;
        let mut tx = db.begin().await?;
        self.valid(&mut tx, true).await
    }

    // Record authorization while Git holds the ref locks. A later Git failure
    // or crash must never be reported as a successful ref change.
    pub async fn prepare_agent_push(
        &self,
        path: &Path,
        receipt: uuid::Uuid,
        updates: &str,
    ) -> Result<(), StoreError> {
        let mut db =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path)).await?;
        let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
        if self.agent_prefix.is_none() || !self.valid(&mut tx, true).await? {
            return Err(StoreError::Forbidden);
        }
        schedules::audit(&mut tx, serde_json::json!({"event":"agent_git.prepared", "actor":self.user_id,
            "owner":self.owner, "name":self.name, "token_id":self.id, "receipt":receipt.to_string(), "updates":updates})).await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(super) async fn password_changed(
    db: &mut SqliteConnection,
    user: &str,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO audit_log(event) SELECT json_object('event','git.token.reset','actor',user_id,'token_id',id)
        FROM git_tokens WHERE user_id=?").bind(user).execute(&mut *db).await?;
    sqlx::query("INSERT INTO audit_log(event) SELECT json_object('event','agent_git.reset','actor',issuer,'token_id',id)
        FROM agent_git_tokens WHERE issuer=?").bind(user).execute(&mut *db).await?;
    sqlx::query("DELETE FROM agent_git_tokens WHERE issuer=?")
        .bind(user)
        .execute(&mut *db)
        .await?;
    sqlx::query("DELETE FROM git_tokens WHERE user_id=?")
        .bind(user)
        .execute(db)
        .await?;
    Ok(())
}

impl Store {
    pub async fn git_tokens(&self, session: &str) -> Result<Vec<GitToken>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let user = human_session(&mut tx, session, false).await?;
        Ok(sqlx::query_as("SELECT t.id,t.title,r.owner,r.name,t.writable,t.expires_at FROM git_tokens t
            JOIN active_repositories r ON r.id=t.repository_id WHERE t.user_id=? AND t.expires_at>CURRENT_TIMESTAMP
            ORDER BY t.rowid DESC").bind(user).fetch_all(&mut *tx).await?)
    }

    pub async fn issue_git_token(
        &self,
        session: &str,
        repo: &str,
        title: &str,
        writable: bool,
        days: u16,
    ) -> Result<(GitToken, String), StoreError> {
        let title = title.trim();
        if title.is_empty()
            || title.chars().count() > 80
            || title.chars().any(char::is_control)
            || !(1..=365).contains(&days)
        {
            return Err(StoreError::InvalidValue("git token".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user = human_session(&mut tx, session, false).await?;
        let (owner, name): (String, String) =
            sqlx::query_as("SELECT owner,name FROM active_repositories WHERE id=?")
                .bind(repo)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::Forbidden)?;
        if !Self::git_access_in(&mut tx, &user, &owner, &name, writable).await? {
            return Err(StoreError::Forbidden);
        }
        sqlx::query("DELETE FROM git_tokens WHERE user_id=? AND expires_at<=CURRENT_TIMESTAMP")
            .bind(&user)
            .execute(&mut *tx)
            .await?;
        let secret = format!("jewel_git_{}", random_token(32));
        let token: GitToken = sqlx::query_as("INSERT OR IGNORE INTO git_tokens(id,user_id,repository_id,title,token_hash,writable,expires_at)
            SELECT ?,?,?,?,?,?,datetime('now',?) WHERE (SELECT count(*) FROM git_tokens WHERE user_id=?)<32
            RETURNING id,title,? AS owner,? AS name,writable,expires_at")
            .bind(uuid::Uuid::now_v7().to_string()).bind(&user).bind(repo).bind(title).bind(hash_token(&secret))
            .bind(writable).bind(format!("+{days} days")).bind(&user).bind(owner).bind(name)
            .fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('event','git.token.issue','actor',?,'token_id',?,'repository_id',?,'writable',?,'expires_at',?))")
            .bind(user).bind(&token.id).bind(repo).bind(writable).bind(&token.expires_at).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok((token, secret))
    }

    pub async fn revoke_git_token(&self, session: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user = human_session(&mut tx, session, false).await?;
        if sqlx::query("DELETE FROM git_tokens WHERE id=? AND user_id=?")
            .bind(id)
            .bind(&user)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            != 1
        {
            return Err(StoreError::NotFound);
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('event','git.token.revoke','actor',?,'token_id',?))")
            .bind(user).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn authenticate_git_token(
        &self,
        secret: &str,
        username: Option<&str>,
    ) -> Result<Option<GitGrant>, StoreError> {
        if secret.starts_with("jewel_bot_") {
            return Ok(sqlx::query_as("SELECT t.id,t.user_id,r.owner,r.name,t.prefix AS agent_prefix
                FROM agent_git_tokens t JOIN users u ON u.id=t.user_id JOIN active_repositories r ON r.id=t.repository_id
                WHERE t.token_hash=? AND t.expires_at>CURRENT_TIMESTAMP AND (? IS NULL OR u.username=?) AND u.kind='agent'")
                .bind(hash_token(secret)).bind(username).bind(username).fetch_optional(&self.pool).await?);
        }
        Ok(sqlx::query_as("SELECT t.id,t.user_id,r.owner,r.name,NULL AS agent_prefix FROM git_tokens t JOIN users u ON u.id=t.user_id
            JOIN active_repositories r ON r.id=t.repository_id WHERE t.token_hash=? AND t.expires_at>CURRENT_TIMESTAMP
            AND (? IS NULL OR u.username=?) AND u.kind='human'")
            .bind(hash_token(secret)).bind(username).bind(username).fetch_optional(&self.pool).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn git_token_rechecks_membership_and_rejects_stale_receive_pins() -> Result<(), StoreError>
    {
        let path = std::env::temp_dir().join(format!("tokens-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name) VALUES('u','alice','Alice');
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('u','unused',0);
            INSERT INTO organizations(id,slug,name) VALUES('o','team','Team');
            INSERT INTO organization_memberships VALUES('o','u','developer');
            INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('r','team','demo','main','private');")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("u", "unused").await?;
        let issue = || {
            with_request_actor(
                "u".into(),
                store.issue_git_token(&session, "r", "work", true, 1),
            )
        };
        assert!(matches!(
            with_request_actor(
                "other".into(),
                store.issue_git_token(&session, "r", "work", true, 1)
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        let (item, secret) = issue().await?;
        assert!(matches!(
            with_request_actor("other".into(), store.git_tokens(&session)).await,
            Err(StoreError::Forbidden)
        ));
        let grant = store
            .authenticate_git_token(&secret, Some("alice"))
            .await?
            .unwrap();
        assert!(grant.check_receive(&path).await?);
        sqlx::query("UPDATE organization_memberships SET role='reporter'")
            .execute(store.pool())
            .await?;
        assert!(grant.check(&store, false).await?);
        assert!(!grant.check_receive(&path).await?);
        assert!(matches!(issue().await, Err(StoreError::Forbidden)));
        sqlx::query("DELETE FROM organization_memberships")
            .execute(store.pool())
            .await?;
        assert!(!grant.check(&store, false).await?);
        sqlx::query("INSERT INTO organization_memberships VALUES('o','u','maintainer')")
            .execute(store.pool())
            .await?;
        sqlx::query("UPDATE auth_accounts SET must_change_password=1")
            .execute(store.pool())
            .await?;
        assert!(!grant.check_receive(&path).await?);
        sqlx::query("UPDATE auth_accounts SET must_change_password=0")
            .execute(store.pool())
            .await?;
        with_request_actor("u".into(), store.revoke_git_token(&session, &item.id)).await?;
        let (active, replacement) = issue().await?;
        assert!(!grant.check_receive(&path).await?);
        assert!(
            store
                .authenticate_git_token(&replacement, None)
                .await?
                .unwrap()
                .check_receive(&path)
                .await?
        );
        store.revoke_session(&session).await?;
        assert!(matches!(issue().await, Err(StoreError::Forbidden)));
        assert!(matches!(
            with_request_actor("u".into(), store.revoke_git_token(&session, &active.id)).await,
            Err(StoreError::Forbidden)
        ));
        let live = store.issue_password_session("u", "unused").await?;
        assert_eq!(
            with_request_actor("u".into(), store.git_tokens(&live)).await?[0].id,
            active.id
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }
}
