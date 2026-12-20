// SPDX-License-Identifier: GPL-3.0-or-later
//! A retry is a new job. Only its receipt points back to the failed item.
use super::*;

#[cfg(test)]
mod tests;

#[derive(sqlx::FromRow)]
struct Evidence {
    #[sqlx(flatten)]
    item: ImportItemRecord,
    provider: String,
    account: Option<String>,
    plan: Option<String>,
    finished: bool,
    child: Option<String>,
}

struct Source {
    parent_job: String,
    provider: String,
    account: String,
    plan: Plan,
    child: Option<String>,
}

// Both preview and submission read the same evidence as the owner's report.
// The left joins preserve the distinction between a missing item and an
// owned item with incomplete evidence.
async fn load(
    conn: &mut SqliteConnection,
    actor: &str,
    item: &str,
    allowed: &[String],
) -> Result<Source, StoreError> {
    let row: Evidence = sqlx::query_as(
        "SELECT i.*, j.provider, a.account, r.plan, t.job_id AS child,
            (j.state='failed' AND i.state='failed' AND r.summary IS NULL
                AND NOT EXISTS(SELECT 1 FROM import_queue WHERE job_id=j.id)
                AND NOT EXISTS(SELECT 1 FROM import_installs WHERE item_id=i.id)) AS finished
         FROM import_items i JOIN import_jobs j ON j.id=i.job_id
         LEFT JOIN import_source_accounts a ON a.job_id=j.id
         LEFT JOIN import_results r ON r.item_id=i.id
         LEFT JOIN import_retries t ON t.item_id=i.id
         WHERE i.id=? AND j.user_id=?",
    )
    .bind(item)
    .bind(actor)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(StoreError::NotFound)?;
    let (Some(account), Some(raw)) = (row.account, row.plan) else {
        return Err(StoreError::Conflict);
    };
    if !row.finished || account.trim().is_empty() || row.provider.trim().is_empty() {
        return Err(StoreError::Conflict);
    }
    // The worker accepts pre-upgrade plans without allow_readonly. Retrying
    // requires a complete saved plan, including the original consent field.
    let plan: Plan = serde_json::from_str(&raw).map_err(|_| StoreError::Conflict)?;
    if serde_json::from_str::<Value>(&raw).map_err(|_| StoreError::Conflict)? != json!(plan)
        || plan.skip
        || plan.source != row.item.source_url
        || plan.owner != row.item.target_owner
        || plan.name != row.item.target_name
        || plan.source.trim().is_empty()
        || plan.owner.trim().is_empty()
        || plan.name.trim().is_empty()
        || plan.remote_id.trim().is_empty()
        || plan.branch.trim().is_empty()
    {
        return Err(StoreError::Conflict);
    }
    // A receipt must stay visible even after the child installed the repository
    // or the submitter lost organization access. It never authorizes another job.
    if row.child.is_none() {
        if !allowed.contains(&plan.owner) {
            return Err(StoreError::Forbidden);
        }
        if occupied(conn, &plan).await? {
            return Err(StoreError::InvalidValue(OCCUPIED_DESTINATION.into()));
        }
    }
    Ok(Source {
        parent_job: row.item.job_id,
        provider: row.provider,
        account,
        plan,
        child: row.child,
    })
}

async fn occupied(conn: &mut SqliteConnection, plan: &Plan) -> Result<bool, StoreError> {
    // Recycled repositories keep their row. Rename intents and retired paths
    // are both exposed by reserved_repository_names. A pending installation
    // can outlive cancellation, failure and deletion of its queue entry.
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM repositories
            WHERE owner=?1 COLLATE NOCASE AND name=?2 COLLATE NOCASE)
         OR EXISTS(SELECT 1 FROM reserved_repository_names
            WHERE owner=?1 COLLATE NOCASE AND name=?2 COLLATE NOCASE)
         OR EXISTS(SELECT 1 FROM repository_creations
            WHERE owner=?1 COLLATE NOCASE AND name=?2 COLLATE NOCASE)
         OR EXISTS(SELECT 1 FROM import_items i
            WHERE target_owner=?1 COLLATE NOCASE AND target_name=?2 COLLATE NOCASE
            AND (i.state IN ('queued','running','succeeded') OR EXISTS(
                SELECT 1 FROM import_installs WHERE item_id=i.id)))",
    )
    .bind(&plan.owner)
    .bind(&plan.name)
    .fetch_one(conn)
    .await?)
}

pub(super) async fn report(
    conn: &mut SqliteConnection,
    actor: &str,
    item: &str,
    allowed: &[String],
) -> Result<Option<ImportRetry>, StoreError> {
    match load(conn, actor, item, allowed).await {
        Ok(source) => Ok(Some(ImportRetry {
            history: source.plan.history,
            remote_id: source.plan.remote_id,
            job_id: source.child,
        })),
        Err(StoreError::InvalidValue(reason)) if reason == OCCUPIED_DESTINATION => Ok(None),
        Err(StoreError::Conflict | StoreError::Forbidden) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn available(
    conn: &mut SqliteConnection,
    actor: &str,
    item: &str,
    allowed: &[String],
) -> Result<Source, StoreError> {
    let source = load(conn, actor, item, allowed).await?;
    if source.child.is_some() {
        return Err(StoreError::Conflict);
    }
    Ok(source)
}

impl Store {
    pub async fn import_retry_source(
        &self,
        reader: &ReplayReader,
        failed_item: &str,
    ) -> Result<(String, String, Plan), StoreError> {
        let mut tx = self.pool.begin().await?;
        human(&mut tx, reader).await?;
        let allowed = owners(&mut tx, reader.actor()).await?;
        let source = available(&mut tx, reader.actor(), failed_item, &allowed).await?;
        Ok((source.provider, source.account, source.plan))
    }
}

pub(super) async fn validate(
    conn: &mut SqliteConnection,
    job: &Job,
    item: &str,
    allowed: &[String],
) -> Result<String, StoreError> {
    let source = available(conn, &job.user, item, allowed).await?;
    let [plan] = job.plans.as_slice() else {
        return Err(StoreError::Conflict);
    };
    if job.provider != source.provider
        || job.account != source.account
        || job.id.trim().is_empty()
        || plan.skip
        || plan.branch.trim().is_empty()
        || plan.source != source.plan.source
        || plan.owner != source.plan.owner
        || plan.name != source.plan.name
        || plan.remote_id != source.plan.remote_id
        || plan.history != source.plan.history
    {
        return Err(StoreError::Conflict);
    }
    Ok(source.parent_job)
}
