// SPDX-License-Identifier: GPL-3.0-or-later
//! Compact Run history. All counts, cursor lookups and rows share one read snapshot.
use super::{AuthUserRecord, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobQuery {
    pub limit: Option<u32>,
    pub level: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub focus: Option<String>,
}

#[derive(Serialize)]
pub struct JobHistory {
    pub items: Vec<JobSummary>,
    pub counts: BTreeMap<String, i64>,
    pub queued: bool,
    pub workers: Vec<String>,
    pub newer: bool,
    pub older: bool,
    pub missing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_merge_discovery: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_grant: Option<GrantReceipt>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct GrantReceipt {
    branch: String,
    revision: String,
    path: String,
    revoked: bool,
    attached: bool,
}

// Avoid reading command and environment payloads into the web list.
#[derive(Serialize, sqlx::FromRow)]
pub struct JobSummary {
    pub id: String,
    pub run_id: String,
    workflow_name: String,
    job_key: String,
    needs: String,
    matrix: String,
    state: String,
    state_version: i64,
    trust_level: String,
    runner_server_id: Option<String>,
    error: Option<String>,
    attempts: i64,
    max_attempts: i64,
    timeout_minutes: i64,
    workflow_deadline: Option<i64>,
    attempt_deadline: Option<i64>,
    created_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    merge_oid: Option<String>,
    dispatch_oid: Option<String>,
    run_oid: Option<String>,
    schedule_oid: Option<String>,
    scheduled_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    push_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    push_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    check_pr_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    check_source_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    check_target_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trusted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grouped: Option<bool>,
}

macro_rules! history {
    ($($sql:literal),+) => {
        concat!(
            "WITH visible AS (
            SELECT j.id,j.created_at,j.trust_level,j.state,j.runner_server_id,j.started_at
            FROM jobs j WHERE j.run_id=?1 AND (?2 IS NULL OR (j.delegated_by=?2
            AND EXISTS(SELECT 1 FROM authorized_jobs a WHERE a.id=j.id)))
        ), filtered AS (SELECT * FROM visible WHERE ?3 IS NULL OR trust_level=?3) ",
            $($sql),+
        )
    };
}

impl Store {
    pub async fn job_history(
        &self,
        run: &str,
        session: Option<&AuthUserRecord>,
        query: &JobQuery,
    ) -> Result<JobHistory, StoreError> {
        let limit = query.limit.unwrap_or(25);
        let level = query.level.as_deref();
        let mut cursors = [&query.before, &query.after, &query.focus]
            .into_iter()
            .flatten();
        let cursor = cursors.next();
        if !(1..=100).contains(&limit)
            || !matches!(level, None | Some("presubmit" | "postsubmit" | "periodic"))
            || cursors.next().is_some()
            || cursor.is_some_and(|s| s.is_empty() || s.len() > 128)
        {
            return Err(StoreError::InvalidValue("job history query".into()));
        }
        let user = session
            .filter(|m| !m.is_superadmin)
            .map(|m| m.user.id.as_str());
        let mut tx = self.pool.begin().await?;
        let totals: Vec<(String, i64, bool)> = sqlx::query_as(history!(
            "SELECT trust_level,count(*),max(state='queued') FROM visible GROUP BY trust_level"
        ))
        .bind(run)
        .bind(user)
        .bind(level)
        .fetch_all(&mut *tx)
        .await?;
        let queued = totals.iter().any(|t| t.2);
        let counts = totals.into_iter().map(|(k, n, _)| (k, n)).collect();
        let workers = sqlx::query_scalar(history!(
            "SELECT DISTINCT runner_server_id FROM visible WHERE started_at IS NOT NULL AND runner_server_id IS NOT NULL ORDER BY runner_server_id"
        )).bind(run).bind(user).bind(level).fetch_all(&mut *tx).await?;
        let post_merge_discovery = if user.is_none() {
            sqlx::query_scalar("SELECT coalesce(outcome,'pending') FROM merge_check_subscriptions WHERE run_id=? AND attempt IS NOT NULL")
                .bind(run).fetch_optional(&mut *tx).await?
        } else {
            None
        };
        let workflow_grant = if let Some(actor) =
            session.filter(|s| s.is_superadmin && s.user.kind == "human")
        {
            sqlx::query_as("SELECT g.branch,g.revision,g.path,g.revoked IS NOT NULL AS revoked,
                EXISTS(SELECT 1 FROM trusted_jobs j WHERE j.run_id=g.run_id) AS attached
                FROM workflow_grants g JOIN users u ON u.id=? AND u.is_superadmin AND u.kind='human' WHERE g.run_id=?")
                .bind(&actor.user.id).bind(run).fetch_optional(&mut *tx).await?
        } else {
            None
        };
        let time: Option<String> = if let Some(id) = cursor {
            sqlx::query_scalar(history!("SELECT created_at FROM filtered WHERE id=?4"))
                .bind(run)
                .bind(user)
                .bind(level)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            None
        };
        let missing = cursor.is_some() && time.is_none();
        let reverse = query.after.is_some() && !missing;
        // Keep a single index range and ordering per direction. CASE expressions in
        // ORDER BY would force SQLite to sort the run on each refresh.
        macro_rules! page {
            ($range:literal) => {history!(
            "SELECT j.id,j.run_id,j.workflow_name,j.job_key,j.needs,j.matrix,j.state,j.state_version,
                j.trust_level,j.runner_server_id,j.error,j.attempts,j.max_attempts,j.timeout_minutes,
                j.workflow_deadline,j.attempt_deadline,j.created_at,j.started_at,j.finished_at,
                j.merge_oid,j.dispatch_oid,j.run_oid,j.schedule_oid,j.scheduled_at,j.push_oid,j.push_branch,
                c.pr_id AS check_pr_id,c.source_oid AS check_source_oid,c.target_oid AS check_target_oid,
                 (SELECT 1 FROM trusted_jobs x WHERE x.job_id=j.id) AS trusted,
                 CASE WHEN j.state IN ('failed','cancelled') AND EXISTS(
                    SELECT 1 FROM jobs sibling WHERE sibling.graph_id=j.graph_id AND sibling.id<>j.id
                 ) THEN 1 END AS grouped
             FROM workflow_job_details j JOIN (
                SELECT id FROM filtered ", $range, " LIMIT ?4
             ) page ON page.id=j.id LEFT JOIN workflow_checks c ON c.job_id=j.id
             ORDER BY j.created_at DESC,j.id DESC"
            )};
        }
        let sql = if time.is_none() {
            page!("ORDER BY created_at DESC,id DESC")
        } else if reverse {
            page!("WHERE (created_at,id)>(?5,?6) ORDER BY created_at,id")
        } else if query.focus.is_some() {
            page!("WHERE (created_at,id)<=(?5,?6) ORDER BY created_at DESC,id DESC")
        } else {
            page!("WHERE (created_at,id)<(?5,?6) ORDER BY created_at DESC,id DESC")
        };
        let mut rows = sqlx::query_as(sql)
            .bind(run)
            .bind(user)
            .bind(level)
            .bind(limit + 1);
        if let Some(t) = time.as_ref() {
            rows = rows.bind(t).bind(cursor);
        }
        let mut items: Vec<JobSummary> = rows.fetch_all(&mut *tx).await?;
        let more = items.len() > limit as usize;
        if more {
            items.remove(if reverse { 0 } else { items.len() - 1 });
        }
        let newer = if reverse {
            more
        } else if query.focus.is_some() && !missing {
            sqlx::query_scalar(history!(
                "SELECT EXISTS(SELECT 1 FROM filtered WHERE (created_at,id)>(?4,?5))"
            ))
            .bind(run)
            .bind(user)
            .bind(level)
            .bind(time)
            .bind(cursor)
            .fetch_one(&mut *tx)
            .await?
        } else {
            query.before.is_some() && !missing
        };
        let older = reverse || more;
        tx.commit().await?;
        Ok(JobHistory {
            items,
            counts,
            queued,
            workers,
            newer,
            older,
            missing,
            post_merge_discovery,
            workflow_grant,
        })
    }
}
