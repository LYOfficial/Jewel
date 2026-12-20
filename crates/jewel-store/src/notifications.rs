// SPDX-License-Identifier: GPL-3.0-or-later
//! Current attention items. State changes replace the occurrence (including
//! its receipts); names and access are always resolved at read time.
use super::{PathApproval, Store, StoreError};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let installed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='notification_items')")
        .fetch_one(&mut *tx).await?;
    if !installed {
        sqlx::raw_sql(include_str!("notifications.sql"))
            .execute(&mut *tx)
            .await?;
    }
    sqlx::raw_sql(include_str!("storage_alerts.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS notification_teams(
        item TEXT NOT NULL REFERENCES notification_items(id) ON DELETE CASCADE,
        team_id TEXT NOT NULL, PRIMARY KEY(item,team_id))",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Notification {
    pub id: String,
    pub kind: String,
    pub resource: String,
    pub state: String,
    pub title: String,
    pub context: String,
    pub run_id: Option<String>,
    pub created_at: String,
    pub unread: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Inbox {
    pub items: Vec<Notification>,
    pub total: i64,
    pub unread: i64,
}

// Bind the authenticated principal once. No subscription or read receipt can
// grant visibility. In particular a host operator may see deployment metadata
// without access to its repository, task, or Run.
macro_rules! feed {
    ($statement:literal) => {
        concat!("WITH viewer AS (SELECT id,username,is_superadmin FROM users WHERE id=?1 AND kind='human'),
visible AS (
    SELECT n.*,r.state,t.title,repo.owner||'/'||repo.name AS context,r.id AS run_id
    FROM notification_items n JOIN runs r ON n.kind='run' AND r.id=n.resource
    JOIN tasks t ON t.id=r.task_id JOIN repositories repo ON repo.id=t.repository_id JOIN viewer u
    WHERE (u.is_superadmin OR EXISTS (SELECT 1 FROM personal_runs a WHERE a.run_id=r.id AND a.user_id=u.id))
    AND r.state IN ('NeedsHuman','MergeConflict','DeployFailed','VerifyFailed','RolledBack','Reviewing')
    AND (r.state!='Reviewing' OR NOT EXISTS (SELECT 1 FROM agent_dispatch a WHERE a.run_id=r.id AND a.pr_id IS NOT NULL))
    AND (r.state NOT IN ('RolledBack','NeedsHuman') OR NOT EXISTS (SELECT 1 FROM run_releases b JOIN deployments d ON d.id=b.deployment_id
        WHERE b.run_id=r.id AND b.phase='finished' AND d.state IN ('rolled_back','failed')
        AND (u.is_superadmin OR EXISTS (SELECT 1 FROM authorized_deployments a WHERE a.user_id=u.id AND a.deployment_id=d.id))))
    UNION ALL
    SELECT n.*,p.state,p.title,repo.owner||'/'||repo.name,NULL
    FROM notification_items n JOIN pull_requests p ON n.kind IN ('review','signature') AND p.id=n.resource
    JOIN repositories repo ON repo.id=p.repository_id JOIN viewer u
    LEFT JOIN agent_dispatch a ON a.pr_id=p.id LEFT JOIN runs r ON r.id=a.run_id
    WHERE p.state='open' AND (u.is_superadmin OR (repo.owner=u.username AND NOT EXISTS(SELECT 1 FROM organizations WHERE slug=repo.owner)))
    AND NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=p.id)
    AND NOT EXISTS (SELECT 1 FROM merge_intents WHERE pr_id=p.id)
    AND (a.run_id IS NULL OR r.state='Reviewing')
    AND ((n.kind='signature' AND EXISTS (SELECT 1 FROM notification_signers s WHERE s.item=n.id AND s.user_id=u.id))
      OR (n.kind='review' AND NOT EXISTS (SELECT 1 FROM merge_pool m WHERE m.run_id=a.run_id)
        AND NOT EXISTS (SELECT 1 FROM agent_reviews v WHERE v.run_id=a.run_id AND v.phase IN ('pending','running'))))
    UNION ALL
    SELECT n.seq,n.id,'team_signature',n.resource,n.created_at,p.state,
        repo.owner||'/'||repo.name,substr(p.id,1,12),NULL
    FROM notification_items n JOIN pull_requests p ON n.kind='signature' AND p.id=n.resource
    JOIN repositories repo ON repo.id=p.repository_id JOIN viewer u
    JOIN merge_signature_wait w ON w.pr_id=p.id
    JOIN merge_candidates c ON c.pr_id=p.id AND c.job_id=w.job_id AND NOT c.held AND c.job_state='succeeded'
    WHERE NOT EXISTS (SELECT 1 FROM merge_intents WHERE pr_id=p.id)
    AND NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=p.id)
    AND EXISTS (SELECT 1 FROM notification_teams a JOIN eligible_team_approvers e USING(team_id)
        WHERE a.item=n.id AND e.repository_id=p.repository_id AND e.user_id=u.id)
    UNION ALL
    SELECT n.*,j.state,j.job_key,repo.owner||'/'||repo.name,r.id
    FROM notification_items n JOIN jobs j ON n.kind='job' AND j.id=n.resource
    JOIN runs r ON r.id=j.run_id JOIN tasks t ON t.id=r.task_id JOIN repositories repo ON repo.id=t.repository_id JOIN viewer u
    WHERE u.is_superadmin OR EXISTS (SELECT 1 FROM authorized_jobs v WHERE v.id=j.id AND v.delegated_by=u.id)
    UNION ALL
    SELECT n.*,CASE WHEN b.phase='inspection' THEN 'release_interrupted' WHEN rr.alerted THEN 'release_stalled' ELSE d.state END,s.name,substr(d.revision,1,12),CASE WHEN u.is_superadmin THEN d.run_id ELSE a.visible_run END
    FROM notification_items n JOIN deployments d ON n.kind='deployment' AND d.id=n.resource
    LEFT JOIN run_releases b ON b.deployment_id=d.id
    LEFT JOIN release_retries rr ON rr.deployment_id=d.id
    JOIN servers s ON s.id=d.server_id JOIN viewer u
    LEFT JOIN authorized_deployments a ON a.user_id=u.id AND a.deployment_id=d.id
    WHERE u.is_superadmin OR a.user_id IS NOT NULL
    UNION ALL
    SELECT n.seq,n.id,'server',n.resource,n.created_at,n.kind,s.name,s.role,NULL
    FROM notification_items n JOIN servers s ON s.id=n.resource JOIN viewer u
    WHERE s.status='ready' AND (n.kind IN ('disk_low','disk_critical','cleanup_error') OR
        (n.kind='cache_high' AND EXISTS (
            SELECT 1 FROM build_cache_pressure_v1 WHERE id=s.id AND level=n.kind)) OR
        (n.kind IN ('artifact_low','artifact_full') AND EXISTS (
            SELECT 1 FROM artifact_pressure_v1 WHERE id=s.id AND level=n.kind)))
      AND (u.is_superadmin OR (s.role!='trusted' AND EXISTS (SELECT 1 FROM server_grants g
          WHERE g.server_id=s.id AND g.user_id=u.id AND (g.manage OR g.operate))))
), inbox AS (SELECT v.*,b.item IS NULL AS unread FROM visible v
    LEFT JOIN notification_reads b ON b.item=v.id AND b.user_id=?1) ", $statement)
    };
}

impl Store {
    pub(super) async fn notify_signers(
        tx: &mut Transaction<'_, Sqlite>,
        pr: &str,
        approvals: &[PathApproval],
    ) -> Result<(), StoreError> {
        let names: std::collections::BTreeSet<_> = approvals
            .iter()
            .filter(|a| !a.approved && !a.username.contains('/'))
            .map(|a| &a.username)
            .collect();
        sqlx::query("INSERT INTO notification_signers(item,user_id) SELECT n.id,u.id FROM notification_items n JOIN users u ON u.username IN (SELECT value FROM json_each(?)) WHERE n.kind='signature' AND n.resource=?")
            .bind(sqlx::types::Json(names)).bind(pr).execute(&mut **tx).await?;
        // Record evaluation even if no team path matched. Signed teams still
        // matter for revocation, but only missing approvals need recipients.
        sqlx::query(
            "INSERT INTO team_wait_policies(pr_id,policy_revision)
            SELECT w.pr_id,v.revision FROM merge_signature_wait w
            JOIN pull_requests p ON p.id=w.pr_id JOIN path_policies v USING(repository_id)
            WHERE w.pr_id=? AND EXISTS (SELECT 1 FROM path_team_approvers a
                WHERE a.repository_id=p.repository_id)",
        )
        .bind(pr)
        .execute(&mut **tx)
        .await?;
        let teams: Vec<_> = approvals
            .iter()
            .filter(|a| a.platform && a.username.contains('/'))
            .map(|a| (&a.pattern, &a.username, !a.approved))
            .collect();
        if !teams.is_empty() {
            sqlx::query(
                "INSERT INTO team_wait_matches(pr_id,team_id,pending)
                SELECT w.pr_id,a.team_id,max(j.value->>2) FROM team_wait_policies w
                JOIN pull_requests p ON p.id=w.pr_id JOIN path_team_approvers a USING(repository_id)
                JOIN json_each(?) j ON a.pattern=j.value->>0 AND a.username=j.value->>1
                WHERE w.pr_id=? GROUP BY w.pr_id,a.team_id",
            )
            .bind(sqlx::types::Json(teams))
            .bind(pr)
            .execute(&mut **tx)
            .await?;
            sqlx::query("INSERT INTO notification_teams(item,team_id)
                SELECT n.id,m.team_id FROM notification_items n JOIN team_wait_matches m ON m.pr_id=n.resource
                WHERE n.kind='signature' AND n.resource=? AND m.pending")
                .bind(pr).execute(&mut **tx).await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn notifications(
        &self,
        user: &str,
        page: u32,
        limit: u32,
        unread_only: bool,
    ) -> Result<Inbox, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::inbox_in(&mut tx, user, page, limit, unread_only).await
    }

    async fn inbox_in(
        tx: &mut sqlx::SqliteConnection,
        user: &str,
        page: u32,
        limit: u32,
        unread_only: bool,
    ) -> Result<Inbox, StoreError> {
        if page == 0 || !(1..=50).contains(&limit) {
            return Err(StoreError::InvalidValue("notification page".into()));
        }
        let (total, unread) = sqlx::query_as(feed!(
            "SELECT count(*),count(*) FILTER (WHERE unread) FROM inbox"
        ))
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
        let items = sqlx::query_as(feed!("SELECT * FROM inbox WHERE NOT ?2 OR unread ORDER BY created_at DESC,seq DESC LIMIT ?3 OFFSET ?4"))
            .bind(user).bind(unread_only).bind(limit).bind(i64::from(page-1)*i64::from(limit)).fetch_all(&mut *tx).await?;
        Ok(Inbox {
            items,
            total,
            unread,
        })
    }

    #[cfg(test)]
    pub(super) async fn read_notifications(
        &self,
        user: &str,
        ids: &[String],
    ) -> Result<u64, StoreError> {
        Self::mark_read_in(&mut *self.pool.acquire().await?, user, ids).await
    }

    pub async fn mark_notifications_read(
        &self,
        session: &str,
        ids: &[String],
    ) -> Result<u64, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user = super::human_session(&mut tx, session, false).await?;
        let changed = Self::mark_read_in(&mut tx, &user, ids).await?;
        tx.commit().await?;
        Ok(changed)
    }

    async fn mark_read_in(
        db: &mut sqlx::SqliteConnection,
        user: &str,
        ids: &[String],
    ) -> Result<u64, StoreError> {
        if ids.is_empty()
            || ids.len() > 50
            || ids
                .iter()
                .any(|id| id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(StoreError::InvalidValue("notification ids".into()));
        }
        Ok(sqlx::query(feed!(
            "INSERT OR IGNORE INTO notification_reads(item,user_id)
            SELECT id,?1 FROM inbox WHERE unread AND id IN (SELECT value FROM json_each(?2))"
        ))
        .bind(user)
        .bind(sqlx::types::Json(ids))
        .execute(db)
        .await?
        .rows_affected())
    }
}

impl super::DashboardRead {
    pub async fn inbox(
        &mut self,
        page: u32,
        limit: u32,
        unread_only: bool,
    ) -> Result<Inbox, StoreError> {
        let user = self.user.as_deref().ok_or(StoreError::Forbidden)?;
        Store::inbox_in(&mut self.tx, user, page, limit, unread_only).await
    }
}
