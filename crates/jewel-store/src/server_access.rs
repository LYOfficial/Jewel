// SPDX-License-Identifier: GPL-3.0-or-later
//! Grants are per human and per host. A manager can delegate operational
//! rights, but only the instance administrator can appoint another manager.
use super::{
    AuthUserRecord, DeploymentRecord, ServerRecord, SqlitePool, Store, StoreError, UserRecord,
};
use serde::{Deserialize, Serialize};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS server_grants(
        server_id TEXT NOT NULL REFERENCES servers(id), user_id TEXT NOT NULL REFERENCES users(id),
        manage INTEGER NOT NULL, operate INTEGER NOT NULL, can_use INTEGER NOT NULL, deploy INTEGER NOT NULL,
        PRIMARY KEY(server_id,user_id))").execute(pool).await?;
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS personal_runs AS
        SELECT r.id AS run_id,u.id AS user_id FROM runs r JOIN tasks t ON t.id=r.task_id
        JOIN repositories p ON p.id=t.repository_id JOIN users u ON u.username=p.owner
        WHERE u.kind='human' AND NOT EXISTS(SELECT 1 FROM organizations o WHERE o.slug=p.owner)",
    )
    .execute(pool)
    .await?;
    for (table, ddl) in [
        (
            "jobs",
            "ALTER TABLE jobs ADD COLUMN delegated_by TEXT REFERENCES users(id)",
        ),
        (
            "agent_dispatch",
            "ALTER TABLE agent_dispatch ADD COLUMN delegated_by TEXT REFERENCES users(id)",
        ),
        (
            "run_releases",
            "ALTER TABLE run_releases ADD COLUMN delegated_by TEXT REFERENCES users(id)",
        ),
    ] {
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name='delegated_by')",
        )
        .bind(table)
        .fetch_one(pool)
        .await?
        {
            sqlx::query(ddl).execute(pool).await?;
        }
    }
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS authorized_run_servers AS
        SELECT p.run_id,p.user_id,g.server_id,g.can_use,g.deploy FROM personal_runs p
        JOIN server_grants g ON g.user_id=p.user_id WHERE g.can_use OR g.deploy",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE VIEW IF NOT EXISTS authorized_jobs AS
        SELECT j.* FROM jobs j WHERE j.delegated_by IS NULL OR EXISTS(
            SELECT 1 FROM authorized_run_servers a WHERE a.run_id=j.run_id AND a.user_id=j.delegated_by
            AND a.can_use AND (j.runner_server_id IS NULL OR j.runner_server_id=a.server_id))")
        .execute(pool).await?;
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS authorized_deployments AS
        SELECT d.id AS deployment_id,g.user_id,p.run_id AS visible_run FROM deployments d
        JOIN server_grants g ON g.server_id=d.server_id
        LEFT JOIN personal_runs p ON p.run_id=d.run_id AND p.user_id=g.user_id
        WHERE g.operate OR g.manage OR (g.deploy AND p.user_id IS NOT NULL)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(
    Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, sqlx::FromRow, utoipa::ToSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ServerGrant {
    pub user_id: String,
    pub manage: bool,
    pub operate: bool,
    pub can_use: bool,
    pub deploy: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ServerPermissions {
    pub items: Vec<ServerGrant>,
    pub users: Vec<UserRecord>,
}

#[derive(Clone, Copy)]
pub enum ServerAccess {
    Manage,
    Operate,
    Probe,
}

// The middleware snapshot may predate a session revocation or demotion.
async fn authority(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    session: &str,
    server: &str,
    access: ServerAccess,
) -> Result<(String, bool), StoreError> {
    let actor = super::human_session(tx, session, false).await?;
    let (admin, manage, operate): (bool, bool, bool) = sqlx::query_as(
        "SELECT u.is_superadmin, coalesce(g.manage,0), coalesce(g.operate,0) FROM users u
         LEFT JOIN servers s ON s.id=? AND s.role!='trusted' AND s.status NOT IN ('revoking','revoked')
         LEFT JOIN server_grants g ON g.server_id=s.id AND g.user_id=u.id WHERE u.id=?",
    )
    .bind(server)
    .bind(&actor)
    .fetch_one(&mut **tx)
    .await?;
    let delegated = match access {
        ServerAccess::Manage => manage,
        ServerAccess::Operate => operate,
        ServerAccess::Probe => manage || operate,
    };
    if !admin && !delegated {
        return Err(StoreError::Forbidden);
    }
    Ok((actor, admin))
}

pub(super) async fn manager(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    session: &str,
    server: &str,
) -> Result<(String, bool), StoreError> {
    authority(tx, session, server, ServerAccess::Manage).await
}

pub(super) async fn pinned_host(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    server: &ServerRecord,
) -> Result<(), StoreError> {
    let matched: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM servers s
        WHERE s.id=? AND s.host=? AND s.port=? AND s.user=? AND s.role=? AND s.host_key_confirmed=1 AND s.status NOT IN ('revoking','revoked')
        AND s.host_key_fingerprint=? AND s.host_key_fingerprint<>'')")
        .bind(&server.id).bind(&server.host).bind(server.port).bind(&server.user)
        .bind(&server.role).bind(&server.host_key_fingerprint).fetch_one(&mut **tx).await?;
    if !matched {
        return Err(StoreError::Forbidden);
    }
    Ok(())
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerSettings {
    pub name: String,
    pub region: String,
    pub labels: Vec<String>,
    pub capacity: i64,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerSettingsChange {
    pub expected: ServerSettings,
    pub settings: ServerSettings,
}

pub(super) async fn check_run_server(
    conn: &mut sqlx::SqliteConnection,
    run: &str,
    user: &str,
    server: Option<&str>,
    deploy: bool,
) -> Result<(), StoreError> {
    let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM authorized_run_servers WHERE run_id=? AND user_id=? AND (? IS NULL OR server_id=?) AND CASE WHEN ? THEN deploy ELSE can_use END)")
        .bind(run).bind(user).bind(server).bind(server).bind(deploy).fetch_one(conn).await?;
    if !allowed {
        return Err(StoreError::Forbidden);
    }
    Ok(())
}

impl Store {
    pub async fn check_server_access(
        &self,
        session: &str,
        id: &str,
        access: ServerAccess,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin().await?;
        let (actor, _) = authority(&mut tx, session, id, access).await?;
        tx.commit().await?;
        Ok(actor)
    }

    /// Admission and its audit share a write snapshot. Never hold the writer
    /// across SSH, and never let another login for the same actor substitute.
    pub async fn admit_server_action(
        &self,
        session: &str,
        server: &ServerRecord,
        access: ServerAccess,
        event: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        authority(&mut tx, session, &server.id, access).await?;
        pinned_host(&mut tx, server).await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(event)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Compare the editable fields only. Probes can change while a form is open;
    /// SSH identity and trust domain stay bound to the original enrollment.
    pub async fn edit_server(
        &self,
        session: &str,
        id: &str,
        change: ServerSettingsChange,
    ) -> Result<ServerSettings, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (actor, _) = manager(&mut tx, session, id).await?;
        let row: ServerRecord = sqlx::query_as(
            "SELECT s.*, NULL AS last_probe, NULL AS probed_at FROM servers s WHERE s.id=?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let old = change.expected;
        let next = change.settings;
        if matches!(row.status.as_str(), "revoked" | "revoking")
            || row.name != old.name
            || row.region != old.region
            || row.capacity != old.capacity
            || serde_json::from_str::<Vec<String>>(&row.labels)
                .ok()
                .as_ref()
                != Some(&old.labels)
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM server_rotations WHERE server_id=?)",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
        {
            return Err(StoreError::Conflict);
        }
        if next.name != old.name {
            Self::check_server_name_in(&mut tx, &next.name).await?;
        }
        if !(1..=1024).contains(&next.capacity)
            || (row.role == "deploy" && next.capacity != 1)
            || next.region.chars().any(char::is_control)
            || next
                .labels
                .iter()
                .any(|s| s.trim().is_empty() || s.chars().any(char::is_control))
        {
            return Err(StoreError::InvalidValue("server fields".into()));
        }
        if next.capacity < old.capacity
            && sqlx::query_scalar::<_, i64>(
                "SELECT (SELECT count(*) FROM jobs WHERE runner_server_id=?1 AND state='running')
             + (SELECT coalesce(sum(slots),0) FROM worker_slots WHERE worker=?1)",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
                > next.capacity
        {
            return Err(StoreError::InvalidTransition("server_capacity_busy".into()));
        }
        if next != old {
            sqlx::query("UPDATE servers SET name=?,region=?,labels=?,capacity=? WHERE id=?")
                .bind(&next.name)
                .bind(&next.region)
                .bind(serde_json::json!(next.labels).to_string())
                .bind(next.capacity)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
                .bind(serde_json::json!({"event":"server.edited","actor":actor,"server_id":id,
                    "renamed":old.name!=next.name,"region_changed":old.region!=next.region,
                    "labels_changed":old.labels!=next.labels,"capacity":next.capacity,"previous_capacity":old.capacity}).to_string())
                .execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(next)
    }

    pub async fn create_member(
        &self,
        session: &str,
        username: &str,
    ) -> Result<(UserRecord, String), StoreError> {
        super::validate_name(username, "username")?;
        if username.len() < 3 {
            return Err(StoreError::InvalidValue("username".into()));
        }
        let id = uuid::Uuid::now_v7().to_string();
        let password = super::random_token(24);
        let hash = self.password_work(&password, super::hash_password).await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        // Never assign an existing repository namespace to a new login.
        let result = sqlx::query(
            "INSERT OR IGNORE INTO users(id,username,display_name,kind) SELECT ?,?,?,'human'
            WHERE NOT EXISTS(SELECT 1 FROM repositories WHERE owner=? COLLATE NOCASE)
            AND NOT EXISTS(SELECT 1 FROM organizations WHERE slug=? COLLATE NOCASE)
            AND NOT EXISTS(SELECT 1 FROM users WHERE username=? COLLATE NOCASE)",
        )
        .bind(&id)
        .bind(username)
        .bind(username)
        .bind(username)
        .bind(username)
        .bind(username)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("INSERT INTO auth_accounts(user_id,password_hash) VALUES(?,?)")
            .bind(&id)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(
                serde_json::json!({"kind":"member.created","actor":actor,"user_id":id}).to_string(),
            )
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok((self.user(&id).await?, password))
    }

    pub async fn visible_runs(
        &self,
        member: Option<&AuthUserRecord>,
    ) -> Result<Vec<super::RunRecord>, StoreError> {
        let Some(user) = member else {
            return self.runs().await;
        };
        Ok(sqlx::query_as("SELECT r.* FROM runs r JOIN personal_runs p ON p.run_id=r.id WHERE p.user_id=? ORDER BY r.created_at DESC").bind(&user.user.id).fetch_all(&self.pool).await?)
    }

    pub async fn visible_jobs(
        &self,
        run: &str,
        member: Option<&AuthUserRecord>,
    ) -> Result<(Vec<super::JobRecord>, Option<String>), StoreError> {
        if let Some(user) = member {
            let jobs = sqlx::query_as("SELECT j.* FROM authorized_jobs a JOIN workflow_job_details j ON j.id=a.id WHERE a.run_id=? AND a.delegated_by=? ORDER BY j.created_at,j.job_key").bind(run).bind(&user.user.id).fetch_all(&self.pool).await?;
            return Ok((jobs, None));
        }
        // Read the receipt first: a finished discovery must never accompany
        // an empty, pre-discovery snapshot of its committed jobs.
        let discovery = sqlx::query_scalar(
            "SELECT coalesce(outcome,'pending') FROM merge_check_subscriptions
            WHERE run_id=? AND attempt IS NOT NULL",
        )
        .bind(run)
        .fetch_optional(&self.pool)
        .await?;
        Ok((self.jobs_for_run(run).await?, discovery))
    }

    pub async fn visible_models(
        &self,
        identity: Option<&AuthUserRecord>,
    ) -> Result<Vec<super::ModelProfileRecord>, StoreError> {
        let Some(user) = identity else {
            return Ok(sqlx::query_as("SELECT id,name,base_url,model,protocol,scope,harness,adaptation_status,api_key_last4
                FROM model_profiles WHERE scope NOT GLOB 'personal:*' ORDER BY name").fetch_all(&self.pool).await?);
        };
        if user.is_superadmin {
            return self.model_profiles().await;
        }
        Ok(sqlx::query_as("SELECT m.id,m.name,'' AS base_url,m.model,m.protocol,m.scope,m.harness,m.adaptation_status,'' AS api_key_last4
            FROM model_profile_details m WHERE (m.scope='personal:'||?1 AND m.revoked_at IS NULL AND EXISTS (
                SELECT 1 FROM users u JOIN auth_accounts a ON a.user_id=u.id WHERE u.id=?1 AND u.kind='human'
                AND NOT a.must_change_password AND NOT EXISTS (SELECT 1 FROM organizations o WHERE o.slug=u.username)))
            OR EXISTS (SELECT 1 FROM repository_models b JOIN repository_git_access r ON r.id=b.repository_id
            JOIN eligible_models e USING(repository_id,model_id) WHERE b.model_id=m.id AND r.user_id=?1 AND r.project_access) ORDER BY m.name")
            .bind(&user.user.id).fetch_all(&self.pool).await?)
    }
    pub async fn visible_servers(
        &self,
        auth: Option<&AuthUserRecord>,
    ) -> Result<Vec<ServerRecord>, StoreError> {
        let Some(user) = auth else { return Ok(vec![]) };
        if user.is_superadmin {
            return self.servers().await;
        }
        Ok(sqlx::query_as("SELECT s.*,CASE WHEN g.manage OR g.operate THEN p.last_probe ELSE json_remove(p.last_probe,'$.node.build_cache','$.node.worker_checks') END AS last_probe,
            p.probed_at,json_object('user_id',g.user_id,'manage',json(iif(g.manage,'true','false')),'operate',json(iif(g.operate,'true','false')),'can_use',json(iif(g.can_use,'true','false')),'deploy',json(iif(g.deploy,'true','false'))) AS permissions
            FROM server_grants g JOIN servers s ON s.id=g.server_id LEFT JOIN server_probes p ON p.server_id=s.id
            WHERE g.user_id=? AND s.role<>'trusted' ORDER BY s.name").bind(&user.user.id).fetch_all(&self.pool).await?)
    }

    pub async fn visible_deployments(
        &self,
        auth: Option<&AuthUserRecord>,
    ) -> Result<Vec<DeploymentRecord<Option<String>>>, StoreError> {
        // The instance automation token retains read access for release monitoring.
        let Some(user) = auth.filter(|u| !u.is_superadmin) else {
            return Ok(sqlx::query_as(
                "SELECT * FROM deployments ORDER BY created_at DESC,id DESC",
            )
            .fetch_all(&self.pool)
            .await?);
        };
        Ok(sqlx::query_as(
            "SELECT d.id,a.visible_run AS run_id,d.server_id,d.revision,d.state,d.health,d.rollback_revision,d.created_at,d.updated_at
            FROM deployments d JOIN authorized_deployments a ON a.deployment_id=d.id
            WHERE a.user_id=? ORDER BY d.created_at DESC,d.id DESC",
        )
        .bind(&user.user.id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn visible_deployment(
        &self,
        id: &str,
        auth: Option<&AuthUserRecord>,
    ) -> Result<super::releases::DeploymentDetail, StoreError> {
        let mut tx = self.pool.begin().await?;
        let record = if let Some(user) = auth.filter(|u| !u.is_superadmin) {
            sqlx::query_as(
                "SELECT d.id,a.visible_run AS run_id,d.server_id,d.revision,d.state,d.health,
                        d.rollback_revision,d.created_at,d.updated_at
                 FROM deployments d JOIN authorized_deployments a ON a.deployment_id=d.id
                 WHERE a.user_id=? AND d.id=?",
            )
            .bind(&user.user.id)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            sqlx::query_as("SELECT * FROM deployments WHERE id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        }
        .ok_or(StoreError::NotFound)?;
        let (release_phase, transport): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT phase,transport FROM run_releases WHERE deployment_id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or_default();
        let transfer = sqlx::query_as("SELECT * FROM release_transfers WHERE deployment_id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let retry = sqlx::query_as("SELECT * FROM release_retries WHERE deployment_id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let port_audit = sqlx::query_as("SELECT * FROM release_port_reports WHERE deployment_id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(super::releases::DeploymentDetail {
            port_audit,
            record,
            release_phase,
            transport,
            transfer,
            retry,
        })
    }

    pub async fn server_grant(&self, server: &str, user: &str) -> Result<ServerGrant, StoreError> {
        sqlx::query_as("SELECT * FROM server_grants WHERE server_id=? AND user_id=? AND NOT EXISTS(SELECT 1 FROM servers WHERE id=server_id AND role='trusted')")
            .bind(server)
            .bind(user)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::Forbidden)
    }

    pub async fn server_grants(
        &self,
        server: &str,
        session: &str,
    ) -> Result<ServerPermissions, StoreError> {
        let mut tx = self.pool.begin().await?;
        manager(&mut tx, session, server).await?;
        if sqlx::query("SELECT 1 FROM servers WHERE id=? AND status NOT IN ('revoking','revoked') AND role!='trusted'")
            .bind(server).fetch_optional(&mut *tx).await?.is_none() {
            return Err(StoreError::NotFound);
        }
        let items =
            sqlx::query_as("SELECT * FROM server_grants WHERE server_id=? ORDER BY user_id")
                .bind(server)
                .fetch_all(&mut *tx)
                .await?;
        let users = sqlx::query_as("SELECT u.* FROM users u JOIN auth_accounts a ON a.user_id=u.id WHERE NOT u.is_superadmin AND u.kind='human' ORDER BY u.username")
            .fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(ServerPermissions { items, users })
    }

    pub async fn set_server_grant(
        &self,
        server: &str,
        session: &str,
        grant: &ServerGrant,
        expected: Option<&ServerGrant>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (actor, admin) = manager(&mut tx, session, server).await?;
        let user = &grant.user_id;
        let old: ServerGrant =
            sqlx::query_as("SELECT * FROM server_grants WHERE server_id=? AND user_id=?")
                .bind(server)
                .bind(user)
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or_else(|| ServerGrant {
                    user_id: user.clone(),
                    ..Default::default()
                });
        if !admin && (old.manage || grant.manage || user == &actor) {
            return Err(StoreError::Forbidden);
        }
        let role:String=sqlx::query_scalar("SELECT s.role FROM servers s JOIN users u ON u.id=? AND u.kind='human' AND NOT u.is_superadmin JOIN auth_accounts a ON a.user_id=u.id WHERE s.id=? AND s.status NOT IN ('revoking','revoked')")
            .bind(user).bind(server).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
        if role == "trusted" && (grant.manage || grant.operate || grant.can_use || grant.deploy) {
            return Err(StoreError::Forbidden);
        }
        if (grant.can_use && role != "worker") || (grant.deploy && role != "deploy") {
            return Err(StoreError::InvalidValue("server role".into()));
        }
        if expected.is_some_and(|value| value != &old) {
            return Err(StoreError::InvalidTransition("server_grant_changed".into()));
        }
        if grant.manage || grant.operate || grant.can_use || grant.deploy {
            sqlx::query("INSERT INTO server_grants(server_id,user_id,manage,operate,can_use,deploy) VALUES(?,?,?,?,?,?)
                ON CONFLICT(server_id,user_id) DO UPDATE SET manage=excluded.manage,operate=excluded.operate,can_use=excluded.can_use,deploy=excluded.deploy")
                .bind(server).bind(user).bind(grant.manage).bind(grant.operate).bind(grant.can_use).bind(grant.deploy).execute(&mut *tx).await?;
        } else {
            sqlx::query("DELETE FROM server_grants WHERE server_id=? AND user_id=?")
                .bind(server)
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
        if !grant.can_use {
            sqlx::query("DELETE FROM pr_watches WHERE delegated_by=?1 AND NOT EXISTS(
                SELECT 1 FROM authorized_run_servers a WHERE a.run_id=pr_watches.run_id AND a.user_id=?1 AND a.can_use)")
                .bind(user).execute(&mut *tx).await?;
            // Invalidate the attempt in this transaction. A rapid re-grant must
            // never revive an old checkout token, lease or pending Git publish.
            sqlx::query(
                "DELETE FROM takeover_workspaces WHERE attempt IN (
                SELECT attempt FROM agent_dispatch WHERE worker=? AND delegated_by=?)",
            )
            .bind(server)
            .bind(user)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE jobs SET state='cancelled',error='worker access revoked',
                finished_at=CURRENT_TIMESTAMP,heartbeat_at=NULL
                WHERE runner_server_id=? AND delegated_by=? AND state='running'",
            )
            .bind(server)
            .bind(user)
            .execute(&mut *tx)
            .await?;
            // A completed Git transaction still needs its PR. A pending one
            // must never be allowed to start, even after an immediate re-grant.
            sqlx::query("UPDATE publication_intents SET revoked=1 WHERE run_id IN (
                SELECT run_id FROM agent_dispatch WHERE worker=? AND delegated_by=? AND phase='publishing')")
                .bind(server).bind(user).execute(&mut *tx).await?;
            let active: Vec<String> = sqlx::query_scalar(
                "SELECT run_id FROM agent_dispatch WHERE worker=? AND delegated_by=? AND phase='running'",
            ).bind(server).bind(user).fetch_all(&mut *tx).await?;
            for run in active {
                Self::transition_in(
                    &mut tx,
                    &run,
                    jewel_core::RunState::NeedsHuman,
                    "worker access revoked",
                )
                .await?;
            }
        }
        if !grant.deploy {
            Self::revoke_releases(&mut tx, server, user, &actor).await?;
            sqlx::query(
                "DELETE FROM run_releases WHERE server_id=? AND delegated_by=? AND phase='bound'",
            )
            .bind(server)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)").bind(serde_json::json!({"kind":"server.grant","actor":actor,"server_id":server,"grant":grant}).to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn check_run_server(
        &self,
        run: &str,
        user: &str,
        server: Option<&str>,
        deploy: bool,
    ) -> Result<(), StoreError> {
        check_run_server(&mut *self.pool.acquire().await?, run, user, server, deploy).await
    }

    pub async fn check_job_owner(&self, job: &str, user: &str) -> Result<(), StoreError> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM authorized_jobs WHERE id=? AND delegated_by=?)",
        )
        .bind(job)
        .bind(user)
        .fetch_one(&self.pool)
        .await?;
        if !allowed {
            return Err(StoreError::Forbidden);
        }
        Ok(())
    }

    pub async fn check_dispatch_owner(&self, run: &str, user: &str) -> Result<(), StoreError> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM personal_runs p
            JOIN agent_dispatch a ON a.run_id=p.run_id AND a.delegated_by=p.user_id
            WHERE p.run_id=? AND p.user_id=?)",
        )
        .bind(run)
        .bind(user)
        .fetch_one(&self.pool)
        .await?;
        if !allowed {
            return Err(StoreError::Forbidden);
        }
        Ok(())
    }
}
