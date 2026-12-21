// SPDX-License-Identifier: GPL-3.0-or-later
//! A historical import has no Run, review decision, deployment or event hooks.
use super::{
    job_control::Operator, ImportItemRecord, ImportJobRecord, MasterKey, ReplayReader, Store,
    StoreError,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};
use uuid::Uuid;

mod grants;
mod quota;
mod rate;
mod retry;
pub const OCCUPIED_DESTINATION: &str = "occupied import destination";
pub(super) use grants::diagnose;
pub use grants::{Credential, Grant, GrantOwner, GrantToken, ImportAuthorization};
pub use quota::{IMPORT_QUOTA_EXCEEDED, IMPORT_QUOTA_UNKNOWN};
pub use rate::ImportRateLimit;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS import_queue (
        job_id TEXT PRIMARY KEY REFERENCES import_jobs(id), secret BLOB NOT NULL,
        deadline INTEGER NOT NULL, account TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS import_pages (
        item_id TEXT NOT NULL REFERENCES import_items(id), path TEXT NOT NULL, payload TEXT NOT NULL,
        PRIMARY KEY(item_id,path));
        CREATE TABLE IF NOT EXISTS import_results (
        item_id TEXT PRIMARY KEY REFERENCES import_items(id), plan TEXT NOT NULL, summary TEXT);
        CREATE TABLE IF NOT EXISTS import_source_accounts (
        job_id TEXT PRIMARY KEY NOT NULL REFERENCES import_jobs(id), account TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS import_retries (
        item_id TEXT PRIMARY KEY NOT NULL REFERENCES import_items(id),
        job_id TEXT NOT NULL UNIQUE REFERENCES import_jobs(id));
        CREATE INDEX IF NOT EXISTS import_item_destination ON import_items(
        target_owner COLLATE NOCASE, target_name COLLATE NOCASE);
        CREATE TABLE IF NOT EXISTS import_installs (
        item_id TEXT PRIMARY KEY REFERENCES import_items(id), nonce TEXT NOT NULL UNIQUE,
        prepared INTEGER NOT NULL DEFAULT 0 CHECK(prepared IN (0,1)));
        CREATE TABLE IF NOT EXISTS import_origins (
        local_id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id),
        kind TEXT NOT NULL, source_id TEXT NOT NULL, source_provider TEXT NOT NULL,
        original_number TEXT NOT NULL, source_url TEXT NOT NULL, external_author_id TEXT,
        original_login TEXT NOT NULL, imported_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        UNIQUE(repository_id,kind,source_id));
        CREATE TABLE IF NOT EXISTS import_notes (
        id TEXT PRIMARY KEY REFERENCES import_origins(local_id), pull_request_id TEXT NOT NULL REFERENCES pull_requests(id),
        body TEXT NOT NULL, created_at TEXT NOT NULL, detail TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS import_authors (
        item_id TEXT NOT NULL REFERENCES import_items(id), email TEXT NOT NULL COLLATE NOCASE,
        commits INTEGER NOT NULL, PRIMARY KEY(item_id,email));
        CREATE VIEW IF NOT EXISTS import_attribution AS SELECT o.*, u.username AS local_author
        FROM import_origins o LEFT JOIN oauth_links l ON o.source_provider=l.provider AND o.external_author_id=l.external_id
        LEFT JOIN users u ON u.id=l.user_id;
        CREATE VIEW IF NOT EXISTS forge_pulls AS SELECT p.*,r.owner AS repository_owner,r.name AS repository_name,a.*
        FROM pull_requests p JOIN repositories r ON p.repository_id=r.id LEFT JOIN import_attribution a ON a.local_id=p.id;
        CREATE VIEW IF NOT EXISTS forge_issues AS SELECT i.*,r.owner AS repository_owner,r.name AS repository_name,a.*
        FROM issues i JOIN repositories r ON i.repository_id=r.id LEFT JOIN import_attribution a ON a.local_id=i.id;
        CREATE VIEW IF NOT EXISTS forge_comments AS SELECT c.*,a.* FROM issue_comments c LEFT JOIN import_attribution a ON a.local_id=c.id;")
        .execute(pool).await?;
    rate::migrate(pool).await?;
    grants::migrate(pool).await
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
pub struct Origin {
    pub source_provider: Option<String>,
    pub original_number: Option<String>,
    pub source_url: Option<String>,
    pub external_author_id: Option<String>,
    pub original_login: Option<String>,
    pub local_author: Option<String>,
    pub imported_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, utoipa::ToSchema)]
#[schema(as = ImportPlan)]
pub struct Plan {
    pub source: String,
    pub owner: String,
    pub name: String,
    pub remote_id: String,
    pub branch: String,
    pub size_kib: u64,
    // A pre-upgrade queued plan has no proof of read-only consent.
    #[serde(default)]
    #[schema(required = true)]
    pub allow_readonly: bool,
    pub history: bool,
    pub skip: bool,
}

pub struct Job {
    pub id: String,
    pub user: String,
    pub provider: String,
    pub account: String,
    pub plans: Vec<Plan>,
    pub secret: Credential,
    pub seconds: i64,
}

pub struct Record {
    pub id: String,
    pub number: String,
    pub kind: &'static str,
    pub url: String,
    pub author_id: Option<String>,
    pub login: String,
    pub created: String,
    pub body: String,
    pub detail: Value,
}

pub struct Discussion {
    pub record: Record,
    pub title: String,
    pub updated: String,
    pub state: String,
    pub branches: Option<(String, String)>,
    pub notes: Vec<Record>,
}

#[derive(PartialEq, Eq)]
pub enum InstallState {
    Staging,
    Unpublished,
    Published,
}

pub struct Publication {
    pub branch: String,
    pub discussions: Vec<Discussion>,
    pub authors: std::collections::BTreeMap<String, u64>,
    pub summary: Value,
}

#[derive(sqlx::FromRow, Serialize, utoipa::ToSchema)]
pub struct HistoricalNote {
    id: String,
    pull_request_id: String,
    #[sqlx(flatten)]
    #[serde(flatten)]
    origin: Origin,
    kind: String,
    body: String,
    created_at: String,
    detail: String,
}

async fn remember(
    conn: &mut SqliteConnection,
    repo: &str,
    provider: &str,
    record: &Record,
) -> Result<String, StoreError> {
    let id = Uuid::now_v7().to_string();
    sqlx::query("INSERT INTO import_origins(local_id,repository_id,kind,source_id,source_provider,original_number,source_url,external_author_id,original_login) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(&id).bind(repo).bind(record.kind).bind(&record.id).bind(provider).bind(&record.number)
        .bind(&record.url).bind(&record.author_id).bind(&record.login).execute(conn).await?;
    Ok(id)
}

// Use the same grants for discovery, queueing, execution and publication.
// A changed password requirement or account kind invalidates queued grants too.
async fn owners(conn: &mut SqliteConnection, actor: &str) -> Result<Vec<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "WITH actor AS (SELECT u.id,u.username,u.is_superadmin FROM users u
            JOIN auth_accounts a ON a.user_id=u.id WHERE u.id=? AND u.kind='human' AND a.must_change_password=0)
         , destinations(name) AS (SELECT username FROM actor WHERE NOT EXISTS(SELECT 1 FROM organizations WHERE slug=actor.username)
          UNION SELECT o.slug FROM organizations o JOIN actor u
          WHERE u.is_superadmin OR EXISTS(SELECT 1 FROM organization_memberships m
            WHERE m.organization_id=o.id AND m.user_id=u.id AND m.role IN ('admin','owner')))
         SELECT name FROM destinations WHERE NOT EXISTS(SELECT 1 FROM users WHERE username=destinations.name COLLATE NOCASE AND kind='agent')",
    ).bind(actor).fetch_all(conn).await?)
}

async fn human(tx: &mut Transaction<'_, Sqlite>, reader: &ReplayReader) -> Result<(), StoreError> {
    match reader.operator(tx).await? {
        Operator::Automation => Err(StoreError::Forbidden),
        Operator::Admin | Operator::Member(_) => Ok(()),
    }
}

async fn own(
    tx: &mut Transaction<'_, Sqlite>,
    reader: &ReplayReader,
    id: &str,
) -> Result<ImportJobRecord, StoreError> {
    human(tx, reader).await?;
    sqlx::query_as("SELECT * FROM import_jobs WHERE id=? AND user_id=?")
        .bind(id)
        .bind(reader.actor())
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ImportResult {
    item: ImportItemRecord,
    #[schema(required = true)]
    summary: Option<ImportSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry: Option<ImportRetry>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportRetry {
    history: bool,
    remote_id: String,
    #[schema(required = true)]
    job_id: Option<String>,
}

#[derive(Serialize, Deserialize, sqlx::FromRow, utoipa::ToSchema)]
struct ImportContributor {
    email: String,
    commits: i64,
    #[schema(required = true)]
    user: Option<String>,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
struct ImportSummary {
    refs: u64,
    commits: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    lfs: bool,
    branch: String,
    history: bool,
    pulls: u64,
    issues: u64,
    comments: u64,
    missing: Vec<String>,
    // These two fields are always rebuilt from current identity mappings.
    #[serde(default)]
    #[schema(required = true)]
    contributors: Vec<ImportContributor>,
    #[serde(default)]
    #[schema(required = true)]
    unclaimed: Vec<String>,
}

impl Store {
    pub async fn user_imports(
        &self,
        reader: &ReplayReader,
    ) -> Result<Vec<ImportJobRecord>, StoreError> {
        let mut tx = self.pool.begin().await?;
        human(&mut tx, reader).await?;
        let mut jobs = sqlx::query_as(
            "SELECT j.* FROM import_jobs j WHERE user_id=? AND EXISTS(
                SELECT 1 FROM import_items i JOIN import_results r ON i.id=r.item_id WHERE i.job_id=j.id
             ) ORDER BY j.rowid DESC",
        )
        .bind(reader.actor())
        .fetch_all(&mut *tx)
        .await?;
        for job in &mut jobs {
            rate::attach(&mut tx, job).await?;
        }
        Ok(jobs)
    }

    pub async fn own_import(
        &self,
        reader: &ReplayReader,
        id: &str,
    ) -> Result<ImportJobRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let mut job = own(&mut tx, reader, id).await?;
        rate::attach(&mut tx, &mut job).await?;
        Ok(job)
    }

    pub async fn import_report(
        &self,
        reader: &ReplayReader,
        id: &str,
    ) -> Result<(ImportJobRecord, Vec<ImportResult>), StoreError> {
        let mut tx = self.pool.begin().await?;
        let mut job = own(&mut tx, reader, id).await?;
        rate::attach(&mut tx, &mut job).await?;
        let rows: Vec<ImportItemRecord> =
            sqlx::query_as("SELECT * FROM import_items WHERE job_id=? ORDER BY rowid")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        let mut items = Vec::with_capacity(rows.len());
        let allowed = if job.state == "failed" {
            owners(&mut tx, reader.actor()).await?
        } else {
            Vec::new()
        };
        for item in rows {
            let summary = Self::import_summary(&mut tx, &item.id).await?;
            let retry = if job.state == "failed" && item.state == "failed" {
                retry::report(&mut tx, reader.actor(), &item.id, &allowed).await?
            } else {
                None
            };
            items.push(ImportResult {
                item,
                summary,
                retry,
            });
        }
        Ok((job, items))
    }

    pub async fn occupied_import_paths(&self) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT lower(owner || '/' || name) FROM repositories
            UNION ALL SELECT lower(owner || '/' || name) FROM reserved_repository_names",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn import_destinations(
        &self,
        reader: &ReplayReader,
    ) -> Result<Vec<String>, StoreError> {
        let mut tx = self.pool.begin().await?;
        human(&mut tx, reader).await?;
        owners(&mut tx, reader.actor()).await
    }

    pub async fn import_owners(&self, actor: &str) -> Result<Vec<String>, StoreError> {
        owners(&mut *self.pool.acquire().await?, actor).await
    }

    pub async fn import_catalog(
        &self,
        reader: &ReplayReader,
    ) -> Result<(String, Vec<String>, std::collections::HashSet<String>), StoreError> {
        let mut tx = self.pool.begin().await?;
        human(&mut tx, reader).await?;
        let actor = reader.actor();
        let username = sqlx::query_scalar("SELECT username FROM users WHERE id=?")
            .bind(actor)
            .fetch_one(&mut *tx)
            .await?;
        let owners = owners(&mut tx, actor).await?;
        let sources=sqlx::query_scalar("SELECT DISTINCT source_url FROM import_items i JOIN import_jobs j ON i.job_id=j.id WHERE j.user_id=? AND i.state='succeeded'").bind(actor).fetch_all(&mut *tx).await?;
        Ok((username, owners, sources.into_iter().collect()))
    }

    pub async fn import_page(&self, item: &str, path: &str) -> Result<Option<String>, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT payload FROM import_pages WHERE item_id=? AND path=?")
                .bind(item)
                .bind(path)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    pub async fn save_import_page(
        &self,
        item: &str,
        path: &str,
        page: &str,
    ) -> Result<(), StoreError> {
        let result=sqlx::query("INSERT INTO import_pages(item_id,path,payload) SELECT id,?,? FROM import_items WHERE id=? AND state='running' AND (SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM import_pages WHERE item_id=?) + ? <= 33554432")
            .bind(path).bind(page).bind(item).bind(item).bind(page.len() as i64).execute(&self.pool).await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidValue("history limit".into()));
        }
        Ok(())
    }
    pub async fn enqueue_import(
        &self,
        reader: &ReplayReader,
        job: Job,
        key: &MasterKey,
    ) -> Result<(), StoreError> {
        self.enqueue_import_with_quota(reader, job, key, 0).await
    }

    pub async fn enqueue_import_with_quota(
        &self,
        reader: &ReplayReader,
        job: Job,
        key: &MasterKey,
        total_bytes: u64,
    ) -> Result<(), StoreError> {
        self.enqueue_import_job(reader, job, key, None, total_bytes)
            .await
    }

    pub async fn enqueue_import_retry(
        &self,
        reader: &ReplayReader,
        job: Job,
        key: &MasterKey,
        failed_item: &str,
    ) -> Result<(), StoreError> {
        self.enqueue_import_retry_with_quota(reader, job, key, failed_item, 0)
            .await
    }

    pub async fn enqueue_import_retry_with_quota(
        &self,
        reader: &ReplayReader,
        job: Job,
        key: &MasterKey,
        failed_item: &str,
        total_bytes: u64,
    ) -> Result<(), StoreError> {
        self.enqueue_import_job(reader, job, key, Some(failed_item), total_bytes)
            .await
    }

    async fn enqueue_import_job(
        &self,
        reader: &ReplayReader,
        job: Job,
        key: &MasterKey,
        failed_item: Option<&str>,
        total_bytes: u64,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        human(&mut tx, reader).await?;
        if reader.actor() != job.user {
            return Err(StoreError::Forbidden);
        }
        let allowed = owners(&mut tx, &job.user).await?;
        let parent = if let Some(item) = failed_item {
            let parent_job = retry::validate(&mut tx, &job, item, &allowed).await?;
            Some((item, parent_job))
        } else if job.plans.iter().any(|plan| !allowed.contains(&plan.owner)) {
            return Err(StoreError::Forbidden);
        } else {
            None
        };
        quota::check_enqueue(&mut tx, &job.plans, total_bytes).await?;
        let secret = match &job.secret {
            Credential::Pat(pat) => key.seal(pat.as_bytes(), job.id.as_bytes())?,
            Credential::Grant(_) => vec![],
        };
        sqlx::query(
            "INSERT INTO import_jobs(id,user_id,provider,state) VALUES(?,?,?,'queued')
             ON CONFLICT(id) DO NOTHING RETURNING id",
        )
        .bind(&job.id)
        .bind(&job.user)
        .bind(&job.provider)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        // Only the provider's stable account ID outlives queue cleanup. Do not
        // infer it for earlier jobs from a current link or a login name.
        sqlx::query("INSERT INTO import_source_accounts(job_id,account) VALUES(?,?)")
            .bind(&job.id)
            .bind(&job.account)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO import_queue VALUES(?,?,unixepoch()+?,?)")
            .bind(&job.id)
            .bind(secret)
            .bind(job.seconds)
            .bind(&job.account)
            .execute(&mut *tx)
            .await?;
        if let Credential::Grant(id) = &job.secret {
            grants::claim(&mut tx, reader, &job, id).await?;
        }
        for plan in &job.plans {
            let item = Uuid::now_v7().to_string();
            sqlx::query("INSERT INTO import_items(id,job_id,source_url,target_owner,target_name,state) VALUES(?,?,?,?,?,?)")
                .bind(&item).bind(&job.id).bind(&plan.source).bind(&plan.owner).bind(&plan.name)
                .bind(if plan.skip {"skipped"} else {"queued"}).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO import_results(item_id,plan) VALUES(?,?)")
                .bind(item)
                .bind(json!(plan).to_string())
                .execute(&mut *tx)
                .await?;
        }
        crate::schedules::audit(
            &mut tx,
            json!({
                "event":"import.queued", "actor":job.user, "job":job.id,
                "provider":job.provider, "count":job.plans.len()
            }),
        )
        .await?;
        if let Some((item, parent_job)) = parent {
            sqlx::query(
                "INSERT INTO import_retries(item_id,job_id) VALUES(?,?)
                 ON CONFLICT DO NOTHING RETURNING item_id",
            )
            .bind(item)
            .bind(&job.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::Conflict)?;
            crate::schedules::audit(
                &mut tx,
                json!({
                    "event":"import.retry", "actor":job.user, "job":job.id,
                    "item":item, "parent_job":parent_job
                }),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn next_import(&self) -> Result<Option<String>, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT job_id FROM import_queue ORDER BY rowid LIMIT 1")
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    pub async fn import_active(&self, job: &str) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM import_queue q JOIN import_jobs j ON j.id=q.job_id
            WHERE j.id=? AND j.state IN ('queued','running') AND q.deadline>unixepoch())",
        )
        .bind(job)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn import_access(
        &self,
        job: &str,
        key: &MasterKey,
    ) -> Result<(Option<String>, String, i64), StoreError> {
        let (secret, account, seconds): (Vec<u8>, String, i64) = sqlx::query_as(
            "SELECT secret,account,deadline-unixepoch() FROM import_queue WHERE job_id=?",
        )
        .bind(job)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)?;
        if secret.is_empty() {
            return Ok((None, account, seconds));
        }
        let token = String::from_utf8(key.open(&secret, job.as_bytes())?)
            .map_err(|_| StoreError::Encryption)?;
        Ok((Some(token), account, seconds))
    }

    pub async fn import_plan(&self, item: &str) -> Result<Plan, StoreError> {
        let raw: String = sqlx::query_scalar("SELECT plan FROM import_results WHERE item_id=?")
            .bind(item)
            .fetch_one(&self.pool)
            .await?;
        serde_json::from_str(&raw)
            .map_err(|_| StoreError::InvalidValue("stored import plan".into()))
    }

    pub async fn import_progress(
        &self,
        item: &ImportItemRecord,
        stage: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let changed=sqlx::query("UPDATE import_jobs SET state='running',cursor=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND state IN ('queued','running')")
            .bind(format!("{}/{}: {stage}",item.target_owner,item.target_name)).bind(&item.job_id).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query(
            "UPDATE import_items SET state='running' WHERE id=? AND state IN ('queued','running')",
        )
        .bind(&item.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn fail_import_item(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        sqlx::query("UPDATE import_items SET state='failed',error=? WHERE id=? AND state IN ('queued','running')")
            .bind(reason).bind(id).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn finish_import(
        &self,
        job: &str,
        caller: Option<&ReplayReader>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Only the scheduler can finish without a caller. Cancellation is
        // scoped to the original submitting account, including for admins.
        let cancel = caller.is_some();
        if let Some(reader) = caller {
            own(&mut tx, reader, job).await?;
        }
        let deleted = sqlx::query("DELETE FROM import_queue WHERE job_id=?")
            .bind(job)
            .execute(&mut *tx)
            .await?;
        if deleted.rows_affected() == 0 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("DELETE FROM import_pages WHERE item_id IN (SELECT id FROM import_items WHERE job_id=?)").bind(job).execute(&mut *tx).await?;
        sqlx::query("UPDATE import_items SET state=?,error=? WHERE job_id=? AND state IN ('queued','running')")
            .bind(if cancel {"cancelled"}else{"failed"}).bind(if cancel {"已取消"}else{"任务超时或授权不可用"}).bind(job).execute(&mut *tx).await?;
        sqlx::query("UPDATE import_jobs SET (imported,skipped,failed,state)=(SELECT sum(state='succeeded'),sum(state='skipped'),sum(state='failed'),CASE WHEN ? THEN 'cancelled' WHEN sum(state='failed')>0 THEN 'failed' ELSE 'succeeded' END FROM import_items WHERE job_id=?), cursor=NULL,updated_at=CURRENT_TIMESTAMP WHERE id=?")
            .bind(cancel).bind(job).bind(job).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_log(event) SELECT json_object('event','import.finished','actor',user_id,'job',id,'state',state,'imported',imported,'failed',failed,'skipped',skipped) FROM import_jobs WHERE id=?")
            .bind(job).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    // This intent survives rollback of the larger transaction which publishes
    // Git and the historical records. Cancellation must not remove it.
    pub async fn begin_import_install(&self, item: &str, nonce: &str) -> Result<(), StoreError> {
        let inserted = sqlx::query(
            "INSERT INTO import_installs(item_id,nonce)
            SELECT i.id,? FROM import_items i JOIN import_queue q ON q.job_id=i.job_id
            WHERE i.id=? AND i.state='running' AND q.deadline>unixepoch()
            AND NOT EXISTS(SELECT 1 FROM repository_creations c WHERE c.owner=i.target_owner COLLATE NOCASE
                AND c.name=i.target_name COLLATE NOCASE)
            AND NOT EXISTS(SELECT 1 FROM repositories r WHERE r.owner=i.target_owner COLLATE NOCASE
                AND r.name=i.target_name COLLATE NOCASE)",
        )
        .bind(nonce)
        .bind(item)
        .execute(&self.pool)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    pub async fn prepare_import_install(&self, item: &str, nonce: &str) -> Result<(), StoreError> {
        let updated = sqlx::query(
            "UPDATE import_installs SET prepared=1 WHERE item_id=? AND nonce=? AND prepared=0",
        )
        .bind(item)
        .bind(nonce)
        .execute(&self.pool)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    pub async fn pending_import_installs(&self) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT item_id FROM import_installs")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn resolve_import_install(
        &self,
        id: &str,
        resolve: impl FnOnce(&ImportItemRecord, &str, InstallState) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        // Also a barrier for a cancelled SQLx COMMIT: the writer must have
        // finished before we decide whether a rename may be reversed.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some((nonce, prepared)): Option<(String, bool)> =
            sqlx::query_as("SELECT nonce,prepared FROM import_installs WHERE item_id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        else {
            return Ok(());
        };
        let item: ImportItemRecord = sqlx::query_as("SELECT * FROM import_items WHERE id=?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let repos: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id,owner,name FROM repositories
            WHERE id=? OR (owner=? COLLATE NOCASE AND name=? COLLATE NOCASE)",
        )
        .bind(id)
        .bind(&item.target_owner)
        .bind(&item.target_name)
        .fetch_all(&mut *tx)
        .await?;
        let state = match repos.as_slice() {
            _ if !prepared && item.state != "succeeded" => InstallState::Staging,
            [] if item.state != "succeeded" => InstallState::Unpublished,
            [(key, owner, name)]
                if item.state == "succeeded"
                    && key == id
                    && owner == &item.target_owner
                    && name == &item.target_name =>
            {
                InstallState::Published
            }
            _ => return Err(StoreError::Conflict),
        };
        resolve(&item, &nonce, state)?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn finish_import_install(&self, id: &str, nonce: &str) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM import_installs WHERE item_id=? AND nonce=?")
            .bind(id)
            .bind(nonce)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // Git is fully checked in a private staging directory. No network calls
    // or checkout are allowed inside this transaction, only the final rename.
    pub async fn publish_import(
        &self,
        item: &ImportItemRecord,
        nonce: &str,
        publication: Publication,
        install: impl FnOnce() -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        self.publish_import_with_quota(item, nonce, publication, install, 0)
            .await
    }

    pub async fn publish_import_with_quota(
        &self,
        item: &ImportItemRecord,
        nonce: &str,
        publication: Publication,
        install: impl FnOnce() -> Result<(), StoreError>,
        total_bytes: u64,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (provider, actor): (String, String) = sqlx::query_as(
            "SELECT j.provider,j.user_id FROM import_jobs j JOIN import_queue q ON j.id=q.job_id
             JOIN import_items i ON j.id=i.job_id JOIN import_installs p ON p.item_id=i.id
             WHERE i.id=? AND p.nonce=? AND p.prepared=1 AND i.target_owner=? AND i.target_name=?
             AND i.source_url=? AND j.id=? AND j.state='running' AND i.state='running' AND q.deadline>unixepoch()
             AND (length(q.secret)>0 OR EXISTS(SELECT 1 FROM import_grants g WHERE g.job_id=j.id
                 AND g.user_id=j.user_id AND g.provider=j.provider AND g.external_id=q.account))
             AND NOT EXISTS(SELECT 1 FROM repository_creations c WHERE c.owner=i.target_owner COLLATE NOCASE
                 AND c.name=i.target_name COLLATE NOCASE)",
        ).bind(&item.id).bind(nonce).bind(&item.target_owner).bind(&item.target_name)
            .bind(&item.source_url).bind(&item.job_id).fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        if !owners(&mut tx, &actor).await?.contains(&item.target_owner) {
            return Err(StoreError::Forbidden);
        }
        let repo = &item.id;
        quota::check_publish(&mut tx, repo, &publication.summary, total_bytes).await?;
        sqlx::query("INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES(?,?,?,?,'private')")
            .bind(repo).bind(&item.target_owner).bind(&item.target_name).bind(&publication.branch).execute(&mut *tx).await?;
        for d in publication.discussions {
            let r = &d.record;
            let id = remember(&mut tx, repo, &provider, r).await?;
            if let Some((head, base)) = &d.branches {
                sqlx::query("INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch,state,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)")
                    .bind(&id).bind(repo).bind(&d.title).bind(&r.body).bind(head).bind(base).bind(&d.state).bind(&r.created).bind(&d.updated).execute(&mut *tx).await?;
            } else {
                sqlx::query("INSERT INTO issues(id,repository_id,title,body,state,author,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?)")
                    .bind(&id).bind(repo).bind(&d.title).bind(&r.body).bind(&d.state).bind(format!("{provider}:{}",r.login)).bind(&r.created).bind(&d.updated).execute(&mut *tx).await?;
            }
            for note in d.notes {
                let key = remember(&mut tx, repo, &provider, &note).await?;
                if d.branches.is_some() {
                    sqlx::query("INSERT INTO import_notes VALUES(?,?,?,?,?)")
                        .bind(key)
                        .bind(&id)
                        .bind(note.body)
                        .bind(note.created)
                        .bind(note.detail.to_string())
                        .execute(&mut *tx)
                        .await?;
                } else {
                    sqlx::query("INSERT INTO issue_comments(id,issue_id,author,body,created_at) VALUES(?,?,?,?,?)").bind(key).bind(&id).bind(format!("{provider}:{}",note.login)).bind(note.body).bind(note.created).execute(&mut *tx).await?;
                }
            }
        }
        for (email, count) in publication.authors {
            sqlx::query("INSERT INTO import_authors VALUES(?,?,?)")
                .bind(repo)
                .bind(email)
                .bind(count as i64)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE import_results SET summary=? WHERE item_id=?")
            .bind(publication.summary.to_string())
            .bind(repo)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE import_items SET state='succeeded' WHERE id=?")
            .bind(repo)
            .execute(&mut *tx)
            .await?;
        // Inserting historical discussions can itself exhaust the deadline.
        if !sqlx::query_scalar::<_, bool>(
            "SELECT deadline>unixepoch() FROM import_queue WHERE job_id=?",
        )
        .bind(&item.job_id)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::Conflict);
        }
        install()?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn import_git_bytes(&self, item: &str) -> Result<u64, StoreError> {
        let bytes: i64 = sqlx::query_scalar("SELECT json_extract(summary,'$.bytes') FROM import_results WHERE item_id=? AND json_type(summary,'$.bytes')='integer'")
            .bind(item).fetch_one(&self.pool).await?;
        bytes
            .try_into()
            .map_err(|_| StoreError::InvalidValue("import size".into()))
    }

    async fn import_summary(
        tx: &mut SqliteConnection,
        item: &str,
    ) -> Result<Option<ImportSummary>, StoreError> {
        let raw: Option<String> =
            sqlx::query_scalar("SELECT summary FROM import_results WHERE item_id=?")
                .bind(item)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        let Some(raw) = raw else {
            return Ok(None);
        };
        let mut summary: ImportSummary = serde_json::from_str(&raw)
            .map_err(|_| StoreError::InvalidValue("import summary".into()))?;
        summary.contributors=sqlx::query_as("SELECT a.email,a.commits,CASE WHEN count(DISTINCT u.id)=1 THEN min(u.username) END AS user FROM import_authors a
            LEFT JOIN contributor_aliases c ON c.email=a.email LEFT JOIN oauth_links l ON l.provider=c.provider AND l.external_id=c.external_id LEFT JOIN users u ON u.id=l.user_id WHERE a.item_id=? GROUP BY a.email ORDER BY a.commits DESC,a.email")
            .bind(item).fetch_all(&mut *tx).await?;
        summary.unclaimed=sqlx::query_scalar("SELECT DISTINCT original_login FROM import_attribution WHERE repository_id=? AND local_author IS NULL ORDER BY original_login").bind(item).fetch_all(tx).await?;
        Ok(Some(summary))
    }

    pub async fn import_notes(
        &self,
        pr: &str,
        session: Option<&str>,
    ) -> Result<Vec<HistoricalNote>, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::check_pr_reader(&mut tx, pr, session).await?;
        let notes = sqlx::query_as("SELECT n.*,a.* FROM import_notes n JOIN import_attribution a ON a.local_id=n.id WHERE pull_request_id=? ORDER BY created_at,n.rowid")
            .bind(pr).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(notes)
    }
}
