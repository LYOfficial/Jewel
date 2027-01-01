// SPDX-License-Identifier: GPL-3.0-or-later
//! A short-lived authorization belongs to exactly one session or one queued job.
use super::*;
use crate::{oauth::link_pin, OAuthLinkPin};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS import_grants (
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id),
        provider TEXT NOT NULL REFERENCES oauth_clients(provider) ON DELETE CASCADE,
        generation TEXT NOT NULL, external_id TEXT NOT NULL, history INTEGER NOT NULL,
        session_hash TEXT REFERENCES auth_sessions(token_hash) ON DELETE CASCADE,
        job_id TEXT UNIQUE REFERENCES import_queue(job_id) ON DELETE CASCADE,
        expires INTEGER NOT NULL, secret BLOB NOT NULL,
        FOREIGN KEY(provider,external_id) REFERENCES oauth_links(provider,external_id) ON DELETE CASCADE,
        UNIQUE(session_hash,provider), CHECK((session_hash IS NULL) != (job_id IS NULL)));
        CREATE TRIGGER IF NOT EXISTS import_client_rotated AFTER UPDATE ON oauth_clients BEGIN
            DELETE FROM import_grants WHERE provider=OLD.provider;
        END;
        CREATE TRIGGER IF NOT EXISTS import_grant_revoked AFTER DELETE ON import_grants
            WHEN OLD.job_id IS NOT NULL BEGIN
            UPDATE import_queue SET deadline=0 WHERE job_id=OLD.job_id;
        END;")
        .execute(pool).await?;
    Ok(())
}

pub enum Credential {
    Pat(String),
    Grant(String),
}

pub enum GrantOwner {
    Session(ReplayReader, String),
    Job(String),
}

#[derive(Serialize, Deserialize)]
pub struct GrantToken {
    pub access: String,
    pub refresh: Option<String>,
    pub expires: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ImportAuthorization {
    pub id: String,
    pub provider: String,
    pub external_id: String,
    pub history: bool,
    pub expires: i64,
}

pub struct Grant {
    pub info: ImportAuthorization,
    pub generation: String,
    pub token: GrantToken,
}

impl ImportAuthorization {
    fn aad(&self, generation: &str) -> String {
        json!([
            "import-grant-v1",
            self.id,
            self.provider,
            self.external_id,
            generation,
            self.history
        ])
        .to_string()
    }
}

impl Grant {
    fn seal(&self, key: &MasterKey) -> Result<Vec<u8>, StoreError> {
        let raw = serde_json::to_vec(&self.token).map_err(|_| StoreError::Encryption)?;
        key.seal(&raw, self.info.aad(&self.generation).as_bytes())
    }
}

#[derive(sqlx::FromRow)]
struct Envelope {
    #[sqlx(flatten)]
    info: ImportAuthorization,
    generation: String,
    secret: Vec<u8>,
}

impl Envelope {
    fn open(self, key: &MasterKey) -> Result<Grant, StoreError> {
        let raw = key.open(&self.secret, self.info.aad(&self.generation).as_bytes())?;
        Ok(Grant {
            info: self.info,
            generation: self.generation,
            token: serde_json::from_slice(&raw).map_err(|_| StoreError::Encryption)?,
        })
    }
}

// Doctor also runs against databases from before OAuth imports. An empty
// queue secret is valid only for a transferred grant or invalidated job.
pub(crate) async fn diagnose(
    tx: &mut Transaction<'_, Sqlite>,
    key: &MasterKey,
) -> Result<Option<usize>, StoreError> {
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='import_grants')",
    )
    .fetch_one(&mut **tx)
    .await?
    {
        return Ok(Some(0));
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM import_queue q
        WHERE length(q.secret)=0 AND q.deadline>unixepoch()
        AND NOT EXISTS(SELECT 1 FROM import_grants g WHERE g.job_id=q.job_id))",
    )
    .fetch_one(&mut **tx)
    .await?
    {
        return Ok(None);
    }
    let sample = sqlx::query_as::<_, Envelope>("SELECT * FROM import_grants LIMIT 1")
        .fetch_optional(&mut **tx)
        .await?;
    Ok(match sample {
        None => Some(0),
        Some(row) => row.open(key).ok().map(|_| 1),
    })
}

async fn read(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &GrantOwner,
    key: &MasterKey,
) -> Result<Grant, StoreError> {
    let (session, job) = match owner {
        GrantOwner::Session(reader, id) => {
            human(tx, reader).await?;
            (Some((reader, id)), None)
        }
        GrantOwner::Job(job) => (None, Some(job)),
    };
    sqlx::query_as::<_, Envelope>("SELECT g.* FROM import_grants g
        JOIN oauth_clients c USING(provider,generation) JOIN oauth_links l USING(provider,external_id,user_id)
        WHERE (g.id=? AND g.session_hash=? AND g.user_id=? AND g.expires>unixepoch())
        OR (g.job_id=? AND EXISTS(SELECT 1 FROM import_queue q JOIN import_jobs j ON j.id=q.job_id
            WHERE q.job_id=g.job_id AND q.deadline>unixepoch() AND j.provider=g.provider
            AND j.user_id=g.user_id AND q.account=g.external_id))")
        .bind(session.map(|(_, id)| id)).bind(session.map(|(r,_)| r.session_hash()).transpose()?).bind(session.map(|(r,_)| r.actor())).bind(job)
        .fetch_optional(&mut **tx).await?.ok_or(StoreError::Forbidden)?.open(key)
}

pub(super) async fn claim(
    tx: &mut Transaction<'_, Sqlite>,
    reader: &ReplayReader,
    job: &Job,
    id: &str,
) -> Result<(), StoreError> {
    let claimed = sqlx::query(
        "UPDATE import_grants SET session_hash=NULL, job_id=?
        WHERE id=? AND provider=? AND external_id=? AND user_id=? AND session_hash=?
        AND (history OR NOT ?) AND expires>unixepoch()",
    )
    .bind(&job.id)
    .bind(id)
    .bind(&job.provider)
    .bind(&job.account)
    .bind(&job.user)
    .bind(reader.session_hash()?)
    .bind(job.plans.iter().any(|p| p.history))
    .execute(&mut **tx)
    .await?;
    if claimed.rows_affected() != 1 {
        return Err(StoreError::Forbidden);
    }
    Ok(())
}

impl Store {
    pub async fn import_authorizations(
        &self,
        reader: &ReplayReader,
    ) -> Result<Vec<ImportAuthorization>, StoreError> {
        let mut tx = self.pool.begin().await?;
        human(&mut tx, reader).await?;
        Ok(sqlx::query_as("SELECT * FROM import_grants WHERE user_id=? AND session_hash=? AND expires>unixepoch() ORDER BY provider")
            .bind(reader.actor()).bind(reader.session_hash()?).fetch_all(&mut *tx).await?)
    }

    pub async fn revoke_import_grant(
        &self,
        reader: &ReplayReader,
        id: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        human(&mut tx, reader).await?;
        let provider: String = sqlx::query_scalar("DELETE FROM import_grants WHERE id=? AND user_id=? AND session_hash=? RETURNING provider")
            .bind(id).bind(reader.actor()).bind(reader.session_hash()?).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','oauth.import_revoked','actor',?,'provider',?))")
            .bind(reader.actor()).bind(provider).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn issue_import_grant(
        &self,
        session: &str,
        pin: &OAuthLinkPin,
        grant: Grant,
        key: &MasterKey,
    ) -> Result<ImportAuthorization, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let info = &grant.info;
        if &link_pin(&mut tx, session, &info.provider).await? != pin
            || pin.external_id() != Some(info.external_id.as_str())
        {
            return Err(StoreError::Forbidden);
        }
        let secret = grant.seal(key)?;
        let row = sqlx::query("INSERT INTO import_grants(id,user_id,provider,generation,external_id,history,session_hash,expires,secret)
            SELECT ?,?,provider,generation,?,?,?,unixepoch()+900,? FROM oauth_clients WHERE provider=? AND generation=?
            ON CONFLICT(session_hash,provider) DO UPDATE SET id=excluded.id,external_id=excluded.external_id,
            generation=excluded.generation,history=excluded.history,expires=excluded.expires,secret=excluded.secret")
            .bind(&info.id).bind(&pin.user).bind(&info.external_id).bind(info.history).bind(&pin.session_hash)
            .bind(secret).bind(&info.provider).bind(&grant.generation).execute(&mut *tx).await?;
        if row.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','oauth.import','actor',?,'provider',?,'history',?))")
            .bind(&pin.user).bind(&info.provider).bind(info.history).execute(&mut *tx).await?;
        let info = sqlx::query_as("SELECT * FROM import_grants WHERE id=?")
            .bind(&info.id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(info)
    }

    pub async fn import_grant(
        &self,
        owner: &GrantOwner,
        key: &MasterKey,
    ) -> Result<Grant, StoreError> {
        let mut tx = self.pool.begin().await?;
        read(&mut tx, owner, key).await
    }

    pub async fn rotate_import_grant(
        &self,
        owner: &GrantOwner,
        grant: &Grant,
        key: &MasterKey,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = read(&mut tx, owner, key).await?;
        if current.info.id != grant.info.id || current.generation != grant.generation {
            return Err(StoreError::Forbidden);
        }
        sqlx::query("UPDATE import_grants SET secret=? WHERE id=?")
            .bind(grant.seal(key)?)
            .bind(&grant.info.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn expire_import_grants(&self) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM import_grants WHERE session_hash IS NOT NULL AND (expires<=unixepoch()
            OR NOT EXISTS(SELECT 1 FROM auth_sessions s WHERE s.token_hash=import_grants.session_hash AND s.expires_at>CURRENT_TIMESTAMP))")
            .execute(&self.pool).await?;
        Ok(())
    }
}
