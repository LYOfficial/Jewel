// SPDX-License-Identifier: GPL-3.0-or-later
//! One explicit grant for one pre-merge definition and its exact value revisions.
use super::*;
use std::collections::BTreeMap;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS workflow_grants (
        run_id TEXT PRIMARY KEY REFERENCES merge_check_subscriptions(run_id), actor TEXT NOT NULL REFERENCES users(id),
        repository_id TEXT NOT NULL REFERENCES repositories(id), branch TEXT NOT NULL, revision TEXT NOT NULL, path TEXT NOT NULL,
        revoked TEXT);
        CREATE TABLE IF NOT EXISTS workflow_bindings (
        run_id TEXT NOT NULL REFERENCES workflow_grants(run_id), job TEXT NOT NULL, env TEXT NOT NULL,
        scope TEXT NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL, revision TEXT NOT NULL,
        PRIMARY KEY(run_id,job,env));
        CREATE TABLE IF NOT EXISTS trusted_jobs (
        job_id TEXT PRIMARY KEY REFERENCES merge_check_jobs(job_id), run_id TEXT NOT NULL REFERENCES workflow_grants(run_id),
        job TEXT NOT NULL, attempt TEXT NOT NULL, source_oid TEXT NOT NULL, merge_oid TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS grants_by_revision ON workflow_bindings(revision,run_id);
        CREATE INDEX IF NOT EXISTS trusted_by_run ON trusted_jobs(run_id);
        CREATE TRIGGER IF NOT EXISTS revoke_workflow_actor AFTER UPDATE OF is_superadmin,kind ON users
        WHEN NEW.is_superadmin=0 OR NEW.kind<>'human' BEGIN
          UPDATE workflow_grants SET revoked='actor' WHERE actor=NEW.id AND revoked IS NULL;
        END;
        CREATE TRIGGER IF NOT EXISTS revoke_workflow_rotation AFTER UPDATE OF revision ON workflow_values
        WHEN NEW.revision<>OLD.revision BEGIN
          UPDATE workflow_grants SET revoked='rotation' WHERE revoked IS NULL AND run_id IN
            (SELECT run_id FROM workflow_bindings WHERE revision=OLD.revision);
        END;
        CREATE TRIGGER IF NOT EXISTS revoke_workflow_removal AFTER DELETE ON workflow_values BEGIN
          UPDATE workflow_grants SET revoked='removal' WHERE revoked IS NULL AND run_id IN
            (SELECT run_id FROM workflow_bindings WHERE revision=OLD.revision);
        END;
        CREATE TRIGGER IF NOT EXISTS stop_revoked_workflows AFTER UPDATE OF revoked ON workflow_grants
        WHEN OLD.revoked IS NULL AND NEW.revoked IS NOT NULL BEGIN
          UPDATE jobs SET state='cancelled',heartbeat_at=NULL,finished_at=CURRENT_TIMESTAMP,error='workflow grant revoked'
            WHERE state IN ('queued','running') AND id IN (SELECT job_id FROM trusted_jobs WHERE run_id=NEW.run_id);
          INSERT INTO audit_log(event) VALUES(json_object('event','workflow.revoked','run_id',NEW.run_id,'reason',NEW.revoked));
        END;
        CREATE VIEW IF NOT EXISTS live_workflow_grants AS
        SELECT g.* FROM workflow_grants g JOIN merge_check_subscriptions s USING(run_id)
        JOIN users u ON u.id=g.actor AND u.id=s.actor AND u.is_superadmin AND u.kind='human'
        JOIN runs r ON r.id=g.run_id JOIN tasks t ON t.id=r.task_id
        JOIN repositories p ON p.id=t.repository_id AND p.id=g.repository_id AND p.default_branch=g.branch
        WHERE g.revoked IS NULL AND NOT EXISTS (SELECT 1 FROM workflow_bindings b LEFT JOIN workflow_values v
          ON v.revision=b.revision AND v.scope=b.scope AND v.name=b.name AND v.kind=b.kind
          WHERE b.run_id=g.run_id AND (v.revision IS NULL OR NOT (b.scope='instance' OR b.scope='repository:'||p.id
             OR EXISTS(SELECT 1 FROM organizations o WHERE o.slug=p.owner AND b.scope='organization:'||o.id))));
        CREATE VIEW IF NOT EXISTS live_trusted_jobs AS
        SELECT x.job_id,x.run_id,x.job FROM trusted_jobs x JOIN live_workflow_grants g USING(run_id)
        JOIN jobs j ON j.id=x.job_id AND j.run_id=x.run_id AND j.trust_level='postsubmit' AND j.delegated_by IS NULL AND j.auto_assign
        JOIN merge_check_jobs c ON c.job_id=j.id AND c.path=g.path AND j.workflow_name=g.path
        JOIN merge_check_subscriptions s ON s.run_id=x.run_id AND s.pr_id=c.pr_id AND s.attempt=x.attempt
        JOIN agent_dispatch a ON a.run_id=x.run_id AND a.pr_id=c.pr_id AND a.delegated_by IS NULL
        JOIN forge_pulls p ON p.id=c.pr_id AND p.state='merged' AND p.imported_at IS NULL AND p.repository_id=g.repository_id
          AND p.target_branch=g.branch AND p.source_branch='agent/'||x.run_id
        JOIN merge_revisions m ON m.pr_id=p.id AND m.target_oid=g.revision AND m.source_oid=x.source_oid AND m.merge_oid=x.merge_oid
        WHERE EXISTS(SELECT 1 FROM workflow_bindings b WHERE b.run_id=x.run_id AND b.job=x.job);
        CREATE VIEW IF NOT EXISTS trusted_nodes AS SELECT s.id FROM servers s
        JOIN trusted_workers w ON w.server_id=s.id AND w.fingerprint=s.host_key_fingerprint
        JOIN server_keys k ON k.server_id=s.id JOIN server_probes p ON p.server_id=s.id
        WHERE s.role='trusted' AND s.status='ready' AND s.host_key_confirmed=1
        AND json_type(p.last_probe,'$.node.job_sandbox')='integer' AND json_extract(p.last_probe,'$.node.job_sandbox')=1
        AND json_type(p.last_probe,'$.node.job_deadline')='integer' AND json_extract(p.last_probe,'$.node.job_deadline')=1
        AND json_type(p.last_probe,'$.node.job_env_pipe')='integer' AND json_extract(p.last_probe,'$.node.job_env_pipe')=1;")
        .execute(pool).await?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub job: String,
    pub env: String,
    pub kind: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = WorkflowBinding)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub job: String,
    pub env: String,
    pub kind: String,
    pub name: String,
    pub scope: String,
    pub revision: String,
}

impl Binding {
    pub fn reference(&self) -> Reference {
        Reference {
            job: self.job.clone(),
            env: self.env.clone(),
            kind: self.kind.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = WorkflowApproval)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub branch: String,
    pub revision: String,
    pub path: String,
    pub bindings: Vec<Binding>,
}

pub enum PostMerge<'a> {
    Off,
    Checks,
    Trusted(&'a Approval),
}

impl From<bool> for PostMerge<'_> {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Checks
        } else {
            Self::Off
        }
    }
}

// Resolve precedence while previewing and again inside the dispatch transaction.
// Execution uses only the granted revisions; never fall back after rotation.
async fn resolve(
    tx: &mut Transaction<'_, Sqlite>,
    run: &str,
    refs: &[Reference],
) -> Result<Vec<Binding>, StoreError> {
    if refs.is_empty() || refs.len() > 128 {
        return Err(StoreError::InvalidValue("workflow bindings".into()));
    }
    let mut result = Vec::new();
    for reference in refs {
        let (scope,revision) = sqlx::query_as("SELECT v.scope,v.revision FROM runs r JOIN tasks t ON t.id=r.task_id
            JOIN repositories p ON p.id=t.repository_id LEFT JOIN organizations o ON o.slug=p.owner
            JOIN workflow_values v ON v.scope IN ('repository:'||p.id,'organization:'||o.id,'instance')
            WHERE r.id=? AND v.kind=? AND v.name=? ORDER BY CASE WHEN v.scope='instance' THEN 2 WHEN v.scope='repository:'||p.id THEN 0 ELSE 1 END LIMIT 1")
            .bind(run).bind(&reference.kind).bind(&reference.name).fetch_optional(&mut **tx).await?.ok_or_else(stale)?;
        result.push(Binding {
            job: reference.job.clone(),
            env: reference.env.clone(),
            kind: reference.kind.clone(),
            name: reference.name.clone(),
            scope,
            revision,
        });
    }
    Ok(result)
}

impl Approval {
    pub(crate) async fn grant(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        run: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        let refs: Vec<_> = self.bindings.iter().map(Binding::reference).collect();
        if resolve(tx, run, &refs).await? != self.bindings {
            return Err(stale());
        }
        let saved = sqlx::query(
            "INSERT INTO workflow_grants(run_id,actor,repository_id,branch,revision,path)
            SELECT r.id,?,p.id,p.default_branch,?,? FROM runs r JOIN tasks t ON t.id=r.task_id
            JOIN repositories p ON p.id=t.repository_id WHERE r.id=? AND p.default_branch=?",
        )
        .bind(actor)
        .bind(&self.revision)
        .bind(&self.path)
        .bind(run)
        .bind(&self.branch)
        .execute(&mut **tx)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(stale());
        }
        for b in &self.bindings {
            sqlx::query("INSERT INTO workflow_bindings(run_id,job,env,scope,kind,name,revision) VALUES(?,?,?,?,?,?,?)")
                .bind(run).bind(&b.job).bind(&b.env).bind(&b.scope).bind(&b.kind).bind(&b.name).bind(&b.revision).execute(&mut **tx).await?;
        }
        audit(
            tx,
            json!({"event":"workflow.granted","actor":actor,"run_id":run,"approval":self}),
        )
        .await
    }
}

impl Store {
    pub async fn revoke_workflow_grant(
        &self,
        run: &str,
        session: &str,
        branch: &str,
        revision: &str,
        path: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        // Grants are immutable and can only be created once, at first dispatch.
        let changed=sqlx::query("UPDATE workflow_grants SET revoked='operator' WHERE run_id=? AND branch=? AND revision=? AND path=? AND revoked IS NULL")
            .bind(run).bind(branch).bind(revision).bind(path).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(stale());
        }
        audit(&mut tx,json!({"event":"workflow.revoke_requested","actor":actor,"run_id":run,"revision":revision,"path":path})).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn preview_bindings(
        &self,
        run: &str,
        session: &str,
        refs: &[Reference],
    ) -> Result<Vec<Binding>, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        resolve(&mut tx, run, refs).await
    }

    pub async fn trusted_attempt(
        &self,
        id: &str,
        attempt: i64,
        server: &str,
    ) -> Result<bool, StoreError> {
        Ok(self.attempt_policy(id, attempt, server).await?.trusted)
    }

    pub async fn attempt_policy(
        &self,
        id: &str,
        attempt: i64,
        server: &str,
    ) -> Result<AttemptPolicy, StoreError> {
        let row:Option<(bool,bool,bool)>=sqlx::query_as("SELECT EXISTS(SELECT 1 FROM trusted_jobs WHERE job_id=j.id),
            EXISTS(SELECT 1 FROM live_trusted_jobs x JOIN trusted_nodes n ON n.id=j.runner_server_id WHERE x.job_id=j.id),
            nullif(j.graph_id,'') IS NOT NULL
            FROM active_job_attempts j WHERE j.id=? AND j.attempts=? AND j.runner_server_id=?")
            .bind(id).bind(attempt).bind(server).fetch_optional(&self.pool).await?;
        match row {
            Some((trusted, live, grouped)) if trusted == live => Ok(AttemptPolicy {
                trusted,
                workspace_limit_bytes: if grouped {
                    self.workspace_per_slot()
                } else {
                    None
                },
            }),
            _ => Err(StoreError::Forbidden),
        }
    }

    pub async fn open_job_values(
        &self,
        id: &str,
        attempt: i64,
        server: &str,
        master: &MasterKey,
    ) -> Result<BTreeMap<String, String>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let rows=sqlx::query("SELECT b.env,v.* FROM active_job_attempts j JOIN live_trusted_jobs x ON x.job_id=j.id
            JOIN trusted_nodes n ON n.id=j.runner_server_id JOIN workflow_bindings b ON b.run_id=x.run_id AND b.job=x.job
            JOIN workflow_values v ON v.revision=b.revision WHERE j.id=? AND j.attempts=? AND n.id=?")
            .bind(id).bind(attempt).bind(server).fetch_all(&mut *tx).await?;
        if rows.is_empty() {
            return Err(StoreError::Forbidden);
        }
        let mut result = BTreeMap::new();
        for row in rows {
            use sqlx::{FromRow, Row};
            let envelope = Envelope::from_row(&row)?;
            let value =
                String::from_utf8(envelope.open(master)?).map_err(|_| StoreError::Encryption)?;
            result.insert(row.try_get("env")?, value);
        }
        audit(&mut tx,json!({"event":"workflow.values_opened","job_id":id,"attempt":attempt,"server_id":server,"count":result.len()})).await?;
        tx.commit().await?;
        Ok(result)
    }
}
