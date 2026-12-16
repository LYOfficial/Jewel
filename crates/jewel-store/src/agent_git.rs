// SPDX-License-Identifier: GPL-3.0-or-later
//! External agents get a Git identity, never an interactive login or a Run's branch.
use super::*;
use sqlx::{Sqlite, Transaction};

#[derive(Serialize, sqlx::FromRow)]
pub struct AgentGitToken {
    id: String,
    username: String,
    owner: String,
    name: String,
    prefix: String,
    expires_at: String,
}

async fn admin(tx: &mut Transaction<'_, Sqlite>, session: &str) -> Result<String, StoreError> {
    let actor = schedules::admin(tx).await?;
    if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM auth_sessions s JOIN auth_accounts a USING(user_id)
        WHERE s.user_id=? AND s.token_hash=? AND s.expires_at>CURRENT_TIMESTAMP AND NOT a.must_change_password)")
        .bind(&actor).bind(hash_token(session)).fetch_one(&mut **tx).await? {
        return Err(StoreError::Forbidden);
    }
    Ok(actor)
}

fn slug(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Store {
    pub async fn agent_git_tokens(&self, session: &str) -> Result<Vec<AgentGitToken>, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin(&mut tx, session).await?;
        Ok(sqlx::query_as("SELECT t.id,u.username,r.owner,r.name,t.prefix,t.expires_at
            FROM agent_git_tokens t JOIN users u ON u.id=t.user_id JOIN repositories r ON r.id=t.repository_id
            WHERE t.expires_at>CURRENT_TIMESTAMP ORDER BY t.rowid DESC").fetch_all(&mut *tx).await?)
    }

    pub async fn issue_agent_git_token(
        &self,
        session: &str,
        username: &str,
        repo: &str,
        scope: &str,
        days: u16,
    ) -> Result<(AgentGitToken, String), StoreError> {
        if !slug(username) || username.len() < 3 || !slug(scope) || !(1..=30).contains(&days) {
            return Err(StoreError::InvalidValue("agent git token".into()));
        }
        let prefix = format!("agent/external/{username}/{scope}/");
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin(&mut tx, session).await?;
        let (owner, name): (String, String) =
            sqlx::query_as("SELECT owner,name FROM repositories WHERE id=?")
                .bind(repo)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        // Check the same eligibility for new and reused identities. A conflict
        // rolls back the tentative insertion with the rest of this transaction.
        sqlx::query(
            "INSERT INTO users(id,username,display_name,kind) VALUES(?1,?2,?2,'agent')
             ON CONFLICT(username) DO NOTHING",
        )
        .bind(uuid::Uuid::now_v7().to_string())
        .bind(username)
        .execute(&mut *tx)
        .await?;
        let agent: String =
            sqlx::query_scalar("SELECT id FROM eligible_git_agents WHERE username=?")
                .bind(username)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::Conflict)?;
        sqlx::query("DELETE FROM agent_git_tokens WHERE expires_at<=CURRENT_TIMESTAMP")
            .execute(&mut *tx)
            .await?;
        let secret = format!("jewel_bot_{}", random_token(32));
        let item:AgentGitToken=sqlx::query_as("INSERT OR IGNORE INTO agent_git_tokens(id,user_id,repository_id,issuer,prefix,token_hash,expires_at)
            SELECT ?,?,?,?,?,?,datetime('now',?) WHERE (SELECT count(*) FROM agent_git_tokens)<256
            RETURNING id,? AS username,? AS owner,? AS name,prefix,expires_at")
            .bind(uuid::Uuid::now_v7().to_string()).bind(&agent).bind(repo).bind(&actor).bind(prefix).bind(hash_token(&secret))
            .bind(format!("+{days} days")).bind(username).bind(owner).bind(name).fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        schedules::audit(&mut tx,serde_json::json!({"event":"agent_git.issue","actor":actor,"agent":agent,"repository_id":repo,"item":item})).await?;
        tx.commit().await?;
        Ok((item, secret))
    }

    pub async fn revoke_agent_git_token(&self, session: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin(&mut tx, session).await?;
        let agent: String =
            sqlx::query_scalar("DELETE FROM agent_git_tokens WHERE id=? RETURNING user_id")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        schedules::audit(&mut tx,serde_json::json!({"event":"agent_git.revoke","actor":actor,"agent":agent,"token_id":id})).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn agent_credential_cannot_outlive_issuer_demotion_or_identity_change(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("agent-git-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('a','alice','Alice',1),('b','bob','Bob',1);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0),('b','unused',0);
            INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('r','alice','demo','main','private');")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("a", "unused").await?;
        let issue = || store.issue_agent_git_token(&session, "bot", "r", "docs", 1);
        assert!(matches!(
            with_request_actor("b".into(), issue()).await,
            Err(StoreError::Forbidden)
        ));
        for change in [
            "UPDATE users SET is_superadmin=0 WHERE id='a'; UPDATE users SET is_superadmin=1 WHERE id='a';",
            "UPDATE users SET kind='human' WHERE username='bot'; UPDATE users SET kind='agent' WHERE username='bot';",
            "UPDATE agent_git_tokens SET expires_at=CURRENT_TIMESTAMP;",
        ] {
            let (_, secret) = with_request_actor("a".into(), issue()).await?;
            let grant = store.authenticate_git_token(&secret, Some("bot")).await?.unwrap();
            assert!(grant.check_receive(&path).await?);
            sqlx::raw_sql(change).execute(store.pool()).await?;
            assert!(!grant.check(&store, false).await?);
            assert!(matches!(grant.prepare_agent_push(&path, uuid::Uuid::now_v7(), "").await, Err(StoreError::Forbidden)));
        }
        // A legacy collision must also block an existing receive pin and
        // reissuance under a *different* scope, independent of prefix uniqueness.
        let (_, secret) = with_request_actor("a".into(), issue()).await?;
        let pin = store.authenticate_git_token(&secret, None).await?.unwrap();
        for (insert, remove) in [
            ("INSERT INTO organizations(id,name,slug) VALUES('o','Team','BOT')", "DELETE FROM organizations WHERE id='o'"),
            ("INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('s','Bot','foo','main','private')", "DELETE FROM repositories WHERE id='s'"),
            ("INSERT INTO users(id,username,display_name) VALUES('c','BoT','Human')", "DELETE FROM users WHERE id='c'"),
        ] {
            sqlx::query(insert).execute(store.pool()).await?;
            assert!(!pin.check_receive(&path).await?);
            assert!(matches!(with_request_actor("a".into(), store.issue_agent_git_token(&session, "bot", "r", "second", 1)).await, Err(StoreError::Conflict)));
            sqlx::query(remove).execute(store.pool()).await?;
        }
        store.revoke_session(&session).await?;
        assert!(matches!(
            with_request_actor("a".into(), issue()).await,
            Err(StoreError::Forbidden)
        ));
        store.pool.close().await;
        std::fs::remove_file(path).unwrap();
        Ok(())
    }
}
