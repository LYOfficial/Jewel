// SPDX-License-Identifier: GPL-3.0-or-later
//! An administrator pins the required presubmit outside the proposed tree.
//! Only a successful, platform-created job for the current review admits a merge.
use super::{Store, StoreError};
use serde::Serialize;
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS merge_pool(
        run_id TEXT PRIMARY KEY REFERENCES runs(id), command TEXT NOT NULL, held INTEGER NOT NULL DEFAULT 0,
        review_id TEXT REFERENCES agent_reviews(id), job_id TEXT UNIQUE REFERENCES jobs(id), tree_oid TEXT,
        queued_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(pool).await?;
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS merge_candidates AS
        SELECT q.run_id,q.command,q.held,q.queued_at,p.repository_id,p.id pr_id,p.target_branch,
            v.id review_id,v.source_oid,v.target_oid,j.id job_id,j.state job_state,q.tree_oid
        FROM merge_pool q JOIN runs r ON r.id=q.run_id JOIN agent_dispatch a ON a.run_id=r.id
        JOIN pull_requests p ON p.id=a.pr_id JOIN agent_reviews v ON v.pr_id=p.id AND v.run_id=r.id
        LEFT JOIN jobs j ON j.id=q.job_id AND q.review_id=v.id
        WHERE r.state='Reviewing' AND p.state='open' AND v.phase='approve'
        AND v.rowid=(SELECT max(rowid) FROM agent_reviews WHERE run_id=r.id)",
    )
    .execute(pool)
    .await?;
    // Park a successful check while human signatures are pending. Retesting
    // produces a new job ID, so it never inherits another check's wait.
    sqlx::query("CREATE TABLE IF NOT EXISTS merge_signature_wait (
        pr_id TEXT PRIMARY KEY REFERENCES pull_requests(id), job_id TEXT NOT NULL REFERENCES jobs(id))").execute(pool).await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS wake_on_signature AFTER INSERT ON review_revisions BEGIN
        DELETE FROM merge_signature_wait WHERE pr_id=(SELECT pull_request_id FROM reviews WHERE id=NEW.review_id AND decision!='comment'); END").execute(pool).await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS wake_on_base_change AFTER UPDATE OF state ON pull_requests WHEN NEW.state='merged' BEGIN
        DELETE FROM merge_signature_wait WHERE pr_id IN (SELECT id FROM pull_requests WHERE repository_id=NEW.repository_id AND target_branch=NEW.target_branch); END").execute(pool).await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS retire_signature_wait AFTER UPDATE OF job_id ON merge_pool WHEN OLD.job_id IS NOT NEW.job_id BEGIN
        DELETE FROM merge_signature_wait WHERE job_id=OLD.job_id; END").execute(pool).await?;
    sqlx::query("DROP VIEW IF EXISTS merge_queue")
        .execute(pool)
        .await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS retire_presubmit AFTER UPDATE OF state ON runs
        WHEN OLD.state='Reviewing' AND NEW.state!='Reviewing' BEGIN
        UPDATE jobs SET state='cancelled',finished_at=CURRENT_TIMESTAMP WHERE id=(SELECT job_id FROM merge_pool WHERE run_id=NEW.id) AND state IN ('queued','running');
        UPDATE merge_pool SET job_id=NULL,review_id=NULL,tree_oid=NULL WHERE run_id=NEW.id AND NEW.state IN ('Rework','Paused'); END").execute(pool).await?;
    Ok(())
}

// Replace the legacy queue atomically with the team policy migration. The
// initial pool migration runs before path_team_approvers exists on a new DB.
pub(super) async fn migrate_team_queue(tx: &mut Transaction<'_, Sqlite>) -> Result<(), StoreError> {
    sqlx::raw_sql(include_str!("merge_pool.sql"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow, Serialize, utoipa::ToSchema)]
#[schema(as = MergeCandidate)]
pub struct Candidate {
    pub run_id: String,
    pub pr_id: String,
    pub review_id: String,
    pub source_oid: String,
    pub target_oid: String,
    #[schema(required = true)]
    pub job_id: Option<String>,
    #[schema(required = true)]
    pub job_state: Option<String>,
    #[schema(required = true)]
    pub tree_oid: Option<String>,
    pub held: bool,
    pub awaiting_signatures: bool,
    #[schema(required = true)]
    pub position: Option<i64>,
    #[serde(skip)]
    command: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct AutoMergeConfig {
    pub command: Vec<String>,
    pub held: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct MergePoolStatus {
    pub pr_id: String,
    #[schema(required = true)]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[schema(required = true)]
    pub candidate: Option<Candidate>,
}

impl Store {
    pub async fn confirm_auto_merge(
        &self,
        run: &str,
        session: &str,
        command: &[String],
        held: bool,
    ) -> Result<AutoMergeConfig, StoreError> {
        if command.is_empty()
            || command.len() > 64
            || command[0].trim().is_empty()
            || command[0].starts_with("__jewel_")
            || command.iter().any(|s| s.contains('\0') || s.len() > 4096)
        {
            return Err(StoreError::InvalidValue(
                "required presubmit command".into(),
            ));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let result = sqlx::query(
            "INSERT OR IGNORE INTO merge_pool(run_id,command,held)
            SELECT r.id,?,? FROM runs r JOIN tasks t ON t.id=r.task_id
            JOIN run_models c ON c.run_id=r.id AND c.role='coder'
            JOIN run_models v ON v.run_id=r.id AND v.role='reviewer' AND v.model_id!=c.model_id
            WHERE r.id=? AND r.state='Created' AND t.mode IN ('single','group') AND t.merge_policy='auto'",
        )
        .bind(json!(command).to_string())
        .bind(held)
        .bind(run)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidTransition(
                "expected a new auto Run with distinct pinned profiles".into(),
            ));
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(
                json!({"event":"merge.confirmed","run_id":run,"actor":actor,"held":held})
                    .to_string(),
            )
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(AutoMergeConfig {
            command: command.to_vec(),
            held,
        })
    }

    pub async fn merge_candidates(&self) -> Result<Vec<Candidate>, StoreError> {
        Ok(sqlx::query_as("SELECT c.*,q.position,0 awaiting_signatures FROM merge_candidates c JOIN merge_ready_queue_v2 q USING(run_id) WHERE q.position=1
            AND NOT EXISTS(SELECT 1 FROM merge_intents m WHERE m.repository_id=c.repository_id AND m.target_branch=c.target_branch) ORDER BY queued_at,run_id")
            .fetch_all(&self.pool).await?)
    }

    async fn candidate_in(
        tx: &mut Transaction<'_, Sqlite>,
        pr: &str,
    ) -> Result<Option<Candidate>, StoreError> {
        Ok(sqlx::query_as("SELECT c.*,q.position,EXISTS(SELECT 1 FROM merge_signature_wait w WHERE w.pr_id=c.pr_id AND w.job_id=c.job_id) awaiting_signatures FROM merge_candidates c LEFT JOIN merge_ready_queue_v2 q USING(run_id) WHERE pr_id=?")
            .bind(pr)
            .fetch_optional(&mut **tx).await?)
    }

    #[cfg(test)]
    pub(super) async fn merge_candidate(&self, pr: &str) -> Result<Candidate, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::candidate_in(&mut tx, pr)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn auto_merge_configuration(
        &self,
        run: &str,
        session: &str,
    ) -> Result<Option<AutoMergeConfig>, StoreError> {
        let mut tx = self.pool.begin().await?;
        super::admin_session(&mut tx, session).await?;
        sqlx::query("SELECT 1 FROM runs WHERE id=?")
            .bind(run)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        let row: Option<(String, bool)> =
            sqlx::query_as("SELECT command,held FROM merge_pool WHERE run_id=?")
                .bind(run)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        row.map(|(command, held)| {
            let args: Vec<String> = serde_json::from_str(&command)
                .map_err(|_| StoreError::InvalidValue("presubmit".into()))?;
            Ok(AutoMergeConfig {
                command: args,
                held,
            })
        })
        .transpose()
    }

    pub async fn merge_pool_status(
        &self,
        pr: &str,
        session: Option<&str>,
    ) -> Result<MergePoolStatus, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::check_pr_reader(&mut tx, pr, session).await?;
        let binding: Option<(String, bool, String)> = sqlx::query_as("SELECT q.run_id,q.held,r.state FROM merge_pool q JOIN runs r ON r.id=q.run_id JOIN agent_dispatch a ON a.run_id=q.run_id WHERE a.pr_id=?")
            .bind(pr).fetch_optional(&mut *tx).await?;
        let (run_id, held, state, candidate) = match binding {
            Some((run, held, state)) => {
                super::parse_run_state(&state)?;
                (
                    Some(run),
                    Some(held),
                    Some(state),
                    Self::candidate_in(&mut tx, pr).await?,
                )
            }
            None => (None, None, None, None),
        };
        tx.commit().await?;
        Ok(MergePoolStatus {
            pr_id: pr.into(),
            run_id,
            held,
            state,
            candidate,
        })
    }

    pub async fn schedule_presubmit(&self, c: &Candidate, tree: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let id = uuid::Uuid::now_v7().to_string();
        let check: Vec<String> = serde_json::from_str(&c.command)
            .map_err(|_| StoreError::InvalidValue("presubmit".into()))?;
        let commands = json!([
            [
                "__jewel_checkout__",
                format!("agent/{}", c.run_id),
                "",
                "merge"
            ],
            [
                "sh",
                "-ec",
                r#"test "$(git rev-parse HEAD)" = "$1"
git checkout --detach "$2"
git -c user.name=Jewel -c user.email=jewel@localhost merge --no-commit --no-ff "$1"
test "$(git write-tree)" = "$3""#,
                "jewel-presubmit",
                c.source_oid,
                c.target_oid,
                tree
            ],
            check
        ]);
        let result=sqlx::query("INSERT INTO jobs(id,run_id,workflow_name,job_key,commands,trust_level,auto_assign,max_attempts,workflow_deadline,delegated_by)
             SELECT ?,run_id,'Jewel required',?,?,'presubmit',1,1,unixepoch()+?,(SELECT delegated_by FROM agent_dispatch a WHERE a.run_id=merge_candidates.run_id) FROM merge_candidates JOIN merge_ready_queue_v2 USING(run_id) WHERE position=1 AND run_id=? AND review_id=? AND source_oid=? AND target_oid=? AND held=0 AND job_id IS NULL AND command=?")
            .bind(&id).bind(format!("required-{id}")).bind(commands.to_string()).bind(jewel_core::MAX_WORKFLOW_MINUTES*60).bind(&c.run_id).bind(&c.review_id).bind(&c.source_oid).bind(&c.target_oid).bind(&c.command).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("UPDATE merge_pool SET review_id=?,job_id=?,tree_oid=? WHERE run_id=?")
            .bind(&c.review_id)
            .bind(&id)
            .bind(tree)
            .bind(&c.run_id)
            .execute(&mut *tx)
            .await?;
        let event = json!({"kind":"merge.testing","run_id":c.run_id,"source_oid":c.source_oid,"target_oid":c.target_oid,"job_id":id,"tree_oid":tree});
        sqlx::query("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,coalesce(max(sequence),-1)+1,'Reviewing',? FROM run_events WHERE run_id=?").bind(&c.run_id).bind(event.to_string()).bind(&c.run_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn pool_command(
        tx: &mut Transaction<'_, Sqlite>,
        pr: &str,
        actor: &str,
        command: &str,
    ) -> Result<(), StoreError> {
        let run:Option<String>=sqlx::query_scalar("SELECT q.run_id FROM merge_pool q JOIN agent_dispatch a ON a.run_id=q.run_id WHERE a.pr_id=?").bind(pr).fetch_optional(&mut **tx).await?;
        let Some(run) = run else { return Ok(()) };
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND kind='human' AND is_superadmin=1)",
        )
        .bind(actor)
        .fetch_one(&mut **tx)
        .await?
        {
            return Err(StoreError::InvalidTransition(
                "administrator required".into(),
            ));
        }
        if command == "/retest" {
            Self::reset_test(tx, &run).await?;
        } else {
            sqlx::query("UPDATE merge_pool SET held=? WHERE run_id=?")
                .bind(command == "/hold")
                .bind(&run)
                .execute(&mut **tx)
                .await?;
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(
                json!({"event":"merge.command","run_id":run,"actor":actor,"command":command})
                    .to_string(),
            )
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn reset_test(tx: &mut Transaction<'_, Sqlite>, run: &str) -> Result<(), StoreError> {
        sqlx::query("UPDATE jobs SET state='cancelled',finished_at=CURRENT_TIMESTAMP WHERE id=(SELECT job_id FROM merge_pool WHERE run_id=?) AND state IN ('queued','running')").bind(run).execute(&mut **tx).await?;
        sqlx::query(
            "UPDATE merge_pool SET job_id=NULL,review_id=NULL,tree_oid=NULL WHERE run_id=?",
        )
        .bind(run)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub async fn refresh_candidate(&self, c: &Candidate, target: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::current_candidate(&mut tx, c).await? || target == c.target_oid {
            return Err(StoreError::Conflict);
        }
        let run = Self::pr_run(&mut tx, &c.pr_id)
            .await?
            .ok_or(StoreError::Conflict)?;
        Self::reset_test(&mut tx, &run.id).await?;
        Self::review_ready(&mut tx, &run, &c.pr_id, &c.source_oid, target).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn current_candidate(
        tx: &mut Transaction<'_, Sqlite>,
        c: &Candidate,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_candidates WHERE run_id=? AND pr_id=? AND review_id=? AND held=0 AND job_id IS ? AND pr_id NOT IN (SELECT pr_id FROM merge_intents))").bind(&c.run_id).bind(&c.pr_id).bind(&c.review_id).bind(&c.job_id).fetch_one(&mut **tx).await?)
    }

    pub async fn block_candidate(
        &self,
        c: &Candidate,
        conflict: Option<Vec<String>>,
    ) -> Result<(), StoreError> {
        use jewel_core::RunState;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::current_candidate(&mut tx, c).await? {
            return Err(StoreError::Conflict);
        }
        if let Some(paths) = conflict {
            let reason = json!({"kind":"merge_conflict","pull_request_id":c.pr_id,"source_oid":c.source_oid,"target_oid":c.target_oid,"paths":paths});
            Self::transition_in(
                &mut tx,
                &c.run_id,
                RunState::MergeConflict,
                &reason.to_string(),
            )
            .await?;
        }
        Self::transition_in(
            &mut tx,
            &c.run_id,
            RunState::NeedsHuman,
            "automatic merge blocked; inspect the proposed change",
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn check_auto(
        tx: &mut Transaction<'_, Sqlite>,
        pr: &str,
        source: &str,
        target: &str,
        tree: Option<&str>,
    ) -> Result<bool, StoreError> {
        let managed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_pool q JOIN agent_dispatch a ON q.run_id=a.run_id WHERE a.pr_id=?)").bind(pr).fetch_one(&mut **tx).await?;
        if !managed && tree.is_none() {
            return Ok(false);
        }
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_candidates JOIN merge_ready_queue_v2 USING(run_id) WHERE position=1 AND pr_id=? AND source_oid=? AND target_oid=? AND tree_oid=? AND held=0 AND job_state='succeeded')")
            .bind(pr).bind(source).bind(target).bind(tree).fetch_one(&mut **tx).await?;
        if !valid {
            return Err(StoreError::InvalidTransition(
                "merge pool requires a successful current presubmit".into(),
            ));
        }
        Ok(true)
    }
}

#[cfg(test)]
#[tokio::test]
async fn rollback_skips_team_repos_and_upgrade_repairs_legacy_waits() -> Result<(), StoreError> {
    let path = std::env::temp_dir().join(format!("merge-queue-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&path).await?;
    crate::tests::trigger_admin(&store).await?;
    sqlx::raw_sql(
        "INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('r','acme','code','main','private');
         INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework) VALUES('t','r','Task','','single','auto',1);
         INSERT INTO runs(id,task_id,state) VALUES('run','t','Reviewing');
         INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch) VALUES('pr','r','Title','','topic','main');
         INSERT INTO agent_dispatch(run_id,phase,pr_id) VALUES('run','published','pr');
         INSERT INTO model_profiles(id,name,base_url,model,protocol,scope,harness,adaptation_status)
             VALUES('m','model','http://localhost','model','openai_compatible','instance','minimal@1','unadapted');
         INSERT INTO agent_reviews(id,run_id,pr_id,model_id,source_oid,checkpoint,target_oid,phase)
             VALUES('review','run','pr','m','src','snapshot','base','approve');
         INSERT INTO merge_pool(run_id,command) VALUES('run','[\"true\"]');
         INSERT INTO path_policies VALUES('r',1);",
    )
    .execute(store.pool())
    .await?;
    let legacy = || {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM merge_ready_queue WHERE run_id='run' AND position=1)",
        )
    };
    assert!(legacy().fetch_one(store.pool()).await?);
    // A pinned rule still applies when the named team no longer exists.
    sqlx::query("INSERT INTO path_team_approvers VALUES('r','src/','dev','acme/dev')")
        .execute(store.pool())
        .await?;
    assert!(!legacy().fetch_one(store.pool()).await?);
    let candidate = store.merge_candidate("pr").await?;
    assert_eq!(candidate.position, Some(1));
    store.schedule_presubmit(&candidate, "tree").await?;
    sqlx::query("UPDATE jobs SET state='succeeded' WHERE run_id='run'")
        .execute(store.pool())
        .await?;
    let job = store.merge_candidates().await?[0].job_id.clone().unwrap();
    assert!(!legacy().fetch_one(store.pool()).await?);

    // Upgrade an unguarded queue with a personal-only wait, then replay T1 startup.
    let t1 = "CREATE VIEW IF NOT EXISTS merge_ready_queue AS SELECT run_id,
        row_number() OVER (PARTITION BY repository_id,target_branch ORDER BY queued_at,run_id) position
        FROM merge_candidates c WHERE held=0 AND coalesce(job_state,'') NOT IN ('failed','cancelled')
        AND NOT EXISTS (SELECT 1 FROM merge_signature_wait w WHERE w.pr_id=c.pr_id AND w.job_id=c.job_id);
        DROP VIEW IF EXISTS merge_queue;";
    sqlx::raw_sql("DROP VIEW merge_ready_queue; DROP VIEW merge_ready_queue_v2;")
        .execute(store.pool())
        .await?;
    sqlx::raw_sql(t1).execute(store.pool()).await?;
    assert!(legacy().fetch_one(store.pool()).await?);
    sqlx::query("INSERT INTO merge_signature_wait VALUES('pr',?)")
        .bind(&job)
        .execute(store.pool())
        .await?;
    store.pool.close().await;
    let store = Store::connect(&path).await?;
    sqlx::raw_sql(t1).execute(store.pool()).await?;
    assert!(!legacy().fetch_one(store.pool()).await?);
    let ready = store.merge_candidates().await?;
    assert_eq!(ready[0].job_id.as_ref(), Some(&job));
    let evidence = crate::MergePaths {
        paths: vec!["src/main.rs".into()],
        target_rules: "src/ @admin".into(),
        ..crate::empty_paths()
    };
    assert!(matches!(
        store
            .merge_checked("pr", "src", "base", Some("tree"), &evidence, || panic!(
                "missing signatures"
            ))
            .await,
        Err(StoreError::PathApprovalRequired)
    ));
    let mixed = "SELECT item FROM notification_teams JOIN notification_signers USING(item)
        WHERE team_id='dev' AND user_id='admin'";
    let item: String = sqlx::query_scalar(mixed).fetch_one(store.pool()).await?;
    store.pool.close().await;
    let store = Store::connect(&path).await?;
    assert!(store.merge_candidate("pr").await?.awaiting_signatures);
    let current: String = sqlx::query_scalar(mixed).fetch_one(store.pool()).await?;
    assert_eq!(current, item);
    sqlx::raw_sql("DELETE FROM merge_signature_wait; DELETE FROM path_team_approvers;")
        .execute(store.pool())
        .await?;
    assert!(legacy().fetch_one(store.pool()).await?);
    store.pool.close().await;
    crate::remove_fixture_files(path);
    Ok(())
}
