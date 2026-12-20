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
    /// Exact terminal state. If prefix is supplied, both filters must match.
    #[param(pattern = "^(failed|rolled_back|succeeded)$")]
    pub outcome: Option<String>,
    /// Literal prefix of the deployment ID, visible Run ID, revision or rollback revision.
    /// ASCII case-insensitive; % and _ are literal. Use 1–128 UTF-8 bytes with no
    /// leading or trailing whitespace and no control characters.
    #[param(min_length = 1, max_length = 128)]
    pub prefix: Option<String>,
    /// Older than this matching visible deployment. Cannot be combined with after.
    pub before: Option<String>,
    /// Newer than this matching visible deployment. Cannot be combined with before.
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
        let outcome = query.outcome.as_deref();
        let prefix = query.prefix.as_deref();
        let cursor = query.before.as_deref().or(query.after.as_deref());
        if !(1..=100).contains(&limit)
            || !matches!(outcome, None | Some("failed" | "rolled_back" | "succeeded"))
            || prefix.is_some_and(|s| {
                !(1..=128).contains(&s.len()) || s.trim() != s || s.chars().any(char::is_control)
            })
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
        // Compare only the projected columns. SQLite NOCASE folds ASCII, and
        // substring equality treats every character in the prefix literally.
        macro_rules! filtered {
            ($sql:literal) => {
                visible!(
                    ", filtered AS (SELECT * FROM visible WHERE (?2 IS NULL OR state=?2)
                     AND (?3 IS NULL OR substr(id,1,length(?3))=?3 COLLATE NOCASE
                         OR substr(run_id,1,length(?3))=?3 COLLATE NOCASE
                         OR substr(revision,1,length(?3))=?3 COLLATE NOCASE
                         OR substr(rollback_revision,1,length(?3))=?3 COLLATE NOCASE)) ",
                    $sql
                )
            };
        }
        let counts = sqlx::query_as(filtered!(
            "SELECT count(*) AS total,
            count(*) FILTER (WHERE state IN ('succeeded','rolled_back','failed')) AS finished,
            count(*) FILTER (WHERE state='succeeded') AS succeeded FROM filtered"
        ))
        .bind(user)
        .bind(outcome)
        .bind(prefix)
        .fetch_one(&mut *tx)
        .await?;
        let time: Option<String> = if let Some(id) = cursor {
            sqlx::query_scalar(filtered!("SELECT created_at FROM filtered WHERE id=?4"))
                .bind(user)
                .bind(outcome)
                .bind(prefix)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            None
        };
        let missing = cursor.is_some() && time.is_none();
        let reverse = !missing && query.after.is_some();
        let sql = if time.is_none() {
            filtered!("SELECT * FROM filtered ORDER BY created_at DESC,id DESC LIMIT ?4")
        } else if reverse {
            filtered!("SELECT * FROM filtered WHERE (created_at,id)>(?5,?6) ORDER BY created_at,id LIMIT ?4")
        } else {
            filtered!("SELECT * FROM filtered WHERE (created_at,id)<(?5,?6) ORDER BY created_at DESC,id DESC LIMIT ?4")
        };
        let mut rows = sqlx::query_as(sql)
            .bind(user)
            .bind(outcome)
            .bind(prefix)
            .bind(limit + 1);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{with_request_actor, Store};
    use std::path::PathBuf;

    async fn fixture() -> Result<(Store, PathBuf), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-history-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql(
            "INSERT INTO users(id,username,display_name) VALUES('owner','acme','Alice');
             INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('owner','test',0);
             INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('repo','acme','app','main','private');
             INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                 VALUES('task','repo','Publish','','single','human_required',1);
             INSERT INTO runs(id,task_id,state) VALUES('Run-Private','task','Deploying');
             INSERT INTO servers(id,name,host,port,user,role,region) VALUES('s','node','localhost',22,'user','deploy','local');
             INSERT INTO server_grants VALUES('s','owner',0,1,0,0);
             WITH records(id,revision,state,rollback_revision) AS (VALUES
                 ('D9','Ab%_90','failed',NULL),
                 ('D8','ab%_80','succeeded',NULL),
                 ('D7','AB%_70','failed',NULL),
                 ('D6','Ab%X60','failed',NULL),
                 ('D5','AbX_50','failed',NULL),
                 ('D4','aB%_40','failed',NULL),
                 ('D3','Éx 30','rolled_back','Base-Old'),
                 ('D2','Ab%_20','failed',NULL),
                 ('D1','Ab%_10','failed',NULL),
                 ('D0','Ab%_00','queued',NULL))
             INSERT INTO deployments(id,run_id,server_id,revision,state,health,rollback_revision,created_at)
                 SELECT id,'Run-Private','s',revision,state,'pending',rollback_revision,'2026-01-01' FROM records;",
        )
        .execute(store.pool())
        .await?;
        Ok((store, path))
    }

    fn ids(page: &DeploymentPage) -> Vec<&str> {
        page.items.iter().map(|d| d.id.as_str()).collect()
    }

    fn counts(page: &DeploymentPage) -> (i64, i64, i64) {
        (
            page.counts.total,
            page.counts.finished,
            page.counts.succeeded,
        )
    }

    #[tokio::test]
    async fn filtered_pages_keep_counts_and_stable_time_ties() -> Result<(), StoreError> {
        let (store, path) = fixture().await?;
        let mut view = store.dashboard(None).await?;
        let mut query = DeploymentQuery {
            limit: Some(2),
            outcome: Some("failed".into()),
            prefix: Some("ab%_".into()),
            ..Default::default()
        };
        let first = view.deployment_history(&query).await?;
        assert_eq!(counts(&first), (5, 5, 0));
        assert_eq!(ids(&first), ["D9", "D7"]);
        assert!(first.older && !first.newer && !first.missing);
        query.before = Some("D7".into());
        let middle = view.deployment_history(&query).await?;
        assert_eq!(ids(&middle), ["D4", "D2"]);
        assert!(middle.older && middle.newer && !middle.missing);
        query.before = Some("D2".into());
        let last = view.deployment_history(&query).await?;
        assert_eq!(ids(&last), ["D1"]);
        assert!(!last.older && last.newer && !last.missing);
        query.before = None;
        query.after = Some("D1".into());
        let back = view.deployment_history(&query).await?;
        assert_eq!(back.items, middle.items);
        assert_eq!(counts(&back), counts(&first));
        assert!(back.older && back.newer && !back.missing);
        query.after = Some("D4".into());
        let top = view.deployment_history(&query).await?;
        assert_eq!(top.items, first.items);
        assert!(top.older && !top.newer && !top.missing);

        // D8 fails only the outcome, D6 only the literal prefix.
        for (before, after) in [
            (Some("D8"), None),
            (None, Some("D6")),
            (None, Some("absent")),
        ] {
            query.before = before.map(String::from);
            query.after = after.map(String::from);
            let reset = view.deployment_history(&query).await?;
            assert!(reset.missing && reset.older && !reset.newer);
            assert_eq!(reset.items, first.items);
            assert_eq!(counts(&reset), counts(&first));
        }
        drop(view);
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn literal_prefixes_and_query_bounds() -> Result<(), StoreError> {
        let (store, path) = fixture().await?;
        let mut view = store.dashboard(None).await?;
        for (prefix, outcome, expected) in [
            (None, None, (10, 9, 1)),
            (Some("AB%_"), None, (7, 6, 1)),
            (Some("d"), Some("succeeded"), (1, 1, 1)),
            (Some("bASE-"), Some("rolled_back"), (1, 1, 0)),
            (Some("ÉX 3"), None, (1, 1, 0)),
            (Some("éx"), None, (0, 0, 0)),
            (Some("X_50"), None, (0, 0, 0)),
            (None, Some("failed"), (7, 7, 0)),
        ] {
            let query = DeploymentQuery {
                prefix: prefix.map(String::from),
                outcome: outcome.map(String::from),
                ..Default::default()
            };
            let page = view.deployment_history(&query).await?;
            assert_eq!(counts(&page), expected);
            assert_eq!(page.items.len() as i64, expected.0);
        }
        let mut query = DeploymentQuery::default();
        for outcome in ["", "FAILED", "queued", "failed ", "rolled-back"] {
            query.outcome = Some(outcome.into());
            assert!(matches!(
                view.deployment_history(&query).await,
                Err(StoreError::InvalidValue(_))
            ));
        }
        query.outcome = None;
        let max = "é".repeat(64);
        query.prefix = Some(max.clone());
        assert!(view.deployment_history(&query).await?.items.is_empty());
        for prefix in [
            "",
            " a",
            "a\u{3000}",
            "a\nb",
            "a\0b",
            "a\u{9f}b",
            &format!("{max}x"),
        ] {
            query.prefix = Some(prefix.into());
            assert!(matches!(
                view.deployment_history(&query).await,
                Err(StoreError::InvalidValue(_))
            ));
        }
        drop(view);
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn search_respects_run_and_deployment_grants_per_snapshot() -> Result<(), StoreError> {
        let (store, path) = fixture().await?;
        let session = store.issue_password_session("owner", "test").await?;
        with_request_actor("owner".into(), async {
            let mut query = DeploymentQuery {
                prefix: Some("rUN-p".into()),
                before: Some("D8".into()),
                ..Default::default()
            };
            let mut original = store.dashboard(Some(&session)).await?;
            sqlx::query("INSERT INTO organizations(id,slug,name) VALUES('org','acme','Team')")
                .execute(store.pool())
                .await?;
            let visible = original.deployment_history(&query).await?;
            assert_eq!(counts(&visible), (10, 9, 1));
            assert!(!visible.missing && visible.newer);
            assert_eq!(visible.items[0].run_id.as_deref(), Some("Run-Private"));
            drop(original);

            let mut member = store.dashboard(Some(&session)).await?;
            let hidden_run = member.deployment_history(&query).await?;
            assert_eq!(counts(&hidden_run), (0, 0, 0));
            assert!(
                hidden_run.items.is_empty()
                    && hidden_run.missing
                    && !hidden_run.newer
                    && !hidden_run.older
            );
            query.prefix = Some("d".into());
            let by_id = member.deployment_history(&query).await?;
            assert_eq!(counts(&by_id), (10, 9, 1));
            assert!(!by_id.missing && by_id.newer);
            assert!(by_id.items.iter().all(|d| d.run_id.is_none()));
            drop(member);

            sqlx::query("DELETE FROM server_grants")
                .execute(store.pool())
                .await?;
            let denied = store
                .dashboard(Some(&session))
                .await?
                .deployment_history(&query)
                .await?;
            assert_eq!(counts(&denied), (0, 0, 0));
            assert!(denied.items.is_empty() && denied.missing && !denied.newer && !denied.older);
            Ok::<_, StoreError>(())
        })
        .await?;
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }
}
