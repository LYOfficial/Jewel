// SPDX-License-Identifier: GPL-3.0-or-later
//! Administrator approvals are separate from the repository's proposed routes.
use super::{Store, StoreError};
use serde::Serialize;
mod dns;
mod schema;
#[cfg(test)]
mod tests;

pub(super) use schema::migrate;

// An approval covers one repository and the exact reviewed deployment config.
// Never allow a different program to take over the approved loopback port.
pub(super) async fn check_release(
    tx: &mut sqlx::SqliteConnection,
    server: &str,
    run: &str,
    digest: Option<&str>,
) -> Result<(), StoreError> {
    let incompatible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM proxy_hosts p JOIN run_releases b ON b.deployment_id=p.deployment_id
         JOIN runs r ON r.id=b.run_id JOIN tasks t ON t.id=r.task_id
         WHERE b.server_id=? AND (b.config_digest IS NOT ? OR t.repository_id IS NOT
            (SELECT t.repository_id FROM runs r JOIN tasks t ON t.id=r.task_id WHERE r.id=?)))",
    ).bind(server).bind(digest).bind(run).fetch_one(tx).await?;
    if incompatible {
        return Err(StoreError::InvalidTransition(
            "remove the target's approved domains before changing repository or deployment config"
                .into(),
        ));
    }
    Ok(())
}

pub(super) async fn advance(
    tx: &mut sqlx::SqliteConnection,
    id: &str,
    server: &str,
) -> Result<(), StoreError> {
    let hosts: Vec<String> = sqlx::query_scalar("SELECT p.hostname FROM proxy_hosts p JOIN deployments d ON d.id=p.deployment_id WHERE d.server_id=? AND d.id<>?")
        .bind(server).bind(id).fetch_all(&mut *tx).await?;
    for host in hosts {
        let before = snapshot(tx, &host).await?;
        sqlx::query("UPDATE proxy_hosts SET deployment_id=?,generation=? WHERE hostname=?")
            .bind(id)
            .bind(uuid::Uuid::now_v7().to_string())
            .bind(&host)
            .execute(&mut *tx)
            .await?;
        audit(tx, &host, "system:release", "advance", before).await?;
    }
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ProxyRoute {
    pub hostname: String,
    pub deployment_id: String,
    pub server_id: String,
    pub current: bool,
    #[schema(required = true)]
    pub upstream_rtt_us: Option<i64>,
    #[schema(required = true)]
    pub probed_at: Option<String>,
    pub port: i64,
    pub source: String,
    pub enabled: bool,
    #[schema(required = true)]
    pub expires: Option<i64>,
    pub retry_at: i64,
    pub failures: i64,
    #[schema(required = true)]
    pub last_error: Option<String>,
    pub generation: String,
    #[serde(skip)]
    pub certificate: Option<Vec<u8>>,
}

impl ProxyRoute {
    fn active_acme(&self) -> bool {
        self.enabled && self.current && matches!(self.source.as_str(), "acme-http01" | "acme-dns01")
    }

    pub fn due(&self, now: i64) -> bool {
        self.active_acme()
            && self.retry_at <= now
            && self
                .expires
                .is_none_or(|t| t <= now.saturating_add(30 * 86400))
    }

    // Call only inside BEGIN IMMEDIATE, before reserving a DNS write or
    // recording either outcome of an order that may have outlived approval.
    async fn check_acme(&self, tx: &mut sqlx::SqliteConnection) -> Result<(), StoreError> {
        if !self.active_acme() {
            return Err(StoreError::Conflict);
        }
        let approved = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM proxy_hosts p JOIN current_proxy_targets c ON c.id=p.deployment_id
             WHERE p.generation=? AND p.enabled=1 AND p.source=? AND p.hostname=? COLLATE BINARY
               AND p.deployment_id=? AND c.server_id=? AND p.port=?)",
        )
        .bind(&self.generation)
        .bind(&self.source)
        .bind(&self.hostname)
        .bind(&self.deployment_id)
        .bind(&self.server_id)
        .bind(self.port)
        .fetch_one(tx).await?;
        if !approved {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }
}

async fn routes(db: &mut sqlx::SqliteConnection) -> Result<Vec<ProxyRoute>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT p.*,d.server_id, c.id IS NOT NULL AS current,
            json_extract(s.last_probe,'$.link.rtt_us') AS upstream_rtt_us,s.probed_at
            FROM proxy_hosts p JOIN deployments d ON d.id=p.deployment_id
            LEFT JOIN server_probes s ON s.server_id=d.server_id
            LEFT JOIN current_proxy_targets c ON c.id=d.id ORDER BY p.hostname",
    )
    .fetch_all(db)
    .await?)
}

const TARGETS: &str = "SELECT * FROM current_proxy_targets ORDER BY updated_at DESC";

impl Store {
    pub async fn proxy_snapshot(
        &self,
        session: &str,
    ) -> Result<(Vec<ProxyRoute>, Vec<super::DeploymentRecord>), StoreError> {
        let mut tx = self.pool.begin().await?;
        super::admin_session(&mut tx, session).await?;
        let routes = routes(&mut tx).await?;
        let targets = sqlx::query_as(TARGETS).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok((routes, targets))
    }

    /// Return approved HTTPS candidates; the proxy still needs to confirm the
    /// loaded generation. A current deployment can have no eligible sites.
    pub async fn deployment_sites(
        &self,
        session: &str,
        id: &str,
    ) -> Result<(super::DeploymentRecord, Vec<ProxyRoute>), StoreError> {
        let mut tx = self.pool.begin().await?;
        super::admin_session(&mut tx, session).await?;
        // Match the view's insertion order, but also exclude uncertain outcomes.
        // An older queued deployment may have claimed the server in the meantime.
        let deployment = sqlx::query_as(
            "SELECT d.* FROM deployments d JOIN current_proxy_targets c ON c.id=d.id
             JOIN run_releases b ON b.deployment_id=d.id AND b.run_id=d.run_id AND b.server_id=d.server_id
             JOIN runs r ON r.id=d.run_id AND r.state='Succeeded'
             WHERE d.id=? AND trim(d.revision)<>'' AND NOT EXISTS (
                SELECT 1 FROM deployments a WHERE a.server_id=d.server_id AND (
                    a.state IN ('deploying','verifying') OR
                    (a.rowid>d.rowid AND a.state NOT IN ('awaiting_approval','queued','rejected')
                     AND (a.state<>'rolled_back' OR a.rollback_revision IS NOT d.revision))))",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let sites = sqlx::query_as(
            "SELECT p.*,d.server_id,1 AS current,
                json_extract(s.last_probe,'$.link.rtt_us') AS upstream_rtt_us,s.probed_at
             FROM proxy_hosts p JOIN deployments d ON d.id=p.deployment_id
             LEFT JOIN server_probes s ON s.server_id=d.server_id
             WHERE p.deployment_id=? AND p.enabled=1 AND p.source IN ('custom','acme-http01','acme-dns01')
               AND typeof(p.certificate)='blob' AND length(p.certificate)>0
               AND typeof(p.expires)='integer' AND p.expires>unixepoch()
             ORDER BY p.hostname",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((deployment, sites))
    }

    pub async fn proxy_routes(&self) -> Result<Vec<ProxyRoute>, StoreError> {
        routes(&mut *self.pool.acquire().await?).await
    }

    pub async fn proxy_targets(&self) -> Result<Vec<super::DeploymentRecord>, StoreError> {
        Ok(sqlx::query_as(TARGETS).fetch_all(&self.pool).await?)
    }

    pub async fn approve_proxy(
        &self,
        session: &str,
        host: &str,
        deployment: &str,
        port: u16,
        source: &str,
        cert: Option<(&[u8], i64)>,
    ) -> Result<(), StoreError> {
        if (source == "custom") != cert.is_some() {
            return Err(StoreError::Conflict);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let updated=sqlx::query("INSERT OR IGNORE INTO proxy_hosts(hostname,deployment_id,port,source,generation,certificate,expires)
            SELECT ?,d.id,?,?,?, ?,? FROM current_proxy_targets d JOIN servers s ON s.id=d.server_id WHERE d.id=? AND s.port<>?
            AND NOT EXISTS(SELECT 1 FROM deployments a WHERE a.server_id=d.server_id AND a.state IN ('deploying','verifying'))")
            .bind(host).bind(port).bind(source).bind(uuid::Uuid::now_v7().to_string()).bind(cert.map(|x|x.0)).bind(cert.map(|x|x.1)).bind(deployment).bind(port).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        audit(&mut tx, host, &actor, "approve", None).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn change_proxy(
        &self,
        session: &str,
        host: &str,
        generation: &str,
        action: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let before = snapshot(&mut tx, host).await?;
        let changed=match action {
            "delete" => sqlx::query("DELETE FROM proxy_hosts WHERE hostname=? AND generation=?").bind(host).bind(generation).execute(&mut *tx).await?,
            // Once a deployment claims the target, the set it must verify can
            // shrink (revocation), but cannot grow behind the executor's back.
            "enable" | "disable" => sqlx::query("UPDATE proxy_hosts SET enabled=?,generation=? WHERE hostname=? AND generation=? AND enabled<>?
                AND (enabled OR (EXISTS(SELECT 1 FROM current_proxy_targets WHERE id=proxy_hosts.deployment_id)
                    AND NOT EXISTS(SELECT 1 FROM deployments d JOIN deployments a ON a.server_id=d.server_id
                    WHERE d.id=proxy_hosts.deployment_id AND a.state IN ('deploying','verifying'))))")
                .bind(action=="enable").bind(uuid::Uuid::now_v7().to_string()).bind(host).bind(generation).bind(action=="enable").execute(&mut *tx).await?,
            _=>return Err(StoreError::InvalidValue("proxy action".into()))
        };
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        audit(&mut tx, host, &actor, action, before).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn finish_certificate(
        &self,
        route: &ProxyRoute,
        result: Result<(&[u8], i64), &str>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        route.check_acme(&mut tx).await?;
        let before = snapshot(&mut tx, &route.hostname).await?;
        let changed=match result {
            Ok((cert,expires))=>sqlx::query("UPDATE proxy_hosts SET certificate=?,expires=?,failures=0,last_error=NULL,retry_at=unixepoch()+86400 WHERE generation=?")
                .bind(cert).bind(expires).bind(&route.generation).execute(&mut *tx).await?,
            Err(reason)=>sqlx::query("UPDATE proxy_hosts SET failures=failures+1,retry_at=unixepoch()+min(86400,300<<min(9,failures)),last_error=? WHERE generation=?")
                .bind(reason).bind(&route.generation).execute(&mut *tx).await?,
        };
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        audit(
            &mut tx,
            &route.hostname,
            "system:acme",
            if result.is_ok() { "issued" } else { "failed" },
            before,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn acme_account(&self, directory: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT credentials FROM acme_accounts WHERE directory=?")
                .bind(directory)
                .fetch_optional(&self.pool)
                .await?,
        )
    }
    pub async fn save_acme_account(
        &self,
        directory: &str,
        credentials: &[u8],
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO acme_accounts(directory,credentials) VALUES(?,?)")
            .bind(directory)
            .bind(credentials)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

async fn snapshot(
    tx: &mut sqlx::SqliteConnection,
    host: &str,
) -> Result<Option<String>, StoreError> {
    Ok(sqlx::query_scalar("SELECT json_object('host',hostname,'deployment',deployment_id,'port',port,'source',source,'enabled',enabled,'expires',expires,'last_error',last_error) FROM proxy_hosts WHERE hostname=?").bind(host).fetch_optional(tx).await?)
}
async fn audit(
    tx: &mut sqlx::SqliteConnection,
    host: &str,
    actor: &str,
    action: &str,
    before: Option<String>,
) -> Result<(), StoreError> {
    let after = snapshot(tx, host).await?;
    sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','proxy','actor',?,'action',?,'before',json(?),'after',json(?)))").bind(actor).bind(action).bind(before).bind(after).execute(tx).await?;
    Ok(())
}
