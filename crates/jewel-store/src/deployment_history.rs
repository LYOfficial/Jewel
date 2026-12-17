// SPDX-License-Identifier: GPL-3.0-or-later
//! Paginate only visible deployments. Counts, cursor visibility and the page
//! share a snapshot, including changes to operator and repository grants.
use super::{DashboardRead, DeploymentRecord, StoreError};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct DeploymentQuery {
    /// Page size when paginating. Omit all parameters for the full list.
    #[param(minimum = 1, maximum = 100)]
    pub limit: Option<u32>,
    /// Older than this visible deployment. Cannot be combined with after.
    pub before: Option<String>,
    /// Newer than this visible deployment. Cannot be combined with before.
    pub after: Option<String>,
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct DeploymentCounts {
    pub total: i64,
    pub finished: i64,
    pub succeeded: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DeploymentPage {
    pub items: Vec<DeploymentRecord<Option<String>>>,
    pub counts: DeploymentCounts,
    pub older: bool,
    pub newer: bool,
    pub missing: bool,
}

impl DashboardRead {
    pub async fn deployment_history(
        &mut self,
        query: &DeploymentQuery,
    ) -> Result<DeploymentPage, StoreError> {
        let limit = query.limit.unwrap_or(25);
        let cursor = query.before.as_deref().or(query.after.as_deref());
        if !(1..=100).contains(&limit)
            || (query.before.is_some() && query.after.is_some())
            || cursor.is_some_and(|id| id.is_empty() || id.len() > 128)
        {
            return Err(StoreError::InvalidValue("deployment history query".into()));
        }
        let user = self.operator.member();
        let tx = &mut *self.tx;
        // Avoid joining grants for instance-wide readers. For members, use the
        // same view as the detail endpoint, including the nullable Run link.
        macro_rules! visible {
            ($($sql:literal),+) => {
                if user.is_some() {
                    concat!("WITH visible AS (SELECT d.id,a.visible_run AS run_id,d.server_id,d.revision,
                        d.state,d.health,d.rollback_revision,d.created_at,d.updated_at
                        FROM deployments d JOIN authorized_deployments a ON a.deployment_id=d.id
                        WHERE a.user_id=?1) ", $($sql),+)
                } else {
                    concat!("WITH visible AS (SELECT * FROM deployments WHERE ?1 IS NULL) ", $($sql),+)
                }
            };
        }
        let counts = sqlx::query_as(visible!(
            "SELECT count(*) AS total,
            count(*) FILTER (WHERE state IN ('succeeded','rolled_back','failed')) AS finished,
            count(*) FILTER (WHERE state='succeeded') AS succeeded FROM visible"
        ))
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
        let time: Option<String> = if let Some(id) = cursor {
            sqlx::query_scalar(visible!("SELECT created_at FROM visible WHERE id=?2"))
                .bind(user)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            None
        };
        let missing = cursor.is_some() && time.is_none();
        let reverse = !missing && query.after.is_some();
        let sql = if time.is_none() {
            visible!("SELECT * FROM visible ORDER BY created_at DESC,id DESC LIMIT ?2")
        } else if reverse {
            visible!("SELECT * FROM visible WHERE (created_at,id)>(?3,?4) ORDER BY created_at,id LIMIT ?2")
        } else {
            visible!("SELECT * FROM visible WHERE (created_at,id)<(?3,?4) ORDER BY created_at DESC,id DESC LIMIT ?2")
        };
        let mut rows = sqlx::query_as(sql).bind(user).bind(limit + 1);
        if let Some(time) = time {
            rows = rows.bind(time).bind(cursor);
        }
        let mut items = rows.fetch_all(&mut *tx).await?;
        let more = items.len() > limit as usize;
        items.truncate(limit as usize);
        if reverse {
            items.reverse();
        }
        Ok(DeploymentPage {
            items,
            counts,
            missing,
            older: reverse || more,
            newer: if reverse {
                more
            } else {
                !missing && query.before.is_some()
            },
        })
    }
}
