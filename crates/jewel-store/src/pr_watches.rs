// SPDX-License-Identifier: GPL-3.0-or-later
//! One explicit ordinary PR watch. The cursor advances with the job graph;
//! removing a watch invalidates even a scan already reading Git.
use super::{
    audit_actor, schedules::audit, CheckSource, CreateJobInput, Store, StoreError, WorkflowSource,
};
use serde::Serialize;
use serde_json::json;
use sqlx::SqlitePool;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS pr_watches (
        id TEXT PRIMARY KEY, pr_id TEXT NOT NULL UNIQUE REFERENCES pull_requests(id),
        run_id TEXT NOT NULL REFERENCES runs(id), actor TEXT NOT NULL REFERENCES users(id),
        delegated_by TEXT REFERENCES users(id), path TEXT NOT NULL, digest TEXT NOT NULL,
        source_branch TEXT NOT NULL, target_branch TEXT NOT NULL,
        source_oid TEXT, target_oid TEXT, outcome TEXT, due INTEGER DEFAULT (unixepoch()),
        failures INTEGER NOT NULL DEFAULT 0, generation INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS pr_watch_due ON pr_watches(due,id) WHERE due IS NOT NULL;
        CREATE INDEX IF NOT EXISTS pr_watch_actor ON pr_watches(actor);
        CREATE VIEW IF NOT EXISTS eligible_pr_watches AS SELECT w.* FROM pr_watches w
        JOIN users u ON u.id=w.actor AND u.kind='human' JOIN forge_pulls p ON p.id=w.pr_id
        JOIN repositories repo ON repo.id=p.repository_id AND repo.default_branch=w.target_branch
        JOIN runs r ON r.id=w.run_id JOIN tasks t ON t.id=r.task_id AND t.repository_id=repo.id
        WHERE p.state='open' AND p.imported_at IS NULL AND p.source_branch NOT GLOB 'agent/*'
        AND p.source_branch=w.source_branch AND p.target_branch=w.target_branch
        AND ((w.delegated_by IS NULL AND u.is_superadmin) OR (w.delegated_by=w.actor AND NOT u.is_superadmin
        AND EXISTS(SELECT 1 FROM authorized_run_servers a WHERE a.user_id=w.actor AND a.run_id=w.run_id AND a.can_use)));
        CREATE TRIGGER IF NOT EXISTS close_pr_watch AFTER UPDATE OF state ON pull_requests WHEN NEW.state<>'open' BEGIN
            DELETE FROM pr_watches WHERE pr_id=NEW.id;
        END;
        CREATE TRIGGER IF NOT EXISTS remove_pr_watch_actor AFTER UPDATE OF is_superadmin,kind ON users
        WHEN NEW.is_superadmin<>OLD.is_superadmin OR NEW.kind<>OLD.kind BEGIN
            DELETE FROM pr_watches WHERE actor=NEW.id;
        END;
        CREATE TRIGGER IF NOT EXISTS removed_pr_watch AFTER DELETE ON pr_watches BEGIN
            INSERT INTO audit_log(event) VALUES(json_object('event','pr_watch.removed','id',OLD.id,
                'actor',OLD.actor,'pr_id',OLD.pr_id,'run_id',OLD.run_id,'path',OLD.path));
        END;").execute(pool).await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[schema(as = PullRequestWatch)]
pub struct Watch {
    pub id: String,
    pub pr_id: String,
    pub run_id: String,
    #[serde(skip)]
    pub actor: String,
    #[serde(skip)]
    pub delegated_by: Option<String>,
    pub path: String,
    pub digest: String,
    pub source_branch: String,
    pub target_branch: String,
    #[schema(required = true)]
    pub source_oid: Option<String>,
    #[schema(required = true)]
    pub target_oid: Option<String>,
    #[schema(required = true)]
    pub outcome: Option<String>,
    #[schema(required = true)]
    pub due: Option<i64>,
    pub failures: i64,
    #[serde(skip)]
    generation: i64,
}

pub enum Scan<'a> {
    Unchanged,
    Superseded,
    Unavailable,
    Changed,
    Limited,
    Filtered(&'a str, &'a str),
    Matched(&'a CheckSource, &'a [(&'a str, CreateJobInput<'a>)]),
}

impl Store {
    pub async fn watch_pr(
        &self,
        pr: &super::PullRequestRecord,
        run: &str,
        path: &str,
        digest: &str,
        session: &str,
        delegated: bool,
    ) -> Result<Watch, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let operator = Self::check_pr_reader(&mut tx, &pr.id, Some(session)).await?;
        if delegated != operator.member().is_some() {
            return Err(StoreError::Forbidden);
        }
        let actor = audit_actor();
        let id = uuid::Uuid::now_v7().to_string();
        if delegated {
            super::server_access::check_run_server(&mut tx, run, &actor, None, false).await?;
        }
        let inserted = sqlx::query("INSERT INTO pr_watches(id,pr_id,run_id,actor,delegated_by,path,digest,source_branch,target_branch)
            SELECT ?1,?2,r.id,?3,?4,?5,?6,?7,?8 FROM runs r JOIN pull_requests p ON p.id=?2 WHERE r.id=?9
            AND p.state='open' AND p.edit_revision=?10
            AND (SELECT count(*) FROM pr_watches WHERE actor=?3)<32 ON CONFLICT DO NOTHING")
            .bind(&id).bind(&pr.id).bind(&actor).bind(delegated.then_some(&actor)).bind(path).bind(digest)
            .bind(&pr.source_branch).bind(&pr.target_branch).bind(run).bind(pr.edit_revision).execute(&mut *tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::InvalidTransition(
                "watch exists or limit reached".into(),
            ));
        }
        let watch: Watch = sqlx::query_as("SELECT * FROM eligible_pr_watches WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::Forbidden)?;
        audit(
            &mut tx,
            json!({"event":"pr_watch.enabled","actor":actor,"watch":watch}),
        )
        .await?;
        tx.commit().await?;
        Ok(watch)
    }

    pub(super) async fn pr_watch_in(
        db: &mut sqlx::SqliteConnection,
        pr: &str,
    ) -> Result<Option<Watch>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT w.* FROM pr_watches w JOIN users u ON u.id=? AND u.kind='human'
            WHERE w.pr_id=? AND (u.is_superadmin OR u.id=w.actor)",
        )
        .bind(audit_actor())
        .bind(pr)
        .fetch_optional(db)
        .await?)
    }

    pub async fn pr_watch(&self, pr: &str, session: &str) -> Result<Option<Watch>, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::check_pr_reader(&mut tx, pr, Some(session)).await?;
        let watch = Self::pr_watch_in(&mut tx, pr).await?;
        tx.commit().await?;
        Ok(watch)
    }

    pub async fn stop_pr_watch(&self, pr: &str, id: &str, session: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::check_pr_reader(&mut tx, pr, Some(session)).await?;
        let actor = audit_actor();
        let result = sqlx::query("DELETE FROM pr_watches WHERE pr_id=? AND id=? AND EXISTS(
            SELECT 1 FROM users WHERE id=? AND kind='human' AND (is_superadmin OR id=pr_watches.actor))")
            .bind(pr).bind(id).bind(&actor).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::NotFound);
        }
        audit(
            &mut tx,
            json!({"event":"pr_watch.stopped","actor":actor,"id":id,"pr_id":pr}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn due_pr_watches(&self) -> Result<Vec<Watch>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT * FROM pr_watches WHERE due<=unixepoch() ORDER BY due,id LIMIT 8",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn finish_pr_scan(&self, watch: &Watch, scan: Scan<'_>) -> Result<(), StoreError> {
        if let Scan::Matched(_, jobs) = &scan {
            Self::validate_workflow(jobs, watch.delegated_by.as_deref())?;
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let active: Option<Watch> =
            sqlx::query_as("SELECT * FROM pr_watches WHERE id=? AND due<=unixepoch()")
                .bind(&watch.id)
                .fetch_optional(&mut *tx)
                .await?;
        if active.as_ref() != Some(watch) {
            return Ok(());
        }
        let valid: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM eligible_pr_watches WHERE id=?)")
                .bind(&watch.id)
                .fetch_one(&mut *tx)
                .await?;
        let mut delay = Some(15);
        let mut failures = 0;
        let mut pair = None;
        let mut record = true;
        let outcome = if !valid {
            delay = None;
            Some("ineligible")
        } else {
            match scan {
                Scan::Unchanged => {
                    record = false;
                    watch.outcome.as_deref()
                }
                Scan::Superseded => {
                    // A moving tip is not a failed Git read. Resample both
                    // heads without advancing or exhausting the retry budget.
                    delay = Some(1);
                    record = false;
                    watch.outcome.as_deref()
                }
                Scan::Unavailable if watch.failures < 5 => {
                    failures = watch.failures + 1;
                    delay = Some(1 << watch.failures);
                    record = false;
                    watch.outcome.as_deref()
                }
                Scan::Unavailable => {
                    delay = None;
                    Some("unavailable")
                }
                Scan::Changed => {
                    delay = None;
                    Some("changed")
                }
                Scan::Limited => {
                    delay = None;
                    Some("limit_exceeded")
                }
                Scan::Filtered(source, target) => {
                    pair = Some((source, target));
                    Some("filtered")
                }
                Scan::Matched(check, jobs) => {
                    let member = watch.delegated_by.as_deref();
                    let first = &jobs[0].1;
                    if first.run_id != watch.run_id
                        || first.workflow_name != watch.path
                        || first.trust_level != "presubmit"
                        || first.runner_server_id.is_some()
                        || check.pr_id != watch.pr_id
                        || check.path != watch.path
                        || check.merge.is_some()
                        || check.publication.is_some()
                    {
                        return Err(StoreError::Forbidden);
                    }
                    pair = Some((check.source_oid.as_str(), check.target_oid.as_str()));
                    if check.already_queued(&mut tx).await? {
                        Some("existing")
                    } else {
                        super::with_request_actor(
                            watch.actor.clone(),
                            Self::enqueue_workflow_in(
                                &mut tx,
                                jobs,
                                member,
                                Some(WorkflowSource::Check(check)),
                                None,
                            ),
                        )
                        .await?;
                        Some("queued")
                    }
                }
            }
        };
        sqlx::query("UPDATE pr_watches SET source_oid=coalesce(?,source_oid),target_oid=coalesce(?,target_oid),
            due=unixepoch()+?,failures=?,outcome=?,generation=generation+1 WHERE id=?")
            .bind(pair.map(|v|v.0)).bind(pair.map(|v|v.1)).bind(delay).bind(failures).bind(outcome).bind(&watch.id)
            .execute(&mut *tx).await?;
        if record {
            audit(&mut tx,json!({"event":"pr_watch.scan","actor":watch.actor,"id":watch.id,"pr_id":watch.pr_id,
                "run_id":watch.run_id,"path":watch.path,"source_oid":pair.map(|v|v.0),"target_oid":pair.map(|v|v.1),"outcome":outcome})).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
