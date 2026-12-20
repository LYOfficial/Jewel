// SPDX-License-Identifier: GPL-3.0-or-later
use super::{ProxyRoute, Store, StoreError};
use crate::{job_control::Operator, DeploymentRecord};
use sqlx::{types::Json, SqliteConnection};

// Match the view's insertion order, but also exclude uncertain outcomes.
// An older queued deployment may have claimed the server in the meantime.
async fn current_target(
    db: &mut SqliteConnection,
    id: &str,
    member: Option<&str>,
) -> Result<Option<DeploymentRecord>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT d.* FROM deployments d JOIN current_proxy_targets c ON c.id=d.id
         JOIN run_releases b ON b.deployment_id=d.id AND b.run_id=d.run_id AND b.server_id=d.server_id
         JOIN runs r ON r.id=d.run_id AND r.state='Succeeded'
         WHERE d.id=?1 AND (?2 IS NULL OR EXISTS (
            SELECT 1 FROM authorized_run_servers a WHERE a.run_id=d.run_id
            AND a.user_id=?2 AND a.server_id=d.server_id AND a.deploy=1))
         AND trim(d.revision)<>'' AND NOT EXISTS (
            SELECT 1 FROM deployments a WHERE a.server_id=d.server_id AND (
                a.state IN ('deploying','verifying') OR
                (a.rowid>d.rowid AND a.state NOT IN ('awaiting_approval','queued','rejected')
                 AND (a.state<>'rolled_back' OR a.rollback_revision IS NOT d.revision))))",
    )
    .bind(id)
    .bind(member)
    .fetch_optional(db)
    .await?)
}

// The host key is NOCASE for uniqueness, but disclosure requires the exact pair.
// A NULL list is reserved for a live human administrator.
macro_rules! eligible_sites {
    ($select:literal, $suffix:literal) => {
        concat!(
            $select,
            " WHERE p.deployment_id=?1 AND p.enabled=1 AND p.source IN ('custom','acme-http01','acme-dns01')
               AND typeof(p.certificate)='blob' AND length(p.certificate)>0
               AND typeof(p.expires)='integer' AND p.expires>unixepoch()
               AND (?2 IS NULL OR EXISTS (SELECT 1 FROM json_each(?2) j
                    WHERE p.hostname COLLATE BINARY = (j.value->>0)
                      AND p.generation COLLATE BINARY = (j.value->>1))) ",
            $suffix
        )
    };
}

pub(crate) async fn site_reader_in(
    db: &mut SqliteConnection,
    id: &str,
    member: &str,
    readers: &[(&str, &str)],
    loaded: impl Fn(&str, &str, &str, u16) -> bool,
) -> Result<bool, StoreError> {
    let Some(target) = current_target(db, id, Some(member)).await? else {
        return Ok(false);
    };
    let candidates: Vec<(String, String, i64)> = sqlx::query_as(eligible_sites!(
        "SELECT p.hostname,p.generation,p.port FROM proxy_hosts p",
        ""
    ))
    .bind(id)
    .bind(Json(readers))
    .fetch_all(db)
    .await?;
    Ok(candidates.iter().any(|(host, generation, port)| {
        u16::try_from(*port).is_ok_and(|p| loaded(host, generation, &target.server_id, p))
    }))
}

impl Store {
    pub async fn deployment_sites(
        &self,
        session: &str,
        id: &str,
    ) -> Result<(DeploymentRecord, Vec<ProxyRoute>), StoreError> {
        self.deployment_sites_with_readers(session, id, &[]).await
    }

    /// Pass only the configured (hostname, generation) pairs for the request actor.
    /// The proxy must still confirm the loaded generation and TLS expiry.
    pub async fn deployment_sites_with_readers(
        &self,
        session: &str,
        id: &str,
        readers: &[(&str, &str)],
    ) -> Result<(DeploymentRecord, Vec<ProxyRoute>), StoreError> {
        let mut tx = self.pool.begin().await?;
        let operator = Operator::resolve(&mut tx, Some(session)).await?;
        let member = match &operator {
            Operator::Admin => None,
            Operator::Member(user) if !readers.is_empty() => Some(user.as_str()),
            _ => return Err(StoreError::Forbidden),
        };
        let deployment = current_target(&mut tx, id, member)
            .await?
            .ok_or(if member.is_some() {
                StoreError::Forbidden
            } else {
                StoreError::NotFound
            })?;
        let sites = sqlx::query_as(eligible_sites!(
            "SELECT p.*,d.server_id,1 AS current,
                json_extract(s.last_probe,'$.link.rtt_us') AS upstream_rtt_us,s.probed_at
             FROM proxy_hosts p JOIN deployments d ON d.id=p.deployment_id
             LEFT JOIN server_probes s ON s.server_id=d.server_id",
            "ORDER BY p.hostname"
        ))
        .bind(id)
        .bind(member.map(|_| Json(readers)))
        .fetch_all(&mut *tx)
        .await?;
        if member.is_some() && sites.is_empty() {
            return Err(StoreError::Forbidden);
        }
        tx.commit().await?;
        Ok((deployment, sites))
    }
}
