// SPDX-License-Identifier: GPL-3.0-or-later
//! A reviewed merge creates a release, optionally held for a human decision.
use super::{
    default_branch, job_control::Operator, server_access::check_run_server, ReplayReader, Store,
    StoreError,
};
use jewel_core::RunState;
use serde::Serialize;
use sqlx::{Sqlite, Transaction};

pub(super) async fn migrate(pool: &sqlx::SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS release_transfers (
        deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
        digest TEXT NOT NULL, total INTEGER NOT NULL CHECK(total>0),
        confirmed INTEGER NOT NULL CHECK(confirmed BETWEEN 0 AND total),
        high_water INTEGER NOT NULL DEFAULT 0,
        resumed_at INTEGER NOT NULL, manifests INTEGER NOT NULL,
        rtt_us INTEGER, bytes_per_second INTEGER, estimate_ms INTEGER, elapsed_ms INTEGER,
        pass_estimate_ms INTEGER, pass_elapsed_ms INTEGER, remaining_ms INTEGER,
        updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_releases') WHERE name='transport')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query("ALTER TABLE run_releases ADD COLUMN transport TEXT NOT NULL DEFAULT 'relay' CHECK(transport IN ('relay','git-build'))")
            .execute(&mut *tx).await?;
    }
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_releases') WHERE name='require_approval')")
        .fetch_one(&mut *tx).await? {
        sqlx::query("ALTER TABLE run_releases ADD COLUMN require_approval INTEGER NOT NULL DEFAULT 0 CHECK(require_approval IN (0,1))")
            .execute(&mut *tx).await?;
    }
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_releases') WHERE name='proxy_required')")
        .fetch_one(&mut *tx).await? {
        sqlx::query("ALTER TABLE run_releases ADD COLUMN proxy_required INTEGER NOT NULL DEFAULT 0 CHECK(proxy_required IN (0,1))")
            .execute(&mut *tx).await?;
    }
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_releases') WHERE name='port_block')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query(
            "ALTER TABLE run_releases ADD COLUMN port_block INTEGER CHECK(port_block IN (0,1))",
        )
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("CREATE TABLE IF NOT EXISTS release_port_reports (
        deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
        block INTEGER NOT NULL, complete INTEGER NOT NULL, exposed INTEGER NOT NULL CHECK(exposed BETWEEN 0 AND 1024))")
        .execute(&mut *tx).await?;
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('release_transfers') WHERE name='high_water')")
        .fetch_one(&mut *tx).await? {
        sqlx::query("ALTER TABLE release_transfers ADD COLUMN high_water INTEGER NOT NULL DEFAULT 0")
            .execute(&mut *tx).await?;
        sqlx::query("UPDATE release_transfers SET high_water=confirmed").execute(&mut *tx).await?;
    }
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('release_transfers') WHERE name='pass_estimate_ms')")
        .fetch_one(&mut *tx).await? {
        sqlx::raw_sql("ALTER TABLE release_transfers ADD COLUMN pass_estimate_ms INTEGER;
            ALTER TABLE release_transfers ADD COLUMN pass_elapsed_ms INTEGER;
            ALTER TABLE release_transfers ADD COLUMN remaining_ms INTEGER;")
            .execute(&mut *tx).await?;
    }
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS release_git_sources (
        deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE, base TEXT,
        archive_digest TEXT CHECK(length(archive_digest)=64));
        CREATE TABLE IF NOT EXISTS release_git_grants (
        run_id TEXT PRIMARY KEY REFERENCES run_releases(run_id) ON DELETE CASCADE,
        actor TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE);
        CREATE TRIGGER IF NOT EXISTS revoke_git_delivery AFTER UPDATE OF is_superadmin,kind ON users
        WHEN NEW.is_superadmin=0 OR NEW.kind!='human' BEGIN
            DELETE FROM release_git_grants WHERE actor=NEW.id;
        END;",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS release_retries (
        deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
        failures INTEGER NOT NULL, since TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        retry_at TEXT NOT NULL, alerted INTEGER NOT NULL DEFAULT 0)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ReleaseRetry {
    pub failures: i64,
    pub since: String,
    pub retry_at: String,
    pub alerted: bool,
}

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct TransferProgress {
    pub total: i64,
    pub confirmed: i64,
    pub resumed_at: i64,
    pub manifests: i64,
    pub rtt_us: Option<i64>,
    pub bytes_per_second: Option<i64>,
    pub estimate_ms: Option<i64>,
    pub elapsed_ms: Option<i64>,
    pub pass_estimate_ms: Option<i64>,
    pub pass_elapsed_ms: Option<i64>,
    pub remaining_ms: Option<i64>,
    pub updated_at: String,
}

// Repository readers can see the finding, never other tenants' addresses or PIDs.
#[derive(Clone, Copy, Debug, Serialize, sqlx::FromRow, PartialEq, Eq, utoipa::ToSchema)]
pub struct PortReport {
    pub block: bool,
    pub complete: bool,
    pub exposed: i64,
}

fn reader_flag() -> utoipa::openapi::schema::Object {
    use utoipa::openapi::schema::{ObjectBuilder, Type};
    ObjectBuilder::new()
        .schema_type(Type::Boolean)
        .enum_values(Some([true]))
        .build()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeploymentDetail {
    /// Member eligible to request HTTPS sites. Recheck the loaded route on each lookup.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[schema(schema_with = reader_flag, required = false)]
    pub site_reader: bool,
    pub port_audit: Option<PortReport>,
    #[serde(flatten)]
    pub record: super::DeploymentRecord<Option<String>>,
    pub release_phase: Option<String>,
    pub transport: Option<String>,
    pub transfer: Option<TransferProgress>,
    pub retry: Option<ReleaseRetry>,
}

pub enum RelayUpdate {
    Manifest {
        total: u64,
        received: u64,
    },
    Sending {
        offset: u64,
        rtt_us: u64,
        bytes_per_second: u64,
        estimate_ms: u64,
        remaining_ms: u64,
    },
    Confirmed {
        offset: u64,
        end: u64,
        elapsed_ms: u64,
    },
}

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ManagedRelease {
    #[serde(skip)]
    pub proxy_required: bool,
    #[serde(skip)]
    pub port_block: Option<bool>,
    pub run_id: String,
    pub server_id: String,
    pub config_digest: String,
    pub deployment_id: Option<String>,
    pub follow_up_task_id: Option<String>,
    pub phase: String,
    pub require_approval: bool,
    pub transport: String,
}

#[derive(Clone, Serialize, utoipa::ToSchema)]
pub struct DigestImages {
    pub service: String,
    pub image: String,
    pub rollback_image: String,
}

/// Pins the request identity and repository across external Git work. No bearer is retained.
pub struct ReleaseContext {
    reader: ReplayReader,
    run: String,
    server: String,
    delegated: bool,
    digest_images: Option<DigestImages>,
    pub repository: default_branch::Snapshot,
}

async fn release_scope(
    tx: &mut Transaction<'_, Sqlite>,
    reader: &ReplayReader,
    run: &str,
    server: &str,
    admin_only: bool,
) -> Result<(bool, default_branch::Snapshot), StoreError> {
    let delegated = match reader.operator(tx).await? {
        Operator::Admin => false,
        Operator::Member(user) if !admin_only => {
            check_run_server(tx, run, &user, Some(server), true).await?;
            true
        }
        _ => return Err(StoreError::Forbidden),
    };
    let id: String = sqlx::query_scalar(
        "SELECT t.repository_id FROM runs r JOIN tasks t ON t.id=r.task_id WHERE r.id=?",
    )
    .bind(run)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    default_branch::available(tx, &id).await?;
    Ok((delegated, default_branch::snapshot(tx, &id).await?))
}

impl ReleaseContext {
    pub fn require_digest(&mut self, images: DigestImages) -> Result<(), StoreError> {
        if self.delegated {
            return Err(StoreError::Forbidden);
        }
        self.digest_images = Some(images);
        Ok(())
    }

    async fn verify(&self, tx: &mut Transaction<'_, Sqlite>) -> Result<(), StoreError> {
        let (delegated, repo) =
            release_scope(tx, &self.reader, &self.run, &self.server, !self.delegated).await?;
        if delegated != self.delegated {
            return Err(StoreError::Forbidden);
        }
        if repo != self.repository {
            return Err(StoreError::InvalidTransition(
                "release_preview_changed".into(),
            ));
        }
        if self.digest_images.is_some() {
            let target = Store::server_in(tx, &self.server).await?;
            if !target.last_probe.as_ref().is_some_and(|probe| {
                let node = &probe["node"];
                node["compose_digest"] == 1
                    && node["compose_preflight"] == 1
                    && node["deployment_policy"] == 1
                    && node["port_audit"] == 1
            }) {
                return Err(StoreError::InvalidTransition(
                    "compose_digest_unavailable".into(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct ReleasePolicy {
    delegated: bool,
    require_approval: bool,
    git_build: bool,
    digest_images: Option<DigestImages>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseOutcome {
    Healthy,
    RolledBack,
    RollbackFailed,
    Failed,
}

impl Store {
    /// Stop dispatch without releasing the deployment's exclusive target. An
    /// interrupted command may have outlived its node process or changed the host.
    pub async fn hold_interrupted_release(
        &self,
        id: &str,
        steps: usize,
        rollback_steps: usize,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(run) = sqlx::query_scalar::<_, String>(
            "UPDATE run_releases SET phase='inspection'
            WHERE deployment_id=? AND phase='executing' RETURNING run_id",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(());
        };
        // The journal can arrive after the scheduler's snapshot. Keep the
        // execution claim for reconciliation rather than inventing an event.
        if Self::run_in(&mut tx, &run).await?.state != "Deploying" {
            return Err(StoreError::Conflict);
        }
        Self::clear_retry(&mut tx, id).await?;
        sqlx::query("UPDATE deployments SET updated_at=CURRENT_TIMESTAMP WHERE id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let event = serde_json::json!({"kind":"release_interrupted", "deployment_id":id,
            "completed_steps":steps, "completed_rollback_steps":rollback_steps});
        sqlx::query(
            "INSERT INTO run_events(run_id,sequence,state,message)
            SELECT ?,coalesce(max(sequence),-1)+1,'Deploying',? FROM run_events WHERE run_id=?",
        )
        .bind(&run)
        .bind(event.to_string())
        .bind(&run)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(serde_json::json!({"event":"release.interrupted","actor":"system","run_id":run,"deployment_id":id}).to_string())
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO notification_items(kind,resource) VALUES('deployment',?)")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Only a human administrator can release the hold. No plan can be replayed,
    /// marked healthy, or made eligible for proxy promotion by this action.
    pub async fn close_interrupted_release(
        &self,
        id: &str,
        session: &str,
        server: &str,
        revision: &str,
        reason: &str,
    ) -> Result<(), StoreError> {
        let reason = reason.trim();
        if reason.is_empty() || reason.len() > 2000 {
            return Err(StoreError::InvalidValue("inspection reason".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        // Re-enter the normal failure path inside this transaction only. Neither
        // scheduling nor a late result can observe an executable intermediate state.
        let run = sqlx::query_scalar::<_,String>("UPDATE run_releases SET phase='executing'
            WHERE deployment_id=?1 AND server_id=?2 AND phase='inspection'
            AND EXISTS (SELECT 1 FROM deployments WHERE id=?1 AND server_id=?2 AND revision=?3 AND state='deploying') RETURNING run_id")
            .bind(id).bind(server).bind(revision).fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(serde_json::json!({"event":"release.inspected","actor":actor,"run_id":run,"deployment_id":id,"server_id":server,"revision":revision}).to_string())
            .execute(&mut *tx).await?;
        let message =
            serde_json::json!({"kind":"release_inspected", "reason":jewel_core::redact(reason)});
        Self::finish_release_in(
            &mut tx,
            id,
            ReleaseOutcome::Failed,
            &message.to_string(),
            true,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// An unconfirmed switch must retain its target until the node journal is available.
    /// A transfer that never reached the switch can safely be retired after 30 minutes.
    pub async fn defer_release(&self, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(phase) = sqlx::query_scalar::<_, String>(
            "SELECT phase FROM run_releases WHERE deployment_id=? AND phase IN ('transferring','executing')",
        ).bind(id).fetch_optional(&mut *tx).await? else { return Ok(()) };
        let (alert, expire): (bool, bool) = sqlx::query_as(
            "INSERT INTO release_retries(deployment_id,failures,retry_at) VALUES(?,1,datetime('now','+2 seconds'))
             ON CONFLICT(deployment_id) DO UPDATE SET failures=failures+1,
             retry_at=datetime('now','+'||min(30,2 << min(failures,4))||' seconds')
             RETURNING NOT alerted AND since<=datetime('now','-5 minutes'),since<=datetime('now','-30 minutes')",
        ).bind(id).fetch_one(&mut *tx).await?;
        if expire && phase == "transferring" {
            Self::finish_release_in(
                &mut tx,
                id,
                ReleaseOutcome::Failed,
                "SSH transfer stalled for 30 minutes before plan execution",
                false,
            )
            .await?;
        } else if alert {
            sqlx::query("UPDATE release_retries SET alerted=1 WHERE deployment_id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO notification_items(kind,resource) VALUES('deployment',?)")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn clear_retry(tx: &mut Transaction<'_, Sqlite>, id: &str) -> Result<(), StoreError> {
        let alerted: Option<bool> = sqlx::query_scalar(
            "DELETE FROM release_retries WHERE deployment_id=? RETURNING alerted",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        if alerted == Some(true) {
            sqlx::query("DELETE FROM notification_items WHERE kind='deployment' AND resource=?")
                .bind(id)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }

    pub async fn release_responded(&self, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::clear_retry(&mut tx, id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Keep the latest target-confirmed offset and its Run event in the same transaction.
    /// A fresh manifest can move backwards if the target lost its partial archive.
    pub async fn record_transfer(
        &self,
        id: &str,
        digest: &str,
        update: RelayUpdate,
        message: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::release_allowed(&mut tx, id).await? {
            return Err(StoreError::Forbidden);
        }
        let run: String = sqlx::query_scalar(
            "SELECT run_id FROM run_releases WHERE deployment_id=? AND phase='transferring'",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        let changed = match update {
            RelayUpdate::Manifest { total, received } => {
                sqlx::query("INSERT INTO release_transfers(deployment_id,digest,total,confirmed,resumed_at,manifests)
                    VALUES(?,?,?,?,?,1) ON CONFLICT(deployment_id) DO UPDATE SET
                    confirmed=excluded.confirmed,resumed_at=excluded.confirmed,manifests=manifests+1,
                    estimate_ms=NULL,elapsed_ms=NULL,pass_estimate_ms=NULL,pass_elapsed_ms=NULL,remaining_ms=NULL,updated_at=CURRENT_TIMESTAMP
                    WHERE digest=excluded.digest AND total=excluded.total")
                    .bind(id).bind(digest).bind(total as i64).bind(received as i64).bind(received as i64)
                    .execute(&mut *tx).await?
            }
            RelayUpdate::Sending { offset, rtt_us, bytes_per_second, estimate_ms, remaining_ms } => {
                if estimate_ms == 0 || remaining_ms < estimate_ms || remaining_ms > i64::MAX as u64 {
                    return Err(StoreError::InvalidValue("transfer estimate".into()));
                }
                sqlx::query("UPDATE release_transfers SET rtt_us=?,bytes_per_second=?,estimate_ms=?,elapsed_ms=NULL,
                    pass_estimate_ms=coalesce(pass_estimate_ms,?),remaining_ms=?,updated_at=CURRENT_TIMESTAMP
                    WHERE deployment_id=? AND digest=? AND confirmed=? AND confirmed<total
                    AND (estimate_ms IS NULL OR elapsed_ms IS NOT NULL) AND (remaining_ms IS NULL OR remaining_ms=?)")
                    .bind(rtt_us as i64).bind(bytes_per_second as i64).bind(estimate_ms as i64).bind(remaining_ms as i64).bind(remaining_ms as i64)
                    .bind(id).bind(digest).bind(offset as i64).bind(remaining_ms as i64).execute(&mut *tx).await?
            }
            RelayUpdate::Confirmed { offset, end, elapsed_ms } => {
                sqlx::query("UPDATE release_transfers SET confirmed=?,elapsed_ms=?,remaining_ms=remaining_ms-estimate_ms,
                    pass_elapsed_ms=coalesce(pass_elapsed_ms,0)+?,updated_at=CURRENT_TIMESTAMP
                    WHERE deployment_id=? AND digest=? AND confirmed=? AND confirmed<? AND estimate_ms IS NOT NULL AND elapsed_ms IS NULL
                    AND (total=?)=(remaining_ms=estimate_ms)")
                    .bind(end as i64).bind(elapsed_ms as i64).bind(elapsed_ms as i64).bind(id).bind(digest).bind(offset as i64)
                    .bind(end as i64).bind(end as i64).execute(&mut *tx).await?
            }
        };
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        // The displayed offset can regress when the node loses its cache. Replaying
        // the same prefix must not postpone a stall alert or the transfer deadline.
        if !matches!(update, RelayUpdate::Sending { .. })
            && sqlx::query("UPDATE release_transfers SET high_water=confirmed WHERE deployment_id=? AND confirmed>high_water")
                .bind(id).execute(&mut *tx).await?.rows_affected() == 1
        {
            Self::clear_retry(&mut tx, id).await?;
        }
        sqlx::query(
            "INSERT INTO run_events(run_id,sequence,state,message)
            SELECT ?,coalesce(max(sequence),-1)+1,'Deploying',? FROM run_events WHERE run_id=?",
        )
        .bind(&run)
        .bind(message)
        .bind(&run)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn release_context(
        &self,
        reader: ReplayReader,
        run: &str,
        server: &str,
        admin_only: bool,
    ) -> Result<(ReleaseContext, super::ServerRecord), StoreError> {
        let mut tx = self.pool.begin().await?;
        let (delegated, repository) =
            release_scope(&mut tx, &reader, run, server, admin_only).await?;
        let target = Self::server_in(&mut tx, server).await?;
        tx.commit().await?;
        Ok((
            ReleaseContext {
                reader,
                run: run.into(),
                server: server.into(),
                delegated,
                digest_images: None,
                repository,
            },
            target,
        ))
    }

    pub async fn verify_release_preview(
        &self,
        context: &ReleaseContext,
        git_build: bool,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        context.verify(&mut tx).await?;
        let target = Self::server_in(&mut tx, &context.server).await?;
        if target.status != "ready"
            || target.role != "deploy"
            || target.host_key_confirmed != 1
            || (git_build
                && !target
                    .last_probe
                    .as_ref()
                    .is_some_and(|p| p["node"]["git_build"] == 1))
        {
            return Err(StoreError::InvalidTransition(
                "release target changed".into(),
            ));
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn bind_release_policy(
        &self,
        context: &ReleaseContext,
        digest: &str,
        require_approval: bool,
        git_build: bool,
    ) -> Result<ManagedRelease, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        context.verify(&mut tx).await?;
        let policy = ReleasePolicy {
            delegated: context.delegated,
            require_approval: require_approval || context.digest_images.is_some(),
            git_build,
            digest_images: context.digest_images.clone(),
        };
        Self::insert_release(
            &mut tx,
            &context.run,
            &context.server,
            digest,
            context.reader.actor(),
            policy,
        )
        .await?;
        let binding = Self::release_in(&mut tx, &context.run).await?;
        tx.commit().await?;
        Ok(binding)
    }

    pub async fn visible_release(
        &self,
        reader: &ReplayReader,
        run: &str,
    ) -> Result<ManagedRelease, StoreError> {
        let mut tx = self.pool.begin().await?;
        let operator = reader.operator(&mut tx).await?;
        let binding = Self::release_in(&mut tx, run).await?;
        if let Some(user) = operator.member() {
            check_run_server(&mut tx, run, user, Some(&binding.server_id), true).await?;
        }
        tx.commit().await?;
        Ok(binding)
    }

    #[cfg(test)]
    pub(super) async fn bind_release(
        &self,
        run: &str,
        server: &str,
        digest: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        self.bind_release_for(run, server, digest, actor, false, false)
            .await
    }

    #[cfg(test)]
    pub(super) async fn bind_release_for(
        &self,
        run: &str,
        server: &str,
        digest: &str,
        actor: &str,
        delegated: bool,
        require_approval: bool,
    ) -> Result<(), StoreError> {
        self.seed_release(
            run,
            server,
            digest,
            actor,
            ReleasePolicy {
                delegated,
                require_approval,
                git_build: false,
                digest_images: None,
            },
        )
        .await
    }

    #[cfg(test)]
    async fn seed_release(
        &self,
        run: &str,
        server: &str,
        digest: &str,
        actor: &str,
        policy: ReleasePolicy,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::insert_release(&mut tx, run, server, digest, actor, policy).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn insert_release(
        tx: &mut sqlx::SqliteConnection,
        run: &str,
        server: &str,
        digest: &str,
        actor: &str,
        policy: ReleasePolicy,
    ) -> Result<(), StoreError> {
        let ReleasePolicy {
            delegated,
            require_approval,
            git_build,
            digest_images,
        } = policy;
        let transport = if git_build {
            if delegated || !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND kind='human' AND is_superadmin=1)")
                .bind(actor).fetch_one(&mut *tx).await? { return Err(StoreError::Forbidden); }
            if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM server_probes WHERE server_id=? AND json_type(last_probe,'$.node.git_build')='integer' AND json_extract(last_probe,'$.node.git_build')=1)")
                .bind(server).fetch_one(&mut *tx).await? { return Err(StoreError::InvalidTransition("git_build_unavailable".into())); }
            "git-build"
        } else {
            "relay"
        };
        if delegated {
            check_run_server(tx, run, actor, Some(server), true).await?;
        }
        super::proxy::check_release(tx, server, run, Some(digest)).await?;
        let result = sqlx::query("INSERT OR IGNORE INTO run_releases(run_id, server_id, config_digest, delegated_by, require_approval,transport)
            SELECT r.id, s.id, ?, ?, ?, ? FROM runs r, servers s WHERE r.id = ? AND r.state IN ('Created','Queued','Planning','Working','Reviewing')
            AND NOT EXISTS(SELECT 1 FROM merge_intents WHERE run_id=r.id)
            AND NOT EXISTS(SELECT 1 FROM publication_intents WHERE run_id=r.id)
            AND s.id = ? AND s.role = 'deploy' AND s.status = 'ready' AND s.host_key_confirmed = 1")
            .bind(digest).bind(delegated.then_some(actor)).bind(require_approval).bind(transport).bind(run).bind(server).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidTransition(
                "release already bound or target not ready".into(),
            ));
        }
        if git_build {
            sqlx::query("INSERT INTO release_git_grants(run_id,actor) VALUES(?,?)")
                .bind(run)
                .bind(actor)
                .execute(&mut *tx)
                .await?;
        }
        let mut event = serde_json::json!({"event":"release.bound","actor":actor,"run_id":run,"server_id":server,"config_digest":digest,"require_approval":require_approval,"transport":transport});
        if let Some(images) = digest_images {
            event["digest_images"] = serde_json::json!(images);
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(event.to_string())
            .execute(&mut *tx)
            .await?;
        Ok(())
    }

    pub async fn release(&self, run: &str) -> Result<ManagedRelease, StoreError> {
        Self::release_in(&mut *self.pool.acquire().await?, run).await
    }

    async fn release_in(
        db: &mut sqlx::SqliteConnection,
        run: &str,
    ) -> Result<ManagedRelease, StoreError> {
        sqlx::query_as("SELECT * FROM run_releases WHERE run_id = ?")
            .bind(run)
            .fetch_optional(db)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// Only reuse an earlier confirmed snapshot from this target and repository.
    /// Freeze even a cold start: changing the base invalidates resume offsets.
    pub async fn pin_git_base(
        &self,
        id: &str,
        candidate: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::release_allowed(&mut tx, id).await? {
            return Err(StoreError::Forbidden);
        }
        sqlx::query("INSERT INTO release_git_sources(deployment_id,base)
            SELECT d.id,(SELECT prev.revision FROM deployments prev JOIN run_releases p ON p.deployment_id=prev.id
                JOIN runs r ON r.id=prev.run_id JOIN tasks t ON t.id=r.task_id JOIN release_transfers x ON x.deployment_id=prev.id
                JOIN release_git_sources src ON src.deployment_id=prev.id AND src.archive_digest IS NOT NULL
                WHERE prev.server_id=d.server_id AND t.repository_id=current_task.repository_id AND prev.revision=?
                AND prev.id<>d.id AND p.transport='git-build' AND p.phase='finished' AND x.confirmed=x.total LIMIT 1)
            FROM deployments d JOIN run_releases b ON b.deployment_id=d.id JOIN runs current_run ON current_run.id=d.run_id
            JOIN tasks current_task ON current_task.id=current_run.task_id
            WHERE d.id=? AND b.transport='git-build' AND b.phase='transferring' ON CONFLICT DO NOTHING")
            .bind(candidate).bind(id).execute(&mut *tx).await?;
        let base=sqlx::query_scalar("SELECT s.base FROM release_git_sources s JOIN run_releases b ON b.deployment_id=s.deployment_id
            WHERE b.deployment_id=? AND b.phase='transferring' AND b.transport='git-build'")
            .bind(id).fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        tx.commit().await?;
        Ok(base)
    }

    /// A complete bundle is not a receipt for the archive built from it.
    pub async fn confirm_git_archive(
        &self,
        id: &str,
        bundle: &str,
        archive: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::release_allowed(&mut tx, id).await? {
            return Err(StoreError::Forbidden);
        }
        let changed=sqlx::query("UPDATE release_git_sources SET archive_digest=?1
            WHERE deployment_id=?2 AND (archive_digest IS NULL OR archive_digest=?1)
            AND EXISTS(SELECT 1 FROM release_transfers t JOIN run_releases b ON b.deployment_id=t.deployment_id
              WHERE t.deployment_id=?2 AND b.phase='transferring' AND b.transport='git-build'
              AND t.digest=?3 AND t.total=t.confirmed)")
            .bind(archive).bind(id).bind(bundle).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn record_merge(
        tx: &mut Transaction<'_, Sqlite>,
        run: &str,
        revision: &str,
    ) -> Result<(), StoreError> {
        let binding: Option<(String, bool)> = sqlx::query_as(
            "SELECT server_id,require_approval FROM run_releases WHERE run_id=? AND phase='bound'",
        )
        .bind(run)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((server, held)) = binding else {
            return Self::transition_in(tx, run, RunState::Merged, &format!("merged {revision}"))
                .await;
        };
        let id = uuid::Uuid::now_v7().to_string();
        let phase = if held { "awaiting_approval" } else { "queued" };
        Self::transition_in(
            tx,
            run,
            RunState::Merged,
            &format!("merged {revision}; deployment {id} {phase}"),
        )
        .await?;
        sqlx::query("INSERT INTO deployments(id, run_id, server_id, revision, state, health) VALUES (?, ?, ?, ?, ?, 'pending')")
            .bind(&id).bind(run).bind(server).bind(revision).bind(phase).execute(&mut **tx).await?;
        if held {
            sqlx::query("INSERT INTO notification_items(kind,resource) VALUES('deployment',?)")
                .bind(&id)
                .execute(&mut **tx)
                .await?;
        }
        sqlx::query("UPDATE run_releases SET deployment_id=?, phase=? WHERE run_id=?")
            .bind(id)
            .bind(phase)
            .bind(run)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    pub async fn decide_release(
        &self,
        id: &str,
        session: &str,
        server: &str,
        revision: &str,
        approve: bool,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let binding: ManagedRelease = sqlx::query_as(
            "SELECT b.* FROM run_releases b JOIN deployments d ON b.deployment_id=d.id
             AND b.run_id=d.run_id AND b.server_id=d.server_id JOIN runs r ON r.id=b.run_id
             WHERE d.id=? AND d.server_id=? AND d.revision=? AND r.state='Merged'
             AND b.require_approval AND b.phase='awaiting_approval' AND d.state=b.phase",
        )
        .bind(id)
        .bind(server)
        .bind(revision)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        let run = &binding.run_id;
        if approve {
            if !Self::release_allowed(&mut tx, id).await? {
                return Err(StoreError::Forbidden);
            }
            // An old prompt must not roll a target back over newer work. A
            // rejected hold can still be retired even if the host is offline.
            if !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM servers WHERE id=?1 AND role='deploy' AND status='ready' AND host_key_confirmed=1)
                 AND NOT EXISTS(SELECT 1 FROM deployments WHERE server_id=?1 AND rowid>(SELECT rowid FROM deployments WHERE id=?2)
                 AND state NOT IN ('awaiting_approval','rejected'))",
            ).bind(server).bind(id).fetch_one(&mut *tx).await? {
                return Err(StoreError::Conflict);
            }
            super::proxy::check_release(&mut tx, server, run, Some(&binding.config_digest)).await?;
        }
        let event = if approve {
            "release.approved"
        } else {
            "release.rejected"
        };
        Self::resolve_release_in(&mut tx, id, &actor, event).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn resolve_release_in(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        actor: &str,
        event: &str,
    ) -> Result<(), StoreError> {
        let approved = event == "release.approved";
        sqlx::query(
            "UPDATE deployments SET state=?,health=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
        )
        .bind(if approved { "queued" } else { "rejected" })
        .bind(if approved { "pending" } else { "not_checked" })
        .bind(id)
        .execute(&mut **tx)
        .await?;
        sqlx::query("UPDATE run_releases SET phase=? WHERE deployment_id=?")
            .bind(if approved { "queued" } else { "finished" })
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("INSERT INTO run_events(run_id,sequence,state,message)
            SELECT d.run_id,(SELECT coalesce(max(sequence),-1)+1 FROM run_events WHERE run_id=d.run_id),'Merged',
            json_object('kind',?,'actor',?,'deployment_id',d.id,'server_id',d.server_id,'revision',d.revision)
            FROM deployments d JOIN runs r ON r.id=d.run_id WHERE d.id=? AND r.state='Merged'")
            .bind(event).bind(actor).bind(id).execute(&mut **tx).await?;
        sqlx::query("INSERT INTO audit_log(event) SELECT json_object('event',?,'actor',?,'run_id',d.run_id,
            'deployment_id',d.id,'server_id',d.server_id,'revision',d.revision,'config_digest',b.config_digest)
            FROM deployments d JOIN run_releases b ON b.deployment_id=d.id WHERE d.id=?")
            .bind(event).bind(actor).bind(id).execute(&mut **tx).await?;
        Ok(())
    }

    pub(super) async fn revoke_releases(
        tx: &mut Transaction<'_, Sqlite>,
        server: &str,
        user: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        // Regranting access cannot revive an old prompt or a queued decision.
        // Once execution starts the target's journal owns recovery instead.
        let pending: Vec<(String, String, bool)> = sqlx::query_as("SELECT b.deployment_id,b.phase,r.state='Deploying'
            FROM run_releases b JOIN runs r ON r.id=b.run_id
            WHERE b.server_id=? AND b.delegated_by=? AND b.phase IN ('awaiting_approval','queued','transferring')")
            .bind(server).bind(user).fetch_all(&mut **tx).await?;
        for (id, phase, deploying) in pending {
            if phase == "transferring" && !deploying {
                // A broken Run cannot transition to DeployFailed. Keep the
                // target reserved and deny the switch even after a regrant.
                sqlx::query("INSERT INTO interrupted_transfers VALUES(?) ON CONFLICT DO NOTHING")
                    .bind(&id)
                    .execute(&mut **tx)
                    .await?;
            } else if phase == "transferring" {
                Self::finish_release_in(
                    tx,
                    &id,
                    ReleaseOutcome::Failed,
                    "server_access_denied",
                    false,
                )
                .await?;
            } else {
                Self::resolve_release_in(tx, &id, actor, "release.revoked").await?;
            }
        }
        Ok(())
    }

    pub async fn pending_releases(&self) -> Result<Vec<ManagedRelease>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT b.* FROM run_releases b JOIN deployments d ON d.id=b.deployment_id
            JOIN runs run ON run.id=b.run_id AND run.state=CASE b.phase WHEN 'queued' THEN 'Merged' ELSE 'Deploying' END
            LEFT JOIN release_retries r ON r.deployment_id=d.id
            WHERE b.phase IN ('queued','executing','transferring') AND (r.retry_at IS NULL OR r.retry_at<=CURRENT_TIMESTAMP)
            AND (b.phase!='queued' OR NOT EXISTS (SELECT 1 FROM deployments active WHERE active.server_id=d.server_id AND active.state IN ('deploying','verifying')))
            ORDER BY d.rowid",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn start_release_plan(
        &self,
        id: &str,
        generations: &[String],
        port_block: bool,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::release_allowed(&mut tx, id).await? {
            return Err(StoreError::InvalidTransition("server_access_denied".into()));
        }
        let binding: ManagedRelease =
            sqlx::query_as("SELECT * FROM run_releases WHERE deployment_id=?")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if binding.transport == "git-build" && !sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT 1 FROM release_git_sources s JOIN release_transfers t USING(deployment_id)
             WHERE s.deployment_id=? AND s.archive_digest IS NOT NULL AND t.confirmed=t.total)"
        ).bind(id).fetch_one(&mut *tx).await? {
            return Err(StoreError::InvalidTransition("missing verified Git archive".into()));
        }
        super::proxy::check_release(
            &mut tx,
            &binding.server_id,
            &binding.run_id,
            Some(&binding.config_digest),
        )
        .await?;
        if !Self::proxy_generations_match(&mut tx, id, generations).await? {
            return Err(StoreError::InvalidTransition(
                "proxy approvals changed before switching".into(),
            ));
        }
        let updated = sqlx::query("UPDATE run_releases SET phase='executing',proxy_required=?,port_block=? WHERE deployment_id=? AND phase='transferring'")
            .bind(!generations.is_empty()).bind(port_block).bind(id).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Self::clear_retry(&mut tx, id).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn release_allowed(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM run_releases b JOIN runs r ON r.id=b.run_id
            WHERE b.deployment_id=? AND ((b.phase IN ('awaiting_approval','queued') AND r.state='Merged')
                OR (b.phase IN ('transferring','executing') AND r.state='Deploying'))
            AND NOT EXISTS(SELECT 1 FROM interrupted_transfers i WHERE i.deployment_id=b.deployment_id)
            AND (b.transport!='git-build' OR EXISTS(SELECT 1 FROM release_git_grants g JOIN users u ON u.id=g.actor
                WHERE g.run_id=b.run_id AND u.is_superadmin=1 AND u.kind='human'))
            AND (b.delegated_by IS NULL OR EXISTS(SELECT 1 FROM authorized_run_servers a
                WHERE a.user_id=b.delegated_by AND a.run_id=b.run_id AND a.server_id=b.server_id AND a.deploy)))")
            .bind(id).fetch_one(&mut **tx).await?)
    }

    pub async fn release_authorized(&self, id: &str) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::release_allowed(&mut tx, id).await
    }

    // Generations are unique, change on every approval mutation, and are
    // ordered by hostname just like proxy_routes(). Only compare opaque IDs.
    async fn proxy_generations_match(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        expected: &[String],
    ) -> Result<bool, StoreError> {
        let current: Vec<String> = sqlx::query_scalar("SELECT p.generation FROM proxy_hosts p JOIN deployments d ON p.deployment_id=d.id
            WHERE p.enabled AND d.server_id=(SELECT server_id FROM run_releases WHERE deployment_id=?) ORDER BY p.hostname")
            .bind(id).fetch_all(&mut **tx).await?;
        Ok(current == expected)
    }

    pub async fn proxy_verdict_allowed(
        &self,
        id: &str,
        expected: &[String],
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        Ok(!expected.is_empty() && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM run_releases WHERE deployment_id=? AND phase='executing' AND proxy_required)")
            .bind(id).fetch_one(&mut *tx).await? && Self::release_allowed(&mut tx,id).await?
            && Self::proxy_generations_match(&mut tx,id,expected).await?)
    }

    pub async fn finish_release(
        &self,
        id: &str,
        outcome: ReleaseOutcome,
        reason: &str,
    ) -> Result<(), StoreError> {
        self.reconcile_release(id, outcome, reason, false, None)
            .await
    }

    pub async fn reconcile_release(
        &self,
        id: &str,
        outcome: ReleaseOutcome,
        reason: &str,
        failed_during_deploy: bool,
        report: Option<PortReport>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(report) = report {
            let run: Option<String> = sqlx::query_scalar(
                "SELECT run_id FROM run_releases WHERE deployment_id=? AND phase='executing'",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(run) = run {
                sqlx::query("INSERT INTO release_port_reports(deployment_id,block,complete,exposed) VALUES(?,?,?,?)")
                    .bind(id).bind(report.block).bind(report.complete).bind(report.exposed).execute(&mut *tx).await?;
                if !report.complete || report.exposed != 0 {
                    let kind = if report.exposed != 0 {
                        "port_exposed"
                    } else {
                        "port_audit_incomplete"
                    };
                    let message =
                        serde_json::json!({"kind":kind,"deployment_id":id,"report":report});
                    sqlx::query("INSERT INTO run_events(run_id,sequence,state,message)
                        SELECT ?,coalesce(max(sequence),-1)+1,'Deploying',? FROM run_events WHERE run_id=?")
                        .bind(&run).bind(message.to_string()).bind(&run).execute(&mut *tx).await?;
                }
            }
        }
        Self::finish_release_in(&mut tx, id, outcome, reason, failed_during_deploy).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn finish_release_in(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        outcome: ReleaseOutcome,
        reason: &str,
        failed_during_deploy: bool,
    ) -> Result<(), StoreError> {
        let binding: ManagedRelease =
            sqlx::query_as("SELECT * FROM run_releases WHERE deployment_id=?")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        if binding.phase == "finished" {
            return Ok(());
        }
        if binding.phase != "executing"
            && !(binding.phase == "transferring" && outcome == ReleaseOutcome::Failed)
        {
            return Err(StoreError::Conflict);
        }
        let run = &binding.run_id;
        let interrupted = sqlx::query("DELETE FROM interrupted_transfers WHERE deployment_id=?")
            .bind(id)
            .execute(&mut **tx)
            .await?
            .rows_affected()
            == 1;
        let reason = if interrupted {
            "transfer stopped: unreadable Run state"
        } else {
            reason
        };
        Self::clear_retry(tx, id).await?;
        let (state, health) = match outcome {
            ReleaseOutcome::Healthy => ("succeeded", "healthy"),
            ReleaseOutcome::RolledBack => ("rolled_back", "failed"),
            _ => ("failed", "failed"),
        };
        let mut follow_up = None;
        if outcome == ReleaseOutcome::Failed {
            Self::transition_in(tx, run, RunState::DeployFailed, reason).await?;
            Self::transition_in(
                tx,
                run,
                RunState::NeedsHuman,
                "deployment did not complete; verify target",
            )
            .await?;
        } else {
            if outcome == ReleaseOutcome::Healthy || !failed_during_deploy {
                Self::transition_in(
                    tx,
                    run,
                    RunState::Verifying,
                    "node reported health check result",
                )
                .await?;
            }
            if outcome == ReleaseOutcome::Healthy {
                Self::transition_in(
                    tx,
                    run,
                    RunState::Succeeded,
                    "deployment health check passed",
                )
                .await?;
            } else {
                let failure = if failed_during_deploy {
                    RunState::DeployFailed
                } else {
                    RunState::VerifyFailed
                };
                Self::transition_in(tx, run, failure, reason).await?;
                Self::transition_in(tx, run, RunState::RollingBack, "node attempted rollback")
                    .await?;
                if outcome == ReleaseOutcome::RolledBack {
                    Self::transition_in(
                        tx,
                        run,
                        RunState::RolledBack,
                        "rollback health check passed",
                    )
                    .await?;
                } else {
                    Self::transition_in(
                        tx,
                        run,
                        RunState::NeedsHuman,
                        "rollback failed; inspect target",
                    )
                    .await?;
                }
            }
        }
        if outcome != ReleaseOutcome::Healthy {
            let task_id = uuid::Uuid::now_v7().to_string();
            sqlx::query("INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                SELECT ?,t.repository_id,'Investigate failed deployment',json_object('deployment_id',d.id,'run_id',r.id,'revision',d.revision,'server_id',d.server_id,'rollback_revision',d.rollback_revision,'result',?,'reason',?,'checkpoint_ref','refs/jewel/runs/'||r.id),'single','human_required',t.max_rework
                FROM deployments d JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id WHERE d.id=?")
                .bind(&task_id).bind(format!("{outcome:?}")).bind(reason).bind(id).execute(&mut **tx).await?;
            follow_up = Some(task_id);
        }
        sqlx::query(
            "UPDATE deployments SET state=?, health=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        )
        .bind(state)
        .bind(health)
        .bind(id)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE run_releases SET phase='finished', follow_up_task_id=? WHERE deployment_id=?",
        )
        .bind(follow_up)
        .bind(id)
        .execute(&mut **tx)
        .await?;
        if outcome == ReleaseOutcome::Healthy {
            super::proxy::check_release(tx, &binding.server_id, run, Some(&binding.config_digest))
                .await?;
            super::proxy::advance(tx, id, &binding.server_id).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CreatePullRequestInput, CreateReviewInput, CreateServerInput, CreateTaskInput,
        CreateUserInput,
    };

    async fn session_for(store: &Store, user: &str) -> Result<String, StoreError> {
        sqlx::query("INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES(?,'test',0)").bind(user).execute(store.pool()).await?;
        store.issue_password_session(user, "test").await
    }

    #[tokio::test]
    async fn digest_binding_rechecks_capabilities_and_commits_the_pair_with_approval(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-digest-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        sqlx::raw_sql(
            "UPDATE servers SET host_key_confirmed=1,status='ready';
            INSERT INTO runs(id,task_id,state) VALUES('new','task','Created');
            INSERT INTO server_probes(server_id,last_probe) VALUES('s','{}');",
        )
        .execute(store.pool())
        .await?;
        let session = session_for(&store, "admin").await?;
        let reader = as_admin(async { ReplayReader::capture(Some(&session)) }).await?;
        let (mut ctx, _) = store.release_context(reader, "new", "s", false).await?;
        let images = DigestImages {
            service: "web".into(),
            image: format!("host.test/a/b@sha256:{}", "a".repeat(64)),
            rollback_image: format!("host.test/a/b@sha256:{}", "b".repeat(64)),
        };
        ctx.require_digest(images.clone())?;
        assert!(store.verify_release_preview(&ctx, false).await.is_err());
        let capable = serde_json::json!({"node":{"compose_digest":1,"compose_preflight":1,"deployment_policy":1,"port_audit":1}});
        let probe = async |value: &serde_json::Value| {
            sqlx::query("UPDATE server_probes SET last_probe=? WHERE server_id='s'")
                .bind(value.to_string())
                .execute(store.pool())
                .await
        };
        probe(&capable).await?;
        store.verify_release_preview(&ctx, false).await?;
        for key in capable["node"].as_object().unwrap().keys() {
            let mut downgraded = capable.clone();
            downgraded["node"][key] = serde_json::json!(true);
            probe(&downgraded).await?;
            assert!(
                matches!(store.bind_release_policy(&ctx,"hash",false,false).await,
                Err(StoreError::InvalidTransition(code)) if code=="compose_digest_unavailable")
            );
        }
        probe(&capable).await?;
        sqlx::query("CREATE TRIGGER fail_digest BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'test'); END")
            .execute(store.pool()).await?;
        assert!(store
            .bind_release_policy(&ctx, "hash", false, false)
            .await
            .is_err());
        assert!(matches!(
            store.release("new").await,
            Err(StoreError::NotFound)
        ));
        sqlx::query("DROP TRIGGER fail_digest")
            .execute(store.pool())
            .await?;
        assert!(
            store
                .bind_release_policy(&ctx, "hash", false, false)
                .await?
                .require_approval
        );
        let row: String = sqlx::query_scalar("SELECT event FROM audit_log WHERE json_extract(event,'$.run_id')='new' AND json_extract(event,'$.event')='release.bound'")
            .fetch_one(store.pool()).await?;
        let event: serde_json::Value = serde_json::from_str(&row).unwrap();
        assert_eq!(event["digest_images"], serde_json::json!(images));
        assert_eq!(event["require_approval"], true);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn binding_rechecks_session_role_and_repository_after_waiting() -> Result<(), StoreError>
    {
        let path = std::env::temp_dir().join(format!("jewel-binding-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        sqlx::raw_sql(
            "UPDATE servers SET host_key_confirmed=1,status='ready';
            INSERT INTO runs(id,task_id,state) VALUES('new','task','Created');",
        )
        .execute(store.pool())
        .await?;
        let session = session_for(&store, "admin").await?;
        let other = store.issue_password_session("admin", "test").await?;
        let reader =
            async |token: &str| as_admin(async { ReplayReader::capture(Some(token)) }).await;
        let first = reader(&session).await?;
        let second = reader(&other).await?;
        let (context, _) = store
            .release_context(first.clone(), "new", "s", false)
            .await?;
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(crate::hash_token(&session))
            .execute(&mut *tx)
            .await?;
        let (bound, commit) = tokio::join!(
            store.bind_release_policy(&context, "digest", true, false),
            async {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                tx.commit().await
            }
        );
        commit?;
        assert!(matches!(bound, Err(StoreError::Forbidden)));
        assert!(matches!(
            store.verify_release_preview(&context, false).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.visible_release(&first, "one").await,
            Err(StoreError::Forbidden)
        ));
        store.visible_release(&second, "one").await?;
        let (context, _) = store
            .release_context(second.clone(), "new", "s", false)
            .await?;
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store
                .bind_release_policy(&context, "digest", true, false)
                .await,
            Err(StoreError::Forbidden)
        ));
        sqlx::raw_sql("UPDATE users SET is_superadmin=1 WHERE id='admin'; UPDATE repositories SET default_branch='topic'; UPDATE repositories SET default_branch='main';").execute(store.pool()).await?;
        assert!(
            matches!(store.bind_release_policy(&context,"digest",true,false).await,Err(StoreError::InvalidTransition(code)) if code=="release_preview_changed")
        );
        assert!(matches!(
            store.release("new").await,
            Err(StoreError::NotFound)
        ));
        let (fresh, _) = store.release_context(second, "new", "s", false).await?;
        assert!(
            store
                .bind_release_policy(&fresh, "digest", true, false)
                .await?
                .require_approval
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn manual_claim_rechecks_session_and_serializes_receipts() -> Result<(), StoreError> {
        use crate::{CreateDeploymentInput, DeploymentControl};
        let path = std::env::temp_dir().join(format!("jewel-manual-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        sqlx::query("UPDATE servers SET host_key_confirmed=1,status='ready'")
            .execute(store.pool())
            .await?;
        let revoked = session_for(&store, "admin").await?;
        let session = store.issue_password_session("admin", "test").await?;
        let item = as_admin(store.create_manual_deployment(
            &revoked,
            &CreateDeploymentInput {
                run_id: "one",
                server_id: "s",
                revision: "manual",
                health: "pending",
                rollback_revision: None,
            },
        ))
        .await?;
        let id = &item.id;
        let pin = as_admin(store.deployment_access(&revoked, id)).await?;
        let steps = ["publish".to_string()];
        let undo = ["restore".to_string()];
        let claim = async |token: &str| {
            as_admin(store.claim_manual_deployment(token, &pin, "custom", true, &steps, &undo))
                .await
        };
        assert!(matches!(claim(&session).await, Err(StoreError::Conflict)));
        assert!(matches!(
            as_admin(store.edit_manual_deployment(&session, id, "succeeded", None)).await,
            Err(StoreError::Conflict)
        ));
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE deployments SET state='failed' WHERE id='d1'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(crate::hash_token(&revoked))
            .execute(&mut *tx)
            .await?;
        let (lost, committed) = tokio::join!(claim(&revoked), async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tx.commit().await
        });
        committed?;
        assert!(matches!(lost, Err(StoreError::Forbidden)));
        assert!(matches!(
            store.claim_deployment(id).await,
            Err(StoreError::Conflict)
        ));
        sqlx::query("CREATE TRIGGER block_claim BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event'='deployment.claimed' BEGIN SELECT RAISE(ABORT,'fixture'); END").execute(store.pool()).await?;
        assert!(matches!(
            claim(&session).await,
            Err(StoreError::Database(_))
        ));
        assert_eq!(store.deployment(id).await?, item);
        sqlx::query("DROP TRIGGER block_claim")
            .execute(store.pool())
            .await?;
        let (a, b) = tokio::join!(claim(&session), claim(&session));
        let claimed = match (a, b) {
            (Ok(pin), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(pin)) => pin,
            _ => panic!("expected one exclusive claim"),
        };
        assert!(claimed.matches_plan("custom") && !claimed.matches_plan("wrong"));
        assert!(claimed.matches_completed(&steps, false) && claimed.matches_completed(&undo, true));
        assert!(!claimed.matches_completed(&[], false) && !claimed.matches_completed(&steps, true));
        assert!(matches!(
            as_admin(store.edit_manual_deployment(&session, id, "failed", None)).await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.claim_deployment("d2").await,
            Err(StoreError::Conflict)
        ));
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        for action in [
            DeploymentControl::Cancel,
            DeploymentControl::Renew,
            DeploymentControl::Status,
            DeploymentControl::Inspect,
        ] {
            assert!(matches!(
                as_admin(store.authorize_deployment_control(&session, &claimed, action)).await,
                Err(StoreError::Forbidden)
            ));
        }
        let record = async |state: &str| {
            as_admin(store.deployment_receipt(&session, &claimed, Some(state))).await
        };
        assert!(matches!(record("failed").await, Err(StoreError::Forbidden)));
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        assert_eq!(record("rolled_back").await?.state, "rolled_back");
        assert_eq!(record("rolled_back").await?.state, "rolled_back");
        for stale in ["deploying", "failed", "succeeded"] {
            assert!(matches!(record(stale).await, Err(StoreError::Conflict)));
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event->>'$.deployment_id'=?"
            )
            .bind(id)
            .fetch_one(store.pool())
            .await?,
            3
        );
        store.claim_deployment("d2").await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn interrupted_release_holds_queue_until_audited_inspection() -> Result<(), StoreError> {
        let path =
            std::env::temp_dir().join(format!("jewel-inspection-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        store.start_release_plan("d1", &[], false).await?;
        sqlx::query("UPDATE runs SET state='broken' WHERE id='one'")
            .execute(store.pool())
            .await?;
        assert!(!store.release_authorized("d1").await?);
        assert!(store.pending_releases().await?.is_empty());
        assert!(matches!(
            store.hold_interrupted_release("d1", 2, 1).await,
            Err(StoreError::CorruptRunState)
        ));
        assert!(matches!(
            store
                .finish_release("d1", ReleaseOutcome::Healthy, "late")
                .await,
            Err(StoreError::CorruptRunState)
        ));
        assert!(matches!(
            store.claim_deployment("d2").await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.release("one").await?.phase, "executing");
        sqlx::query("UPDATE runs SET state='Deploying' WHERE id='one'")
            .execute(store.pool())
            .await?;
        let pending = store.pending_releases().await?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].phase, "executing");
        assert!(store.start_release_plan("d1", &[], false).await.is_err());
        store.defer_release("d1").await?;
        sqlx::query("UPDATE release_retries SET since=datetime('now','-6 minutes')")
            .execute(store.pool())
            .await?;
        store.defer_release("d1").await?;
        let alert = store
            .notifications("admin", 1, 10, true)
            .await?
            .items
            .remove(0);
        let (a, b) = tokio::join!(
            store.hold_interrupted_release("d1", 2, 1),
            store.hold_interrupted_release("d1", 2, 1)
        );
        a?;
        b?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        store.defer_release("d1").await?;
        assert!(store
            .finish_release("d1", ReleaseOutcome::Healthy, "late")
            .await
            .is_err());
        assert_eq!(store.run_events("one").await?.len(), 1);
        let counts = store.activity_counts().await?;
        assert_eq!(
            (
                counts.interrupted_releases,
                counts.retrying_releases,
                counts.finished
            ),
            (1, 0, 0)
        );
        let pending = store
            .notifications("admin", 1, 10, true)
            .await?
            .items
            .remove(0);
        assert_ne!(alert.id, pending.id);
        assert_eq!(pending.state, "release_interrupted");
        assert_eq!(store.notifications("op", 1, 10, true).await?.total, 0);
        let session = session_for(&store, "admin").await?;
        let op = session_for(&store, "op").await?;
        let expired = store.issue_password_session("admin", "test").await?;
        store.revoke_session(&expired).await?;
        crate::with_request_actor("op".into(), async {
            assert!(matches!(
                store
                    .close_interrupted_release("d1", &op, "s", "a", "checked")
                    .await,
                Err(StoreError::Forbidden)
            ));
        })
        .await;
        crate::with_request_actor("admin".into(), async {
            assert!(matches!(
                store
                    .close_interrupted_release("d1", &expired, "s", "a", "checked")
                    .await,
                Err(StoreError::Forbidden)
            ));

            for (server, revision, reason) in [
                ("wrong", "a", "checked"),
                ("s", "b", "checked"),
                ("s", "a", " "),
            ] {
                assert!(store
                    .close_interrupted_release("d1", &session, server, revision, reason)
                    .await
                    .is_err());
            }
            assert_eq!(store.release("one").await?.phase, "inspection");
            assert!(store.pending_releases().await?.is_empty());
            assert!(matches!(
                store.claim_deployment("d2").await,
                Err(StoreError::Conflict)
            ));
            let close = || {
                store.close_interrupted_release("d1", &session, "s", "a", "verified old revision")
            };
            let (a, b) = tokio::join!(close(), close());
            assert!(matches!(
                (a, b),
                (Ok(()), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(()))
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        assert_eq!(store.run("one").await?.state, "NeedsHuman");
        assert_eq!(store.tasks().await?.len(), 2);
        assert_eq!(store.deployment("d1").await?.state, "failed");
        assert_eq!(store.activity_counts().await?.interrupted_releases, 0);
        assert_eq!(
            store.notifications("admin", 1, 10, true).await?.items[0].state,
            "failed"
        );
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log WHERE json_extract(event,'$.event')='release.inspected' AND json_extract(event,'$.actor')='admin'").fetch_one(store.pool()).await?,1);
        assert_eq!(store.pending_releases().await?[0].run_id, "two");
        store.claim_deployment("d2").await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    async fn release_queue(path: &std::path::Path) -> Result<Store, StoreError> {
        let store = Store::connect(path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,kind,is_superadmin) VALUES
            ('admin','admin','Admin','human',1),('op','op','Operator','human',0);
            INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('repo','admin','app','main','private');
            INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                VALUES('task','repo','App','','single','human_required',2);
            INSERT INTO servers(id,name,host,port,user,role,region) VALUES('s','deploy','localhost',22,'user','deploy','local');
            INSERT INTO runs(id,task_id,state) VALUES('one','task','Deploying'),('two','task','Merged');
            INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES
                ('d1','one','s','a','deploying','pending'),('d2','two','s','b','queued','pending');
            INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase) VALUES
                ('one','s','d1','digest','transferring'),('two','s','d2','digest','queued');")
            .execute(store.pool()).await?;
        Ok(store)
    }

    #[tokio::test]
    async fn archive_expiry_fences_reuse_and_keeps_git_evidence() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-archive-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        let tar = "a".repeat(64);
        let bundle = "b".repeat(64);
        let receipt = store.begin_release_archive("d1", &tar).await?;
        assert!(store.begin_release_archive("d2", &tar).await.is_err());
        assert!(store.begin_release_archive("d1", &bundle).await.is_err());
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(receipt, store.begin_release_archive("d1", &tar).await?);
        assert_eq!(store.activity_counts().await?.release_archive_receipts, 1);
        sqlx::raw_sql(
            "UPDATE run_releases SET transport='git-build' WHERE deployment_id='d1';
            INSERT INTO release_git_grants(run_id,actor) VALUES('one','admin');",
        )
        .execute(store.pool())
        .await?;
        store.pin_git_base("d1", None).await?;
        store
            .record_transfer(
                "d1",
                &bundle,
                RelayUpdate::Manifest {
                    total: 42,
                    received: 42,
                },
                "test",
            )
            .await?;
        store.confirm_git_archive("d1", &bundle, &tar).await?;
        store.start_release_plan("d1", &[], false).await?;
        store
            .finish_release("d1", ReleaseOutcome::RolledBack, "test")
            .await?;
        assert!(store.expired_release_archives(1).await?.is_empty());
        sqlx::query("UPDATE deployments SET updated_at=datetime('now','-31 days') WHERE id='d1'")
            .execute(store.pool())
            .await?;
        assert!(store.expired_release_archives(0).await?.is_empty());
        assert!(store.expired_release_archives(32).await?.is_empty());
        let item = store.expired_release_archives(30).await?.remove(0);
        assert_eq!(item.digest, tar);
        assert_eq!(item.receipt, receipt);
        store.claim_deployment("d2").await?;
        let newer = store.begin_release_archive("d2", &tar).await?;
        assert_ne!(newer, receipt);
        store
            .record_transfer(
                "d2",
                &tar,
                RelayUpdate::Manifest {
                    total: 42,
                    received: 0,
                },
                "test",
            )
            .await?;
        assert!(!store.check_release_archive(&item, 30).await?);
        store
            .finish_release("d2", ReleaseOutcome::Failed, "lost transfer")
            .await?;
        assert!(store.expired_release_archives(30).await?.is_empty());
        sqlx::query("UPDATE deployments SET updated_at=datetime('now','-31 days') WHERE id='d2'")
            .execute(store.pool())
            .await?;
        assert_eq!(store.expired_release_archives(30).await?.len(), 2);
        assert!(store.check_release_archive(&item, 30).await?);
        assert!(store
            .retire_release_archive(&item, "unknown")
            .await
            .is_err());
        // Retire a failed transfer first. It must not become a legacy execution
        // failure and pin the other deployment with the same digest.
        let failed = store
            .expired_release_archives(30)
            .await?
            .into_iter()
            .find(|a| a.receipt == newer)
            .unwrap();
        store.retire_release_archive(&failed, "superseded").await?;
        assert_eq!(
            store.expired_release_archives(30).await?.as_slice(),
            std::slice::from_ref(&item)
        );
        store.retire_release_archive(&item, "removed").await?;
        assert!(!store.check_release_archive(&item, 30).await?);
        assert_eq!(store.activity_counts().await?.release_archive_receipts, 0);
        assert_eq!(sqlx::query_as::<_,(String,String)>("SELECT t.digest,g.archive_digest FROM release_transfers t JOIN release_git_sources g USING(deployment_id) WHERE deployment_id='d1'").fetch_one(store.pool()).await?,(bundle,tar));
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn archive_pins_include_distinct_successes_proxy_rollback_and_unresolved_execution(
    ) -> Result<(), StoreError> {
        let path =
            std::env::temp_dir().join(format!("jewel-archive-pins-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        store.begin_release_archive("d1", &"a".repeat(64)).await?;
        store.start_release_plan("d1", &[], false).await?;
        store
            .finish_release("d1", ReleaseOutcome::Failed, "unknown host state")
            .await?;
        sqlx::raw_sql("UPDATE deployments SET updated_at=datetime('now','-31 days');
            UPDATE run_releases SET phase='finished' WHERE deployment_id='d2';
            UPDATE deployments SET state='succeeded' WHERE id='d2';
            INSERT INTO runs(id,task_id,state) VALUES('three','task','Succeeded'),('four','task','Succeeded');
            INSERT INTO deployments(id,run_id,server_id,revision,state,health) VALUES
                ('d3','three','s','b','succeeded','healthy'),('d4','four','s','c','succeeded','healthy');
            INSERT INTO run_releases(run_id,server_id,deployment_id,config_digest,phase) VALUES
                ('three','s','d3','digest','finished'),('four','s','d4','digest','finished');").execute(store.pool()).await?;
        assert!(store.expired_release_archives(30).await?.is_empty());
        sqlx::raw_sql(
            "UPDATE deployments SET state='succeeded' WHERE id='d1';
            UPDATE runs SET state='Succeeded' WHERE id='one';
            UPDATE deployments SET revision='b' WHERE id='d4';",
        )
        .execute(store.pool())
        .await?;
        assert!(store.expired_release_archives(30).await?.is_empty());
        sqlx::query("UPDATE deployments SET revision='c' WHERE id='d4'")
            .execute(store.pool())
            .await?;
        let item = store.expired_release_archives(30).await?.remove(0);
        for sql in ["UPDATE deployments SET rollback_revision='a' WHERE id='d4'",
            "UPDATE deployments SET rollback_revision=NULL; INSERT INTO proxy_hosts(hostname,deployment_id,port,source,enabled,generation) VALUES('test.invalid','d1',8080,'none',0,'generation')",
            "DELETE FROM proxy_hosts; UPDATE deployments SET state='deploying',rollback_revision='a' WHERE id='d2'; UPDATE run_releases SET phase='inspection' WHERE deployment_id='d2'"] {
            sqlx::raw_sql(sql).execute(store.pool()).await?;
            assert!(!store.check_release_archive(&item,30).await?);
        }
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn image_retention_counts_distinct_revisions_and_keeps_rollback_targets(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-pins-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        sqlx::raw_sql(
            "UPDATE deployments SET state='succeeded',rollback_revision='previous' WHERE id='d1';
             UPDATE run_releases SET phase='finished' WHERE deployment_id='d1';
             UPDATE deployments SET rollback_revision='staged' WHERE id='d2';
             INSERT INTO deployments(id,run_id,server_id,revision,state,health,rollback_revision) VALUES
                ('expired','one','s','expired','succeeded','healthy',NULL),
                ('domain','one','s','routed','succeeded','healthy','fallback'),
                ('manual','one','s','manual','succeeded','healthy',NULL),
                ('repeat','one','s','latest','succeeded','healthy',NULL),
                ('again','one','s','latest','succeeded','healthy','previous-manual');
             INSERT INTO proxy_hosts(hostname,deployment_id,port,source,enabled,generation)
                VALUES('app.test','domain',8080,'none',0,'generation');",
        )
        .execute(store.pool())
        .await?;
        for state in ["queued", "awaiting_approval", "deploying", "verifying"] {
            sqlx::query("UPDATE deployments SET state=? WHERE id='d2'")
                .bind(state)
                .execute(store.pool())
                .await?;
            let mut pins = store.protected_revisions("s", 1).await?;
            pins.sort();
            assert_eq!(
                pins,
                [
                    "a",
                    "b",
                    "fallback",
                    "latest",
                    "manual",
                    "previous",
                    "previous-manual",
                    "routed",
                    "staged"
                ]
            );
        }
        sqlx::raw_sql(
            "DELETE FROM proxy_hosts; UPDATE deployments SET state='rolled_back' WHERE id='d2';",
        )
        .execute(store.pool())
        .await?;
        let mut pins = store.protected_revisions("s", 3).await?;
        pins.sort();
        assert_eq!(
            pins,
            [
                "a",
                "latest",
                "manual",
                "previous",
                "previous-manual",
                "routed"
            ]
        );
        assert!(store.protected_revisions("other", 100).await?.is_empty());
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn legacy_bindings_stay_on_relay_and_git_bases_are_scoped() -> Result<(), StoreError> {
        let path =
            std::env::temp_dir().join(format!("jewel-release-scope-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        sqlx::raw_sql(
            "DROP TRIGGER revoke_git_delivery; DROP TABLE release_git_grants;
            DROP TABLE release_git_sources; ALTER TABLE run_releases DROP COLUMN transport;
            ALTER TABLE run_releases DROP COLUMN proxy_required;
            ALTER TABLE run_releases DROP COLUMN port_block;",
        )
        .execute(store.pool())
        .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.release("one").await?.transport, "relay");
        assert!(!store.release("one").await?.proxy_required);
        assert_eq!(store.release("one").await?.port_block, None);
        assert_eq!(store.release("two").await?.transport, "relay");
        sqlx::raw_sql("INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('other','admin','other','main','private');
            INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                VALUES('other','other','Other','','single','human_required',2);
            INSERT INTO servers(id,name,host,port,user,role,region) VALUES('alt','alternate','alternate',22,'user','deploy','local');
            UPDATE run_releases SET transport='git-build';
            INSERT INTO release_git_grants(run_id,actor) VALUES('one','admin');
            UPDATE deployments SET state='succeeded' WHERE id='d2';
            UPDATE run_releases SET phase='finished' WHERE deployment_id='d2';
            INSERT INTO release_transfers(deployment_id,digest,total,confirmed,resumed_at,manifests) VALUES('d2','other',42,42,0,1);
            INSERT INTO release_git_sources(deployment_id) VALUES('d2');")
            .execute(store.pool()).await?;
        // A completed transfer alone, a different server, and a different
        // repository on the same host are all ineligible, even for the same oid.
        for change in [
            "SELECT 1",
            "UPDATE release_git_sources SET archive_digest=lower(hex(randomblob(32))) WHERE deployment_id='d2';
             UPDATE deployments SET server_id='alt' WHERE id='d2'; UPDATE run_releases SET server_id='alt' WHERE run_id='two'",
            "UPDATE deployments SET server_id='s' WHERE id='d2'; UPDATE run_releases SET server_id='s' WHERE run_id='two';
             UPDATE runs SET task_id='other' WHERE id='two'",
        ] {
            sqlx::query("DELETE FROM release_git_sources WHERE deployment_id='d1'").execute(store.pool()).await?;
            sqlx::raw_sql(change).execute(store.pool()).await?;
            assert_eq!(store.pin_git_base("d1",Some("b")).await?,None);
        }
        sqlx::query("UPDATE runs SET task_id='task' WHERE id='two'")
            .execute(store.pool())
            .await?;
        assert_eq!(store.pin_git_base("d1", Some("b")).await?, None);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn git_delivery_requires_live_authority_and_freezes_the_confirmed_base(
    ) -> Result<(), StoreError> {
        let path =
            std::env::temp_dir().join(format!("jewel-git-release-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        assert_eq!(store.release("one").await?.transport, "relay");
        sqlx::raw_sql("UPDATE servers SET host_key_confirmed=1,status='ready';
            INSERT INTO runs(id,task_id,state) VALUES('next','task','Created');
            INSERT INTO server_probes(server_id,last_probe) VALUES('s','{\"node\":{\"git_build\":true}}');")
            .execute(store.pool()).await?;
        let bind = |actor| {
            store.seed_release(
                "next",
                "s",
                "digest",
                actor,
                ReleasePolicy {
                    git_build: true,
                    ..Default::default()
                },
            )
        };
        assert!(matches!(bind("op").await, Err(StoreError::Forbidden)));
        assert!(matches!(
            bind("admin").await,
            Err(StoreError::InvalidTransition(_))
        ));
        sqlx::query("UPDATE server_probes SET last_probe='{\"node\":{\"git_build\":1}}'")
            .execute(store.pool())
            .await?;
        bind("admin").await?;
        let mut tx = store.pool.begin().await?;
        sqlx::raw_sql("UPDATE runs SET state='Merging' WHERE id='next';
            UPDATE deployments SET state='succeeded' WHERE id='d1';
            UPDATE run_releases SET phase='finished',transport='git-build' WHERE deployment_id='d1';
            INSERT INTO release_git_sources(deployment_id,archive_digest) VALUES('d1',lower(hex(randomblob(32))));
            INSERT INTO release_transfers(deployment_id,digest,total,confirmed,resumed_at,manifests) VALUES('d1','first',42,42,0,1);")
            .execute(&mut *tx).await?;
        Store::record_merge(&mut tx, "next", "c").await?;
        tx.commit().await?;
        let id = store.release("next").await?.deployment_id.unwrap();
        store.claim_deployment(&id).await?;
        assert_eq!(
            store.pin_git_base(&id, Some("a")).await?.as_deref(),
            Some("a")
        );
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.pin_git_base(&id, None).await?.as_deref(), Some("a"));
        assert_eq!(
            store
                .visible_deployment(&id, None)
                .await?
                .transport
                .as_deref(),
            Some("git-build")
        );
        let manifest = || {
            store.record_transfer(
                &id,
                "bundle",
                RelayUpdate::Manifest {
                    total: 10,
                    received: 0,
                },
                "begin",
            )
        };
        manifest().await?;
        let archive = "f".repeat(64);
        assert!(matches!(
            store.confirm_git_archive(&id, "bundle", &archive).await,
            Err(StoreError::Conflict)
        ));
        store
            .record_transfer(
                &id,
                "bundle",
                RelayUpdate::Manifest {
                    total: 10,
                    received: 10,
                },
                "reused",
            )
            .await?;
        assert!(matches!(
            store.start_release_plan(&id, &[], false).await,
            Err(StoreError::InvalidTransition(_))
        ));
        assert!(matches!(
            store.confirm_git_archive(&id, "different", &archive).await,
            Err(StoreError::Conflict)
        ));
        store.confirm_git_archive(&id, "bundle", &archive).await?;
        assert!(matches!(
            store
                .confirm_git_archive(&id, "bundle", &"e".repeat(64))
                .await,
            Err(StoreError::Conflict)
        ));
        sqlx::raw_sql("UPDATE users SET is_superadmin=0 WHERE id='admin';UPDATE users SET is_superadmin=1 WHERE id='admin';").execute(store.pool()).await?;
        assert!(!store.release_authorized(&id).await?);
        assert!(matches!(manifest().await, Err(StoreError::Forbidden)));
        assert!(matches!(
            store.start_release_plan(&id, &[], false).await,
            Err(StoreError::InvalidTransition(_))
        ));
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn approval_is_durable_version_bound_and_single_use() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-approval-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        sqlx::raw_sql("UPDATE servers SET host_key_confirmed=1,status='ready';
            UPDATE deployments SET state='succeeded' WHERE id='d1';
            UPDATE run_releases SET phase='finished' WHERE deployment_id='d1';
            INSERT INTO runs(id,task_id,state) VALUES('old','task','Created'),('new','task','Created');")
            .execute(store.pool()).await?;
        for run in ["old", "new"] {
            store
                .bind_release_for(run, "s", "digest", "admin", false, true)
                .await?;
            let mut tx = store.pool.begin().await?;
            sqlx::query("UPDATE runs SET state='Merging' WHERE id=?")
                .bind(run)
                .execute(&mut *tx)
                .await?;
            Store::record_merge(&mut tx, run, run).await?;
            tx.commit().await?;
        }
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let old = store.release("old").await?.deployment_id.unwrap();
        let new = store.release("new").await?.deployment_id.unwrap();
        assert_eq!(store.pending_releases().await?.len(), 1);
        assert_eq!(store.notifications("admin", 1, 10, true).await?.unread, 2);
        assert!(store
            .protected_revisions("s", 2)
            .await?
            .iter()
            .any(|r| r == "old"));
        assert!(store.claim_deployment(&new).await.is_err());
        assert!(store.update_deployment_state(&new, "queued").await.is_err());
        let session = session_for(&store, "admin").await?;
        let op = session_for(&store, "op").await?;
        let expired = store.issue_password_session("admin", "test").await?;
        store.revoke_session(&expired).await?;
        crate::with_request_actor("op".into(), async {
            assert!(matches!(
                store.decide_release(&new, &op, "s", "new", true).await,
                Err(StoreError::Forbidden)
            ));
        })
        .await;
        crate::with_request_actor("admin".into(), async {
            assert!(matches!(
                store.decide_release(&new, &expired, "s", "new", true).await,
                Err(StoreError::Forbidden)
            ));

            for (server, revision) in [("wrong", "new"), ("s", "old")] {
                assert!(matches!(
                    store
                        .decide_release(&new, &session, server, revision, true)
                        .await,
                    Err(StoreError::Conflict)
                ));
            }
            assert_eq!(store.deployment(&new).await?.state, "awaiting_approval");
            let approve = || store.decide_release(&new, &session, "s", "new", true);
            let (a, b) = tokio::join!(approve(), approve());
            assert!(matches!(
                (a, b),
                (Ok(()), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(()))
            ));
            assert_eq!(store.pending_releases().await?.len(), 2);
            assert!(matches!(
                store.decide_release(&old, &session, "s", "old", true).await,
                Err(StoreError::Conflict)
            ));
            store
                .decide_release(&old, &session, "s", "old", false)
                .await?;
            Ok::<_, StoreError>(())
        })
        .await?;
        assert_eq!(store.run("old").await?.state, "Merged");
        let rejected = store.deployment(&old).await?;
        assert_eq!(rejected.state, "rejected");
        assert_eq!(rejected.health, "not_checked");
        assert!(store.claim_deployment(&old).await.is_err());
        assert_eq!(store.notifications("admin", 1, 10, false).await?.total, 0);
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log WHERE json_extract(event,'$.event') IN ('release.approved','release.rejected')").fetch_one(store.pool()).await?,2);
        let claimed = store.claim_deployment(&new).await?;
        assert_eq!(claimed.rollback_revision.as_deref(), Some("a"));
        assert_eq!(store.run("new").await?.state, "Deploying");
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn restoring_deploy_access_cannot_revive_old_approvals() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-revoke-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        sqlx::raw_sql("INSERT INTO auth_accounts(user_id,password_hash) VALUES('op','test');
            UPDATE repositories SET owner='op'; UPDATE servers SET host_key_confirmed=1,status='ready';
            UPDATE run_releases SET delegated_by='op';
            INSERT INTO runs(id,task_id,state) VALUES('held','task','Created');").execute(store.pool()).await?;
        sqlx::query("INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('admin','test',0)").execute(store.pool()).await?;
        let session = store.issue_password_session("admin", "test").await?;
        let grant = |deploy| crate::ServerGrant {
            user_id: "op".into(),
            deploy,
            ..Default::default()
        };
        let assign = async |deploy| {
            crate::with_request_actor(
                "admin".into(),
                store.set_server_grant("s", &session, &grant(deploy), None),
            )
            .await
        };
        assign(true).await?;
        store
            .bind_release_for("held", "s", "digest", "op", true, true)
            .await?;
        let mut tx = store.pool.begin().await?;
        sqlx::query("UPDATE runs SET state='Merging' WHERE id='held'")
            .execute(&mut *tx)
            .await?;
        Store::record_merge(&mut tx, "held", "revision").await?;
        tx.commit().await?;
        let id = store.release("held").await?.deployment_id.unwrap();
        assign(false).await?;
        assign(true).await?;
        assert!(matches!(
            crate::with_request_actor(
                "admin".into(),
                store.decide_release(&id, &session, "s", "revision", true)
            )
            .await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(store.deployment(&id).await?.state, "rejected");
        assert_eq!(store.deployment("d2").await?.state, "rejected");
        assert_eq!(store.deployment("d1").await?.state, "failed");
        assert_eq!(store.run("one").await?.state, "NeedsHuman");
        assert!(store.release("one").await?.follow_up_task_id.is_some());
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log WHERE event->>'$.event'='release.revoked' AND event->>'$.actor'='admin'").fetch_one(store.pool()).await?,2);
        assert!(store.start_release_plan("d1", &[], false).await.is_err());
        assert!(store.pending_releases().await?.is_empty());
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn damaged_transfer_survives_restart_without_restarting_the_plan(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-transfer-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        assert!(store.release_authorized("d1").await?);
        sqlx::raw_sql("UPDATE runs SET state=CAST('Deploying' AS BLOB) WHERE id='one';
            UPDATE run_releases SET delegated_by='op';
            UPDATE repositories SET owner='op';
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('op','test',0);
            UPDATE servers SET host_key_confirmed=1,status='ready';").execute(store.pool()).await?;
        let session = session_for(&store, "admin").await?;
        for deploy in [true, false, true] {
            let grant = crate::ServerGrant {
                user_id: "op".into(),
                deploy,
                ..Default::default()
            };
            as_admin(store.set_server_grant("s", &session, &grant, None)).await?;
        }
        assert_eq!(store.deployment("d2").await?.state, "rejected");
        assert_eq!(store.deployment("d1").await?.state, "deploying");
        assert!(!store.release_authorized("d1").await?);
        assert!(store.pending_releases().await?.is_empty());
        assert!(store.start_release_plan("d1", &[], false).await.is_err());
        assert!(matches!(
            store
                .finish_release("d1", ReleaseOutcome::Failed, "test")
                .await,
            Err(StoreError::CorruptRunState)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM run_events WHERE run_id='one'")
                .fetch_one(store.pool())
                .await?,
            0
        );
        sqlx::query("UPDATE runs SET state='Deploying' WHERE id='one'")
            .execute(store.pool())
            .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        assert_eq!(store.pending_releases().await?[0].run_id, "one");
        assert!(!store.release_authorized("d1").await?);
        assert!(store.start_release_plan("d1", &[], false).await.is_err());
        store
            .finish_release("d1", ReleaseOutcome::Failed, "server_access_denied")
            .await?;
        assert_eq!(store.run("one").await?.state, "NeedsHuman");
        assert_eq!(store.deployment("d1").await?.state, "failed");
        assert!(store.pending_releases().await?.is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM interrupted_transfers")
                .fetch_one(store.pool())
                .await?,
            0
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn transfer_timing_counts_receipts_once_and_resets_after_reconnect(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-timing-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        let manifest = |received| RelayUpdate::Manifest {
            total: 100,
            received,
        };
        let send = |offset, estimate_ms, remaining_ms| RelayUpdate::Sending {
            offset,
            estimate_ms,
            remaining_ms,
            rtt_us: 100,
            bytes_per_second: 5000,
        };
        let ack = |offset, end, elapsed_ms| RelayUpdate::Confirmed {
            offset,
            end,
            elapsed_ms,
        };
        store
            .record_transfer("d1", "sha", manifest(10), "resume")
            .await?;
        store
            .record_transfer("d1", "sha", send(10, 45, 60), "one")
            .await?;
        assert!(store
            .record_transfer("d1", "sha", ack(10, 100, 2), "premature")
            .await
            .is_err());
        store
            .record_transfer("d1", "sha", ack(10, 80, 53), "receipt")
            .await?;
        assert!(store
            .record_transfer("d1", "sha", ack(10, 80, 53), "duplicate")
            .await
            .is_err());
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let p = store
            .visible_deployment("d1", None)
            .await?
            .transfer
            .unwrap();
        assert_eq!(
            (p.pass_estimate_ms, p.pass_elapsed_ms, p.remaining_ms),
            (Some(60), Some(53), Some(15))
        );
        assert!(store
            .record_transfer("d1", "sha", send(80, 15, 16), "wrong")
            .await
            .is_err());
        store
            .record_transfer("d1", "sha", send(80, 15, 15), "two")
            .await?;
        store
            .record_transfer("d1", "sha", ack(80, 100, 12), "done")
            .await?;
        let p = store
            .visible_deployment("d1", None)
            .await?
            .transfer
            .unwrap();
        assert_eq!(
            (p.pass_estimate_ms, p.pass_elapsed_ms, p.remaining_ms),
            (Some(60), Some(65), Some(0))
        );
        store
            .record_transfer("d1", "sha", manifest(100), "verified")
            .await?;
        let p = store
            .visible_deployment("d1", None)
            .await?
            .transfer
            .unwrap();
        assert_eq!(
            (p.pass_estimate_ms, p.pass_elapsed_ms, p.remaining_ms),
            (None, None, None)
        );
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn stalled_release_alerts_survive_restart_and_only_expire_before_execution(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-retry-{}.db", uuid::Uuid::now_v7()));
        let store = release_queue(&path).await?;
        let manifest = |received| RelayUpdate::Manifest {
            total: 100,
            received,
        };
        store.defer_release("d1").await?;
        store
            .record_transfer("d1", "sha", manifest(0), "empty")
            .await?;
        assert!(store.visible_deployment("d1", None).await?.retry.is_some());
        store
            .record_transfer("d1", "sha", manifest(20), "start")
            .await?;
        assert!(store.visible_deployment("d1", None).await?.retry.is_none());
        store.defer_release("d1").await?;
        assert_eq!(store.activity_counts().await?.retrying_releases, 1);
        assert!(
            !store
                .visible_deployment("d1", None)
                .await?
                .retry
                .unwrap()
                .alerted
        );
        sqlx::query("UPDATE release_retries SET since=datetime('now','-6 minutes')")
            .execute(store.pool())
            .await?;
        store.defer_release("d1").await?;
        let alert = store
            .notifications("admin", 1, 10, false)
            .await?
            .items
            .remove(0);
        assert_eq!(alert.state, "release_stalled");
        assert_eq!(store.notifications("op", 1, 10, false).await?.total, 0);
        store
            .read_notifications("admin", std::slice::from_ref(&alert.id))
            .await?;
        // Upgrade the previous snapshot format with a nonzero confirmed offset.
        sqlx::raw_sql(
            "ALTER TABLE release_transfers DROP COLUMN high_water;
            ALTER TABLE release_transfers DROP COLUMN pass_estimate_ms;
            ALTER TABLE release_transfers DROP COLUMN pass_elapsed_ms;
            ALTER TABLE release_transfers DROP COLUMN remaining_ms;",
        )
        .execute(store.pool())
        .await?;
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        store
            .record_transfer("d1", "sha", manifest(0), "target reset")
            .await?;
        let reset = store.visible_deployment("d1", None).await?;
        assert_eq!(reset.transfer.unwrap().confirmed, 0);
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        store
            .record_transfer(
                "d1",
                "sha",
                RelayUpdate::Sending {
                    offset: 0,
                    rtt_us: 100,
                    bytes_per_second: 5000,
                    estimate_ms: 4,
                    remaining_ms: 20,
                },
                "repeat prefix",
            )
            .await?;
        store
            .record_transfer(
                "d1",
                "sha",
                RelayUpdate::Confirmed {
                    offset: 0,
                    end: 20,
                    elapsed_ms: 5,
                },
                "repeated ack",
            )
            .await?;
        store
            .record_transfer("d1", "sha", manifest(0), "second reset")
            .await?;
        store
            .record_transfer("d1", "sha", manifest(20), "unchanged")
            .await?;
        for _ in 0..5 {
            store.defer_release("d1").await?;
        }
        let retry = store.visible_deployment("d1", None).await?.retry.unwrap();
        assert_eq!(retry.failures, 7);
        assert!(retry.alerted);
        let wait: i64 =
            sqlx::query_scalar("SELECT unixepoch(retry_at)-unixepoch() FROM release_retries")
                .fetch_one(store.pool())
                .await?;
        assert!((25..=30).contains(&wait));
        assert!(store.pending_releases().await?.is_empty());
        let inbox = store.notifications("admin", 1, 10, false).await?;
        assert_eq!((inbox.total, inbox.unread), (1, 0));
        assert_eq!(inbox.items[0].id, alert.id);
        store
            .record_transfer("d1", "sha", manifest(80), "progress")
            .await?;
        assert_eq!(store.notifications("admin", 1, 10, false).await?.total, 0);
        assert_eq!(store.pending_releases().await?[0].run_id, "one");
        for id in ["d1", "d2"] {
            store.defer_release(id).await?;
            sqlx::query("UPDATE release_retries SET since=datetime('now','-31 minutes'), retry_at=CURRENT_TIMESTAMP")
                .execute(store.pool()).await?;
            assert_eq!(store.pending_releases().await?.len(), 1);
            let (a, b) = tokio::join!(store.defer_release(id), store.defer_release(id));
            a?;
            b?;
            if id == "d1" {
                assert_eq!(store.run("one").await?.state, "NeedsHuman");
                assert_eq!(store.tasks().await?.len(), 2);
                assert_eq!(
                    store.notifications("admin", 1, 10, true).await?.items[0].state,
                    "failed"
                );
                assert_eq!(store.pending_releases().await?[0].run_id, "two");
                store.claim_deployment("d2").await?;
                store.start_release_plan("d2", &[], false).await?;
            } else {
                assert_eq!(store.release("two").await?.phase, "executing");
                assert_eq!(store.activity_counts().await?.stalled_releases, 1);
                store.release_responded(id).await?;
                assert_eq!(store.activity_counts().await?.retrying_releases, 0);
                store.defer_release(id).await?;
                store
                    .finish_release(id, ReleaseOutcome::Healthy, "recovered")
                    .await?;
                assert!(store.visible_deployment(id, None).await?.retry.is_none());
                assert_eq!(store.notifications("admin", 1, 10, false).await?.total, 1);
            }
        }
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    async fn as_admin<T>(request: impl std::future::Future<Output = T>) -> T {
        crate::with_request_actor("admin".into(), request).await
    }

    #[tokio::test]
    async fn release_requires_publication_and_reconciles_failure_only_once(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-release-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        store
            .create_repository("repo", "acme", "api", "main", "private")
            .await?;
        store
            .create_user(
                "admin",
                &CreateUserInput {
                    username: "admin",
                    display_name: "Admin",
                    kind: "human",
                },
            )
            .await?;
        store
            .create_task(
                "task",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "Publish",
                    description: "Ship",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await?;
        store
            .create_server(
                "target",
                &CreateServerInput {
                    name: "deploy",
                    host: "localhost",
                    port: 22,
                    user: "jewel",
                    role: "deploy",
                    region: "test",
                    host_key_confirmed: true,
                    host_key_fingerprint: "SHA256:test",
                    labels: "[]",
                    capacity: 1,
                },
            )
            .await?;
        store.create_run("first", "task").await?;
        assert!(store
            .bind_release("first", "target", "digest", "admin")
            .await
            .is_err());
        store.update_server_status("target", "ready").await?;
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        let session = session_for(&store, "admin").await?;
        for (run, outcome) in [
            ("first", ReleaseOutcome::Healthy),
            ("second", ReleaseOutcome::RolledBack),
            ("third", ReleaseOutcome::RollbackFailed),
            ("fourth", ReleaseOutcome::Failed),
            ("step-failed", ReleaseOutcome::RolledBack),
            ("next", ReleaseOutcome::Healthy),
        ] {
            if run != "first" {
                store.create_run(run, "task").await?;
            }
            store.bind_release(run, "target", "digest", "admin").await?;
            for next in [
                RunState::Queued,
                RunState::Planning,
                RunState::Working,
                RunState::PrCreated,
                RunState::Reviewing,
            ] {
                store.transition_run(run, next, "start").await?;
            }
            assert!(store
                .transition_run(run, RunState::Approved, "manual")
                .await
                .is_err());
            store
                .create_pull_request(
                    run,
                    None,
                    &CreatePullRequestInput {
                        owner: "acme",
                        repository: "api",
                        title: "Release",
                        body: "",
                        source_branch: &format!("agent/{run}"),
                        target_branch: None,
                    },
                )
                .await?;
            store
                .create_review(
                    run,
                    &CreateReviewInput {
                        pull_request_id: run,
                        reviewer_id: "admin",
                        decision: "approve",
                        body: "Ship",
                        source_oid: "source",
                        target_oid: "target",
                    },
                )
                .await?;
            assert!(store
                .merge_pull_request(run, "source", "target", || Err(StoreError::Conflict))
                .await
                .is_err());
            assert_eq!(store.run(run).await?.state, "Reviewing");
            assert!(store.pending_releases().await?.is_empty());
            if run == "first" {
                let prepare = || {
                    Ok(crate::PreparedMerge {
                        method: Default::default(),
                        tree_oid: "tree".into(),
                        merge_oid: run.into(),
                    })
                };
                let paths = crate::empty_paths();
                let attempt = store
                    .prepare_checked((run, 0, None), "source", "target", None, &paths, prepare)
                    .await?;
                assert!(!store.run_allows_control(&store.run(run).await?).await?);
                assert!(store
                    .acquire_run_takeover("late", run, "admin", 60)
                    .await
                    .is_err());
                assert!(store
                    .create_review(
                        "late",
                        &CreateReviewInput {
                            pull_request_id: run,
                            reviewer_id: "admin",
                            decision: "request_changes",
                            body: "",
                            source_oid: "source",
                            target_oid: "target",
                        }
                    )
                    .await
                    .is_err());
                assert!(!store.resolve_merge(&attempt, true, |_| Ok(false)).await?);
                assert!(store.run_allows_control(&store.run(run).await?).await?);
                assert!(store.pending_releases().await?.is_empty());
                let next = store
                    .prepare_checked((run, 0, None), "source", "target", None, &paths, prepare)
                    .await?;
                assert!(store
                    .resolve_merge(&attempt, false, |_| panic!("stale publisher"))
                    .await
                    .is_err());
                sqlx::query("CREATE TRIGGER fail_deploy BEFORE INSERT ON deployments BEGIN SELECT RAISE(ABORT,'interrupted'); END")
                    .execute(store.pool()).await?;
                assert!(matches!(
                    store.resolve_merge(&next, false, |_| Ok(true)).await,
                    Err(StoreError::Database(_))
                ));
                assert_eq!(store.run(run).await?.state, "Reviewing");
                assert_eq!(store.release(run).await?.phase, "bound");
                sqlx::query("DROP TRIGGER fail_deploy")
                    .execute(store.pool())
                    .await?;
                let (a, b) = tokio::join!(
                    store.resolve_merge(&next, true, |_| Ok(true)),
                    store.resolve_merge(&next, true, |_| Ok(true))
                );
                assert_ne!(a?, b?);
                assert_eq!(store.pending_releases().await?.len(), 1);
                assert_eq!(
                    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM deployments WHERE run_id=?")
                        .bind(run)
                        .fetch_one(store.pool())
                        .await?,
                    1
                );
            } else {
                store
                    .merge_pull_request(run, "source", "target", || Ok(run.to_owned()))
                    .await?;
            }
            let id = store.release(run).await?.deployment_id.unwrap();
            assert!(!store.run_allows_control(&store.run(run).await?).await?);
            let deploy = store.claim_deployment(&id).await?;
            assert!(!store.run_allows_control(&store.run(run).await?).await?);
            assert_eq!(deploy.revision, run);
            let protected = store.protected_revisions("target", 1).await?;
            assert!(protected.iter().any(|r| r == run));
            assert!(protected.iter().any(|r| r == "first"));
            assert_eq!(
                deploy.rollback_revision.as_deref(),
                (run != "first").then_some("first")
            );
            assert!(store.claim_deployment(&id).await.is_err());
            if run == "first" {
                let manifest = |received| RelayUpdate::Manifest {
                    total: 100,
                    received,
                };
                store
                    .record_transfer(&id, "sha", manifest(20), "resume")
                    .await?;
                store
                    .record_transfer(
                        &id,
                        "sha",
                        RelayUpdate::Sending {
                            offset: 20,
                            rtt_us: 1500,
                            bytes_per_second: 4096,
                            estimate_ms: 75,
                            remaining_ms: 75,
                        },
                        "send",
                    )
                    .await?;
                let sent = store.visible_deployment(&id, None).await?;
                assert_eq!(sent.release_phase.as_deref(), Some("transferring"));
                assert_eq!(sent.transfer.unwrap().confirmed, 20);
                let confirm = || RelayUpdate::Confirmed {
                    offset: 20,
                    end: 100,
                    elapsed_ms: 89,
                };
                store.record_transfer(&id, "sha", confirm(), "ack").await?;
                let count = store.run_events(run).await?.len();
                assert!(store
                    .record_transfer(&id, "sha", confirm(), "duplicate")
                    .await
                    .is_err());
                assert!(store
                    .record_transfer(&id, "other", manifest(0), "wrong")
                    .await
                    .is_err());
                assert_eq!(store.run_events(run).await?.len(), count);
                let progress = store.visible_deployment(&id, None).await?.transfer.unwrap();
                assert_eq!((progress.confirmed, progress.elapsed_ms), (100, Some(89)));
                store
                    .record_transfer(&id, "sha", manifest(0), "target reset")
                    .await?;
                let reset = store.visible_deployment(&id, None).await?.transfer.unwrap();
                assert_eq!(
                    (reset.confirmed, reset.manifests, reset.estimate_ms),
                    (0, 2, None)
                );
                store
                    .record_transfer(&id, "sha", manifest(100), "verified")
                    .await?;
            }
            assert!(store
                .finish_release(&id, ReleaseOutcome::Healthy, "premature")
                .await
                .is_err());
            if outcome != ReleaseOutcome::Failed {
                let pins: Vec<_> = store
                    .proxy_routes()
                    .await?
                    .into_iter()
                    .map(|r| r.generation)
                    .collect();
                if !pins.is_empty() {
                    assert!(store.start_release_plan(&id, &[], false).await.is_err());
                    assert!(store
                        .start_release_plan(&id, &["stale".into()], false)
                        .await
                        .is_err());
                }
                store.start_release_plan(&id, &pins, run == "next").await?;
                assert_eq!(store.release(run).await?.port_block, Some(run == "next"));
                assert_eq!(store.release(run).await?.proxy_required, !pins.is_empty());
                assert_eq!(
                    store.proxy_verdict_allowed(&id, &pins).await?,
                    !pins.is_empty()
                );
                if run == "next" {
                    as_admin(store.change_proxy(&session, "app.test", &pins[0], "disable")).await?;
                    assert!(!store.proxy_verdict_allowed(&id, &pins).await?);
                    let disabled = store.proxy_routes().await?.remove(0);
                    assert!(matches!(
                        as_admin(store.change_proxy(
                            &session,
                            "app.test",
                            &disabled.generation,
                            "enable"
                        ))
                        .await,
                        Err(StoreError::Conflict)
                    ));
                }
                assert!(store
                    .record_transfer(
                        &id,
                        "sha",
                        RelayUpdate::Manifest {
                            total: 100,
                            received: 0
                        },
                        "late"
                    )
                    .await
                    .is_err());
            }
            let report = (run == "first").then_some(PortReport {
                block: false,
                complete: true,
                exposed: 2,
            });
            let (a, b) = tokio::join!(
                store.reconcile_release(&id, outcome, "node status", run == "step-failed", report),
                store.reconcile_release(&id, outcome, "node status", run == "step-failed", report)
            );
            a?;
            b?;
            assert_eq!(
                store.visible_deployment(&id, None).await?.port_audit,
                report
            );
            assert_eq!(
                store
                    .run_events(run)
                    .await?
                    .iter()
                    .filter(|e| e.message.contains("port_exposed"))
                    .count(),
                usize::from(report.is_some())
            );
            let binding = store.release(run).await?;
            assert_eq!(binding.phase, "finished");
            assert_eq!(
                binding.follow_up_task_id.is_some(),
                outcome != ReleaseOutcome::Healthy
            );
            let expected = match outcome {
                ReleaseOutcome::Healthy => "Succeeded",
                ReleaseOutcome::RolledBack => "RolledBack",
                _ => "NeedsHuman",
            };
            assert_eq!(store.run(run).await?.state, expected);
            if run == "step-failed" {
                let events = store.run_events(run).await?;
                assert!(events.iter().any(|event| event.state == "DeployFailed"));
                assert!(!events.iter().any(|event| event.state == "Verifying"));
                let original = store.proxy_targets().await?.remove(0);
                assert_eq!(original.revision, "first");
                as_admin(store.approve_proxy(
                    &session,
                    "app.test",
                    &original.id,
                    8080,
                    "acme-http01",
                    None,
                ))
                .await?;
            }
        }
        assert_eq!(store.tasks().await?.len(), 5);
        let inbox = store.notifications("admin", 1, 10, false).await?;
        assert_eq!(inbox.total, 4);
        assert!(inbox.items.iter().all(|item| item.kind == "deployment"));
        assert_eq!(
            inbox
                .items
                .iter()
                .filter(|item| item.state == "rolled_back")
                .count(),
            2
        );
        let targets = store.proxy_targets().await?;
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].revision, "next");
        let rejected = store.release("second").await?.deployment_id.unwrap();
        assert!(matches!(
            as_admin(store.approve_proxy(
                &session,
                "failed.app.test",
                &rejected,
                8080,
                "none",
                None
            ))
            .await,
            Err(StoreError::Conflict)
        ));
        let disabled = store.proxy_routes().await?.remove(0);
        assert!(!disabled.enabled);
        store.update_server_status("target", "degraded").await?;
        assert!(matches!(
            as_admin(store.change_proxy(&session, "app.test", &disabled.generation, "enable"))
                .await,
            Err(StoreError::Conflict)
        ));
        store.update_server_status("target", "ready").await?;
        sqlx::query("CREATE TRIGGER reject_proxy BEFORE INSERT ON audit_log WHEN NEW.event->>'$.kind'='proxy' BEGIN SELECT RAISE(ABORT,'audit'); END").execute(store.pool()).await?;
        assert!(
            as_admin(store.change_proxy(&session, "app.test", &disabled.generation, "enable"))
                .await
                .is_err()
        );
        sqlx::query("DROP TRIGGER reject_proxy")
            .execute(store.pool())
            .await?;
        as_admin(store.change_proxy(&session, "app.test", &disabled.generation, "enable")).await?;
        let pending = store.proxy_routes().await?.remove(0);
        assert!(pending.current);
        assert_eq!(pending.deployment_id, targets[0].id);
        store
            .create_repository("another", "acme", "other", "main", "private")
            .await?;
        store
            .create_task(
                "other-task",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "other",
                    title: "Publish",
                    description: "Ship",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await?;
        store.create_run("cross-repo", "other-task").await?;
        assert!(matches!(
            store
                .bind_release("cross-repo", "target", "digest", "admin")
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        store.create_run("different", "task").await?;
        assert!(store
            .bind_release("different", "target", "changed", "admin")
            .await
            .is_err());
        store
            .bind_release("different", "target", "digest", "admin")
            .await?;
        assert!(pending.due(1));
        let expiry = 4_000_000_000;
        store
            .finish_certificate(&pending, Ok((b"opaque-blob", expiry)))
            .await?;
        let issued = store.proxy_routes().await?.remove(0);
        assert!(!issued.due(expiry - 30 * 86400 - 1));
        assert!(issued.due(expiry - 30 * 86400));
        store.finish_certificate(&issued, Err("CA offline")).await?;
        let retry = store.proxy_routes().await?.remove(0);
        assert_eq!(retry.certificate, issued.certificate);
        assert_eq!(retry.expires, issued.expires);
        assert_eq!(retry.failures, 1);
        assert!(!retry.due(retry.retry_at - 1));
        as_admin(store.change_proxy(&session, "app.test", &retry.generation, "disable")).await?;
        assert!(store
            .finish_certificate(&retry, Ok((b"late", expiry)))
            .await
            .is_err());
        assert!(!store.proxy_routes().await?[0].due(expiry));
        let other = store.issue_password_session("admin", "test").await?;
        let generation = store.proxy_routes().await?.remove(0).generation;
        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(crate::hash_token(&session))
            .execute(&mut *tx)
            .await?;
        let (approve, change, commit) = tokio::join!(
            as_admin(store.approve_proxy(
                &session,
                "other.app.test",
                &targets[0].id,
                8080,
                "none",
                None
            )),
            as_admin(store.change_proxy(&session, "app.test", &generation, "delete")),
            async {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                tx.commit().await
            }
        );
        commit?;
        assert!(matches!(approve, Err(StoreError::Forbidden)));
        assert!(matches!(change, Err(StoreError::Forbidden)));
        assert!(matches!(
            as_admin(store.proxy_snapshot(&session)).await,
            Err(StoreError::Forbidden)
        ));
        let (items, live) = as_admin(store.proxy_snapshot(&other)).await?;
        assert_eq!(live, targets);
        assert_eq!(items.len(), 1);
        assert!(!items[0].enabled);
        let events: Vec<String> = sqlx::query_scalar(
            "SELECT event FROM audit_log WHERE event LIKE '%\"kind\":\"proxy\"%'",
        )
        .fetch_all(&store.pool)
        .await?;
        assert_eq!(events.len(), 7);
        assert!(!events.join("").contains("opaque-blob"));
        assert!(store
            .protected_revisions("target", 1)
            .await?
            .iter()
            .any(|v| v == "next"));
        assert!(store.protected_revisions("other", 1).await?.is_empty());
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }
}
