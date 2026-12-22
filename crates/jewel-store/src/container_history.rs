// SPDX-License-Identifier: GPL-3.0-or-later
//! Successful, on-demand Engine reads, scoped to the verified deployment host.
use super::{hash_token, server_access, ServerAccess, ServerRecord, Store, StoreError};
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, Sqlite, SqlitePool, Transaction};

const PER_CONTAINER: i64 = 24;
const PER_SERVER: i64 = 512;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // SQLite INTEGER is signed. Store each byte count as a decimal JSON scalar
    // in TEXT and decode it directly as u64, without a conversion through REAL.
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS container_history (
            sequence INTEGER PRIMARY KEY,
            server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
            target_pin TEXT NOT NULL, container_id TEXT NOT NULL
                CHECK(length(container_id)=64 AND container_id NOT GLOB '*[^0-9a-f]*'),
            sampled_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                CHECK(sampled_at IS datetime(sampled_at,'+0 seconds')),
            cpu REAL CHECK(cpu IS NULL OR cpu BETWEEN 0 AND 1.7976931348623157e308),
            memory TEXT, memory_limit TEXT, rx TEXT NOT NULL, tx TEXT NOT NULL,
            read TEXT NOT NULL, write TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS container_history_recent
            ON container_history(server_id,container_id,sequence DESC);
         CREATE INDEX IF NOT EXISTS container_history_server
            ON container_history(server_id,sequence DESC);",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContainerStats {
    /// CPU percentage across all cores. Null when no delta is available.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true, minimum = 0)]
    pub cpu: Option<f64>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    #[sqlx(json(nullable))]
    pub memory: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    #[sqlx(rename = "memory_limit", json(nullable))]
    pub limit: Option<u64>,
    #[sqlx(json)]
    pub rx: u64,
    #[sqlx(json)]
    pub tx: u64,
    #[sqlx(json)]
    pub read: u64,
    #[sqlx(json)]
    pub write: u64,
}

impl ContainerStats {
    fn validate(&self) -> Result<(), StoreError> {
        if self.cpu.is_some_and(|cpu| !cpu.is_finite() || cpu < 0.0) {
            return Err(StoreError::InvalidValue("container stats".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ContainerSample {
    /// UTC time of persistence, YYYY-MM-DD HH:MM:SS.
    #[schema(pattern = "^[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}$")]
    pub sampled_at: String,
    #[sqlx(flatten)]
    pub stats: ContainerStats,
}

async fn authorized_pin(
    tx: &mut Transaction<'_, Sqlite>,
    session: &str,
    server: &ServerRecord,
    container: &str,
) -> Result<String, StoreError> {
    server_access::authority(tx, session, &server.id, ServerAccess::Operate).await?;
    if container.len() != 64
        || !container
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(StoreError::InvalidValue("container id".into()));
    }
    if server.role != "deploy"
        || server.status != "ready"
        || server.host_key_confirmed != 1
        || server.host_key_fingerprint.trim().is_empty()
    {
        return Err(StoreError::Forbidden);
    }
    server_access::pinned_host(tx, server).await?;
    let ready: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM servers WHERE id=? AND status='ready')")
            .bind(&server.id)
            .fetch_one(&mut **tx)
            .await?;
    if !ready {
        return Err(StoreError::Forbidden);
    }
    // A fresh record after an endpoint change passes pinned_host too. Bind the
    // samples to the original endpoint without duplicating login details.
    Ok(hash_token(
        &serde_json::json!([
            "container-history-v1",
            server.id,
            server.host,
            server.port,
            server.user,
            server.host_key_fingerprint,
            server.role
        ])
        .to_string(),
    ))
}

impl Store {
    pub async fn record_container_stats(
        &self,
        session: &str,
        server: &ServerRecord,
        container: &str,
        stats: &ContainerStats,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let pin = authorized_pin(&mut tx, session, server, container).await?;
        stats.validate()?;
        sqlx::query(
            "INSERT INTO container_history
             (server_id,target_pin,container_id,cpu,memory,memory_limit,rx,tx,read,write)
             VALUES(?,?,?,?,?,?,?,?,?,?) RETURNING sequence",
        )
        .bind(&server.id)
        .bind(pin)
        .bind(container)
        .bind(stats.cpu)
        .bind(stats.memory.map(Json))
        .bind(stats.limit.map(Json))
        .bind(Json(stats.rx))
        .bind(Json(stats.tx))
        .bind(Json(stats.read))
        .bind(Json(stats.write))
        .fetch_one(&mut *tx)
        .await?;
        // Count even superseded pins against both limits. Trim the container
        // first so a full server does not unnecessarily evict a different one.
        sqlx::query(
            "DELETE FROM container_history WHERE sequence IN (
                SELECT sequence FROM container_history WHERE server_id=? AND container_id=?
                ORDER BY sequence DESC LIMIT -1 OFFSET ?)",
        )
        .bind(&server.id)
        .bind(container)
        .bind(PER_CONTAINER)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM container_history WHERE sequence IN (
                SELECT sequence FROM container_history WHERE server_id=?
                ORDER BY sequence DESC LIMIT -1 OFFSET ?)",
        )
        .bind(&server.id)
        .bind(PER_SERVER)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Latest writes first, including distinct samples within the same second.
    pub async fn container_history(
        &self,
        session: &str,
        server: &ServerRecord,
        container: &str,
    ) -> Result<Vec<ContainerSample>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let pin = authorized_pin(&mut tx, session, server, container).await?;
        let samples: Vec<ContainerSample> = sqlx::query_as(
            "SELECT sampled_at,cpu,memory,memory_limit,rx,tx,read,write
             FROM container_history WHERE server_id=? AND container_id=? AND target_pin=?
             ORDER BY sequence DESC LIMIT ?",
        )
        .bind(&server.id)
        .bind(container)
        .bind(pin)
        .bind(PER_CONTAINER)
        .fetch_all(&mut *tx)
        .await?;
        for sample in &samples {
            sample.stats.validate()?;
        }
        tx.commit().await?;
        Ok(samples)
    }
}

#[cfg(test)]
mod tests;
