// SPDX-License-Identifier: GPL-3.0-or-later
//! Inspect a managed release failure or open its first investigation Run.
use super::{RunOptions, Store, StoreError, TaskRecord};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqliteConnection;

#[derive(Debug, Deserialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowUpPin {
    pub run_id: String,
    pub server_id: String,
    pub revision: String,
    pub task_id: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeploymentFollowUp {
    pub deployment_id: String,
    pub run_id: String,
    pub server_id: String,
    pub revision: String,
    pub task_id: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub result: String,
    #[schema(required = true)]
    pub rollback_revision: Option<String>,
    #[schema(required = true)]
    pub investigation_run_id: Option<String>,
}

/// Historical identities to recheck after reading the two Git commits.
#[derive(Debug, PartialEq, Eq)]
pub struct RollbackComparison {
    pub deployment_id: String,
    pub run_id: String,
    pub server_id: String,
    pub revision: String,
    pub rollback_revision: String,
    pub previous_deployment_id: String,
    pub repository_id: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub task_id: String,
}

#[derive(sqlx::FromRow)]
struct Failure {
    #[sqlx(flatten)]
    target: FollowUpPin,
    state: String,
    last_step: Option<String>,
    rollback_revision: Option<String>,
    linked: bool,
}

// Match finish_release_in's object, including explicit null on first delivery.
// Keep the diagnostic text out of both the response and the creation audit.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    deployment_id: String,
    run_id: String,
    server_id: String,
    revision: String,
    #[serde(deserialize_with = "Option::deserialize")]
    rollback_revision: Option<String>,
    result: String,
    checkpoint_ref: String,
    #[serde(rename = "reason")]
    _reason: String,
}

fn stored_error(error: sqlx::Error) -> StoreError {
    match error {
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_) => StoreError::Conflict,
        other => StoreError::Database(other),
    }
}

async fn load(
    db: &mut SqliteConnection,
    id: &str,
    pin: Option<&FollowUpPin>,
) -> Result<(DeploymentFollowUp, TaskRecord), StoreError> {
    let failure: Failure = sqlx::query_as(
        "SELECT d.run_id,d.server_id,d.revision,d.state,d.rollback_revision,
                b.follow_up_task_id AS task_id,b.run_id IS d.run_id AND b.server_id IS d.server_id AS linked,
                (SELECT state FROM run_events WHERE run_id=d.run_id
                 AND state IN ('DeployFailed','VerifyFailed','RollingBack') ORDER BY sequence DESC LIMIT 1) AS last_step
         FROM deployments d JOIN run_releases b ON b.deployment_id=d.id
         WHERE d.id=? AND b.phase='finished' AND b.follow_up_task_id IS NOT NULL
           AND d.state IN ('failed','rolled_back') AND d.health='failed'",
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await
    .map_err(stored_error)?
    .ok_or(StoreError::NotFound)?;
    let target = failure.target;
    if !failure.linked
        || pin.is_some_and(|expected| expected != &target)
        || [
            id,
            &target.run_id,
            &target.server_id,
            &target.revision,
            &target.task_id,
        ]
        .iter()
        .any(|s| s.trim().is_empty())
        || failure
            .rollback_revision
            .as_ref()
            .is_some_and(|s| s.trim().is_empty())
    {
        return Err(StoreError::Conflict);
    }

    // Once a binding names a task, a missing or inconsistent link is a conflict.
    let source_state = if failure.state == "rolled_back" {
        "RolledBack"
    } else {
        "NeedsHuman"
    };
    let task: TaskRecord = sqlx::query_as(
        "SELECT t.*,p.owner AS repository_owner,p.name AS repository_name
         FROM runs r JOIN tasks original ON original.id=r.task_id
         JOIN tasks t ON t.repository_id=original.repository_id AND t.id<>original.id
         JOIN active_repositories p ON p.id=t.repository_id
         WHERE r.id=? AND t.id=? AND EXISTS(SELECT 1 FROM servers WHERE id=?)
           AND r.state=?
           AND t.title='Investigate failed deployment' AND t.mode='single' AND t.merge_policy='human_required'
           AND t.max_rework=original.max_rework AND t.max_rework BETWEEN 0 AND 20",
    )
    .bind(&target.run_id)
    .bind(&target.task_id)
    .bind(&target.server_id)
    .bind(source_state)
    .fetch_optional(&mut *db)
    .await
    .map_err(stored_error)?
    .ok_or(StoreError::Conflict)?;
    if task.repository_id.trim().is_empty()
        || task.repository_owner.trim().is_empty()
        || task.repository_name.trim().is_empty()
        || !task.description.trim_start().starts_with('{')
    {
        return Err(StoreError::Conflict);
    }
    let description: Description =
        serde_json::from_str(&task.description).map_err(|_| StoreError::Conflict)?;
    // Both kinds of failure end in NeedsHuman. If the transition history is
    // available, its last failure/rollback step distinguishes the two.
    let consistent = match (failure.state.as_str(), description.result.as_str()) {
        ("failed", "Failed") => matches!(failure.last_step.as_deref(), None | Some("DeployFailed")),
        ("failed", "RollbackFailed") | ("rolled_back", "RolledBack") => {
            matches!(failure.last_step.as_deref(), None | Some("RollingBack"))
        }
        _ => false,
    };
    if description.deployment_id != id
        || description.run_id != target.run_id
        || description.server_id != target.server_id
        || description.revision != target.revision
        || description.rollback_revision != failure.rollback_revision
        || description.checkpoint_ref != format!("refs/jewel/runs/{}", target.run_id)
        || !consistent
    {
        return Err(StoreError::Conflict);
    }

    // Never filter out a damaged first Run: doing so could create a duplicate.
    let first = sqlx::query_as::<_, (String, bool)>(
        "SELECT id,state IN (SELECT name FROM run_state_names) AND datetime(created_at) IS NOT NULL FROM runs
         WHERE task_id=? ORDER BY created_at,id LIMIT 1",
    )
    .bind(&target.task_id)
    .fetch_optional(db)
    .await
    .map_err(stored_error)?;
    let investigation_run_id = match first {
        Some((id, true)) if !id.trim().is_empty() => Some(id),
        Some(_) => return Err(StoreError::Conflict),
        None => None,
    };
    let follow_up = DeploymentFollowUp {
        deployment_id: id.into(),
        run_id: target.run_id,
        server_id: target.server_id,
        revision: target.revision,
        task_id: target.task_id,
        repository_owner: task.repository_owner.clone(),
        repository_name: task.repository_name.clone(),
        result: description.result,
        rollback_revision: failure.rollback_revision,
        investigation_run_id,
    };
    Ok((follow_up, task))
}

fn commit_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|b| b != b'0')
}

impl Store {
    pub async fn rollback_comparison(
        &self,
        id: &str,
        session: &str,
    ) -> Result<RollbackComparison, StoreError> {
        let mut tx = self.pool.begin().await?;
        super::admin_session(&mut tx, session).await?;
        let (failure, task) = load(&mut tx, id, None).await?;
        if failure.result != "RolledBack" {
            return Err(StoreError::NotFound);
        }
        let rollback_revision = failure.rollback_revision.ok_or(StoreError::Conflict)?;
        if !commit_oid(&failure.revision)
            || !commit_oid(&rollback_revision)
            || failure.revision.len() != rollback_revision.len()
            || failure.revision == rollback_revision
        {
            return Err(StoreError::Conflict);
        }

        // claim_deployment pins the highest deployment rowid already successful
        // at claim time. Approval can delay execution, so compare the events
        // inserted by claim and finish, falling back to terminal timestamps and
        // insertion order for legacy rows. Validate the winner *after* ranking:
        // a damaged or mismatched release must not expose an older match.
        let (previous_deployment_id, valid): (String, bool) = sqlx::query_as(
            "SELECT d.id, d.revision=?2 AND d.health='healthy' AND r.state='Succeeded'
                    AND b.phase='finished' AND b.run_id=d.run_id AND b.server_id=d.server_id
                    AND b.follow_up_task_id IS NULL AND trim(d.run_id)<>''
                    AND NOT EXISTS(SELECT 1 FROM manual_deployment_claims WHERE deployment_id IN (d.id,f.id))
             FROM deployments f JOIN deployments d ON d.server_id=f.server_id
             JOIN run_releases b ON b.deployment_id=d.id
             JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id
             WHERE f.id=?1 AND d.state='succeeded' AND t.repository_id=?3
               AND coalesce(
                   (SELECT min(rowid) FROM run_events WHERE run_id=d.run_id AND state='Succeeded') <
                   (SELECT min(rowid) FROM run_events WHERE run_id=f.run_id AND state IN
                       ('Deploying','Verifying','DeployFailed','VerifyFailed','RollingBack','RolledBack')),
                   (julianday(d.updated_at),d.rowid) < (julianday(f.updated_at),f.rowid))
             ORDER BY d.rowid DESC LIMIT 1",
        )
        .bind(id)
        .bind(&rollback_revision)
        .bind(&task.repository_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(stored_error)?
        .ok_or(StoreError::Conflict)?;
        if !valid || previous_deployment_id.trim().is_empty() {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(RollbackComparison {
            deployment_id: failure.deployment_id,
            run_id: failure.run_id,
            server_id: failure.server_id,
            revision: failure.revision,
            rollback_revision,
            previous_deployment_id,
            repository_id: task.repository_id,
            repository_owner: failure.repository_owner,
            repository_name: failure.repository_name,
            task_id: failure.task_id,
        })
    }

    pub async fn deployment_follow_up(
        &self,
        id: &str,
        session: &str,
        pin: Option<&FollowUpPin>,
    ) -> Result<DeploymentFollowUp, StoreError> {
        let mut tx = if pin.is_some() {
            self.pool.begin_with("BEGIN IMMEDIATE").await?
        } else {
            self.pool.begin().await?
        };
        let actor = super::admin_session(&mut tx, session).await?;
        let (mut follow_up, task) = load(&mut tx, id, pin).await?;
        if pin.is_some() && follow_up.investigation_run_id.is_none() {
            let run_id = uuid::Uuid::now_v7().to_string();
            Self::insert_run(&mut tx, &run_id, &task, &RunOptions::default(), None).await?;
            let event = json!({
                "event": "release.investigation_created", "actor": actor,
                "deployment_id": id, "run_id": follow_up.run_id,
                "task_id": task.id, "investigation_run_id": run_id,
            });
            sqlx::query("INSERT INTO audit_log(event) VALUES(?) RETURNING id")
                .bind(event.to_string())
                .fetch_one(&mut *tx)
                .await?;
            follow_up.investigation_run_id = Some(run_id);
        }
        tx.commit().await?;
        Ok(follow_up)
    }
}

#[cfg(test)]
mod rollback_comparison;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{with_request_actor, ReleaseOutcome};
    use std::path::PathBuf;

    pub(super) async fn setup() -> Result<(Store, PathBuf), StoreError> {
        let path =
            std::env::temp_dir().join(format!("jewel-follow-up-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql(
            "INSERT INTO users(id,username,display_name,is_superadmin) VALUES('admin','admin','Admin',1);
             INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('admin','test',0);
             INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES
                ('repo','team','app','main','private'),('other','team','other','main','private');
             INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                VALUES('source','repo','Publish','','group','auto',2);
             INSERT INTO servers(id,name,host,port,user,role,region) VALUES('s','node','localhost',22,'user','deploy','local');",
        )
        .execute(store.pool())
        .await?;
        Ok((store, path))
    }

    pub(super) async fn fixture(
        outcome: ReleaseOutcome,
    ) -> Result<(Store, PathBuf, String, FollowUpPin), StoreError> {
        let (store, path) = setup().await?;
        sqlx::raw_sql(
            "INSERT INTO runs(id,task_id,state) VALUES('run','source','Deploying');
             INSERT INTO deployments(id,run_id,server_id,revision,state,health)
                VALUES('d','run','s','new','deploying','pending');
             INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase)
                VALUES('run','s','d','digest','executing');",
        )
        .execute(store.pool())
        .await?;
        if outcome != ReleaseOutcome::Failed {
            sqlx::query("UPDATE deployments SET rollback_revision='old'")
                .execute(store.pool())
                .await?;
        }
        store
            .finish_release("d", outcome, "private diagnostic")
            .await?;
        let session = store.issue_password_session("admin", "test").await?;
        let pin = FollowUpPin {
            run_id: "run".into(),
            server_id: "s".into(),
            revision: "new".into(),
            task_id: store.release("run").await?.follow_up_task_id.unwrap(),
        };
        Ok((store, path, session, pin))
    }

    async fn request(
        store: &Store,
        session: &str,
        pin: Option<&FollowUpPin>,
    ) -> Result<DeploymentFollowUp, StoreError> {
        with_request_actor(
            "admin".into(),
            store.deployment_follow_up("d", session, pin),
        )
        .await
    }

    #[tokio::test]
    async fn concurrent_creation_is_atomic_and_replays_only_the_first_run() -> Result<(), StoreError>
    {
        let (store, path, session, pin) = fixture(ReleaseOutcome::Failed).await?;
        let before = request(&store, &session, None).await?;
        assert_eq!(
            json!(before),
            json!({
                "deployment_id":"d", "run_id":"run", "server_id":"s", "revision":"new",
                "task_id":pin.task_id, "repository_owner":"team", "repository_name":"app",
                "result":"Failed", "rollback_revision":null, "investigation_run_id":null
            })
        );
        let open = || request(&store, &session, Some(&pin));
        sqlx::query("UPDATE tasks SET description=json_remove(description,'$.rollback_revision') WHERE id=?")
            .bind(&pin.task_id).execute(store.pool()).await?;
        assert!(matches!(open().await, Err(StoreError::Conflict)));
        sqlx::query("UPDATE tasks SET description=json_set(description,'$.rollback_revision',NULL) WHERE id=?")
            .bind(&pin.task_id).execute(store.pool()).await?;
        sqlx::query("CREATE TRIGGER reject_audit BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='release.investigation_created' BEGIN SELECT RAISE(IGNORE); END")
            .execute(store.pool()).await?;
        assert!(matches!(open().await, Err(StoreError::Database(_))));
        assert!(request(&store, &session, None)
            .await?
            .investigation_run_id
            .is_none());
        sqlx::query("DROP TRIGGER reject_audit")
            .execute(store.pool())
            .await?;

        let (one, two) = tokio::join!(open(), open());
        let id = one?.investigation_run_id.unwrap();
        assert_eq!(two?.investigation_run_id.as_ref(), Some(&id));
        assert_eq!(
            request(&store, &session, None)
                .await?
                .investigation_run_id
                .as_ref(),
            Some(&id)
        );
        assert_eq!(store.run(&id).await?.state, "Created");
        assert_eq!(store.run_events(&id).await?.len(), 1);
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT (SELECT count(*) FROM runs WHERE task_id=?1)=1
             AND EXISTS(SELECT 1 FROM run_creators WHERE run_id=?2 AND user_id='admin')
             AND NOT EXISTS(SELECT 1 FROM agent_dispatch)
             AND (SELECT count(*) FROM audit_log WHERE event->>'$.event'='run.created')=1",
            )
            .bind(&pin.task_id)
            .bind(&id)
            .fetch_one(store.pool())
            .await?
        );
        let events: Vec<String> = sqlx::query_scalar(
            "SELECT event FROM audit_log WHERE event->>'$.event'='release.investigation_created'",
        )
        .fetch_all(store.pool())
        .await?;
        assert_eq!(events.len(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&events[0]).unwrap(),
            json!({
                "event":"release.investigation_created", "actor":"admin", "deployment_id":"d",
                "run_id":"run", "task_id":pin.task_id, "investigation_run_id":id
            })
        );
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn reuse_is_ordered_and_requires_the_live_session_and_exact_pin() -> Result<(), StoreError>
    {
        let (store, path, session, pin) = fixture(ReleaseOutcome::RolledBack).await?;
        sqlx::query("INSERT INTO runs(id,task_id,state,created_at) VALUES
            ('z',?1,'Created','2025-01-01'),('b',?1,'Cancelled','2025-01-01'),('a',?1,'Created','2025-02-01')")
            .bind(&pin.task_id).execute(store.pool()).await?;
        for expected in [None, Some(&pin)] {
            let item = request(&store, &session, expected).await?;
            assert_eq!(item.investigation_run_id.as_deref(), Some("b"));
            assert_eq!(item.rollback_revision.as_deref(), Some("old"));
            assert_eq!(item.result, "RolledBack");
        }
        assert!(!sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM audit_log WHERE event->>'$.event'='release.investigation_created')",
        ).fetch_one(store.pool()).await?);
        for field in ["run_id", "server_id", "revision", "task_id", "extra"] {
            let mut value =
                json!({"run_id":"run","server_id":"s","revision":"new","task_id":pin.task_id});
            value[field] = json!("wrong");
            let stale = serde_json::from_value::<FollowUpPin>(value);
            if field == "extra" {
                assert!(stale.is_err());
            } else {
                assert!(matches!(
                    request(&store, &session, Some(&stale.unwrap())).await,
                    Err(StoreError::Conflict)
                ));
            }
        }
        sqlx::query("UPDATE runs SET state=CAST('Created' AS BLOB) WHERE id='b'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            request(&store, &session, Some(&pin)).await,
            Err(StoreError::Conflict)
        ));
        store.revoke_session(&session).await?;
        for expected in [None, Some(&pin)] {
            assert!(matches!(
                request(&store, &session, expected).await,
                Err(StoreError::Forbidden)
            ));
        }
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn damaged_or_inapplicable_release_never_creates_a_run() -> Result<(), StoreError> {
        let (store, path, session, pin) = fixture(ReleaseOutcome::RollbackFailed).await?;
        assert_eq!(
            request(&store, &session, None).await?.result,
            "RollbackFailed"
        );
        let description = store.task(&pin.task_id).await?.description;
        for field in [
            "deployment_id",
            "run_id",
            "server_id",
            "revision",
            "rollback_revision",
            "checkpoint_ref",
            "result",
        ] {
            let mut forged: serde_json::Value = serde_json::from_str(&description).unwrap();
            forged[field] = json!("Failed");
            sqlx::query("UPDATE tasks SET description=? WHERE id=?")
                .bind(forged.to_string())
                .bind(&pin.task_id)
                .execute(store.pool())
                .await?;
            assert!(
                matches!(
                    request(&store, &session, Some(&pin)).await,
                    Err(StoreError::Conflict)
                ),
                "{field}"
            );
        }
        sqlx::query("UPDATE tasks SET description=? WHERE id=?")
            .bind(&description)
            .bind(&pin.task_id)
            .execute(store.pool())
            .await?;
        for sql in [
            "INSERT INTO servers(id,name,host,port,user,role,region) VALUES('alt','alt','localhost',22,'user','deploy','local');
             UPDATE run_releases SET server_id='alt'",
            "UPDATE run_releases SET server_id='s'; UPDATE runs SET state='Succeeded' WHERE id='run'",
            "UPDATE runs SET state='NeedsHuman' WHERE id='run'; UPDATE tasks SET repository_id='other' WHERE id='source'",
            "UPDATE tasks SET repository_id='repo' WHERE id='source'; UPDATE tasks SET mode='group' WHERE id<>'source'",
            "UPDATE tasks SET mode='single',merge_policy='auto' WHERE id<>'source'",
            "UPDATE tasks SET merge_policy='human_required',description='{' WHERE id<>'source'",
        ] {
            sqlx::raw_sql(sql).execute(store.pool()).await?;
            assert!(matches!(request(&store, &session, Some(&pin)).await, Err(StoreError::Conflict)));
        }
        for sql in [
            "UPDATE deployments SET health='pending'",
            "UPDATE deployments SET health='failed'; UPDATE run_releases SET phase='inspection'",
            "UPDATE run_releases SET phase='finished',follow_up_task_id=NULL",
            "DELETE FROM run_releases",
        ] {
            sqlx::raw_sql(sql).execute(store.pool()).await?;
            assert!(matches!(
                request(&store, &session, Some(&pin)).await,
                Err(StoreError::NotFound)
            ));
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM runs")
                .fetch_one(store.pool())
                .await?,
            1
        );
        store.pool().close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }
}
