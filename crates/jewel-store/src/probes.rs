// SPDX-License-Identifier: GPL-3.0-or-later
use super::{server_access::authority, ServerAccess, ServerRecord, SqlitePool, Store, StoreError};
use serde_json::{json, Value};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS probe_history (
        id INTEGER PRIMARY KEY, server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
        checked_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, automatic INTEGER NOT NULL,
        status TEXT NOT NULL, error TEXT, rtt_us INTEGER, bytes_per_second INTEGER, disk_available_bytes INTEGER
    )").execute(pool).await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS probe_history_recent ON probe_history(server_id,id DESC)",
    )
    .execute(pool)
    .await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('probe_history') WHERE name='disk_total_bytes')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::raw_sql(
            "ALTER TABLE probe_history ADD COLUMN disk_total_bytes INTEGER;
             ALTER TABLE probe_history ADD COLUMN workspace_cleanup TEXT;",
        )
        .execute(&mut *tx)
        .await?;
    }
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('probe_history') WHERE name='artifact_quota')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query("ALTER TABLE probe_history ADD COLUMN artifact_quota TEXT")
            .execute(&mut *tx)
            .await?;
    }
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('probe_history') WHERE name='build_cache')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query("ALTER TABLE probe_history ADD COLUMN build_cache TEXT")
            .execute(&mut *tx)
            .await?;
    }
    // The previous ready sample permits just one early recheck per outage.
    // Use persisted order (not timestamps) so this also holds across restarts.
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS probe_schedule_v1 AS
        SELECT s.id, unixepoch(coalesce(h.checked_at,p.probed_at)) AS checked,
            CASE WHEN s.status='offline' AND h.status='offline' AND h.automatic=1
                AND h.error='probe_handshake_interrupted_twice'
                AND (SELECT status FROM probe_history WHERE server_id=s.id AND id<h.id
                     ORDER BY id DESC LIMIT 1)='ready' THEN 1 ELSE 0 END AS recheck
        FROM servers s JOIN server_keys k ON k.server_id=s.id
        JOIN server_probes p ON p.server_id=s.id LEFT JOIN probe_history h ON h.id=(
            SELECT id FROM probe_history WHERE server_id=s.id ORDER BY id DESC LIMIT 1)
        WHERE s.host_key_confirmed=1 AND s.host_key_fingerprint<>''
        AND s.status IN ('ready','degraded','offline')",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ProbeSample {
    pub id: i64,
    pub checked_at: String,
    pub automatic: bool,
    pub status: String,
    pub error: Option<String>,
    pub rtt_us: Option<i64>,
    pub bytes_per_second: Option<i64>,
    pub disk_available_bytes: Option<i64>,
    pub disk_total_bytes: Option<i64>,
    #[sqlx(json(nullable))]
    pub workspace_cleanup: Option<Value>,
    #[sqlx(json(nullable))]
    pub artifact_quota: Option<Value>,
    #[sqlx(json(nullable))]
    pub build_cache: Option<Value>,
}

#[derive(Clone, Copy)]
pub enum ProbeFailure {
    Identity,
    Credentials,
    Connection,
    Handshake,
    HandshakeInterruptedTwice,
    LoginIncomplete,
    NodeChannel,
    Timeout,
    Missing,
    Channel,
    Invalid,
}

impl ProbeFailure {
    pub fn code(self) -> &'static str {
        match self {
            Self::Identity => "服务器身份已变化，已中止登录，请重新核对。",
            Self::Credentials => "probe_credentials",
            Self::Connection => "probe_connection",
            Self::Handshake => "probe_handshake",
            Self::HandshakeInterruptedTwice => "probe_handshake_interrupted_twice",
            Self::LoginIncomplete => "probe_login_incomplete",
            Self::NodeChannel => "probe_node_channel",
            Self::Timeout => "probe_timeout",
            Self::Missing => "remote node exited with status 127",
            Self::Channel => "remote node channel closed",
            Self::Invalid => "node_invalid_capabilities",
        }
    }

    fn status(self) -> &'static str {
        match self {
            Self::Missing | Self::Channel | Self::Invalid => "degraded",
            _ => "offline",
        }
    }
}

const RECHECK_SECONDS: u32 = 30;

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct ProbeHistory {
    #[schema(max_items = 96)]
    pub items: Vec<ProbeSample>,
    /// Zero when automatic probing is disabled or unavailable for this server.
    pub interval_seconds: u32,
    /// One earlier check, measured from the latest sample, not a countdown.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = u32, required = false, minimum = 30, maximum = 30)]
    pub recheck_after_seconds: Option<u32>,
}

impl Store {
    // Never initiate unattended logins to legacy, unverified or never-tested hosts.
    pub async fn due_probes(&self, seconds: u32) -> Result<Vec<String>, StoreError> {
        if seconds == 0 {
            return Ok(Vec::new());
        }
        Ok(sqlx::query_scalar(
            "SELECT id FROM probe_schedule_v1
            WHERE checked + CASE WHEN recheck THEN ?2 ELSE ?1 END <= unixepoch()
            ORDER BY checked,id LIMIT 32",
        )
        .bind(seconds)
        .bind(seconds.min(RECHECK_SECONDS))
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn probe_still_due(&self, id: &str, seconds: u32) -> Result<bool, StoreError> {
        if seconds == 0 {
            return Ok(false);
        }
        Ok(sqlx::query(
            "SELECT id FROM probe_schedule_v1 WHERE id=?3
            AND checked + CASE WHEN recheck THEN ?2 ELSE ?1 END <= unixepoch()",
        )
        .bind(seconds)
        .bind(seconds.min(RECHECK_SECONDS))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .is_some())
    }

    pub async fn visible_probe_history(
        &self,
        session: &str,
        id: &str,
        seconds: u32,
    ) -> Result<ProbeHistory, StoreError> {
        let mut tx = self.pool.begin().await?;
        authority(&mut tx, session, id, ServerAccess::Probe).await?;
        // Check eligibility without fetching the server's encrypted credential.
        let recheck: Option<bool> = sqlx::query_scalar(
            "SELECT p.recheck FROM servers s
            LEFT JOIN probe_schedule_v1 p ON s.id=p.id WHERE s.id=?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let items = Self::probe_history_in(&mut tx, id).await?;
        tx.commit().await?;
        Ok(ProbeHistory {
            items,
            interval_seconds: if recheck.is_some() { seconds } else { 0 },
            recheck_after_seconds: (recheck == Some(true) && seconds > RECHECK_SECONDS)
                .then_some(RECHECK_SECONDS),
        })
    }

    #[cfg(test)]
    pub(super) async fn probe_history(&self, id: &str) -> Result<Vec<ProbeSample>, StoreError> {
        Self::probe_history_in(&mut *self.pool.acquire().await?, id).await
    }

    async fn probe_history_in(
        db: &mut sqlx::SqliteConnection,
        id: &str,
    ) -> Result<Vec<ProbeSample>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT * FROM probe_history WHERE server_id=? ORDER BY id DESC LIMIT 96",
        )
        .bind(id)
        .fetch_all(db)
        .await?)
    }

    /// None identifies a scheduled check. Never persist raw transport errors.
    pub async fn record_server_probe(
        &self,
        server: &ServerRecord,
        actor: Option<&str>,
        result: Result<(&Value, &Value), ProbeFailure>,
    ) -> Result<ServerRecord, StoreError> {
        let id = &server.id;
        let (status, error, node, link) = match result {
            Ok((node, link)) => ("ready", None, node, link),
            Err(e @ ProbeFailure::Missing) if server.last_probe.is_none() => {
                ("pending", Some(e.code()), &Value::Null, &Value::Null)
            }
            Err(e) => (e.status(), Some(e.code()), &Value::Null, &Value::Null),
        };
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query("UPDATE servers SET status=? WHERE id=? AND host_key_confirmed=1 AND status NOT IN ('revoking','revoked')
            AND host_key_fingerprint<>'' AND host_key_fingerprint=? AND host=? AND port=? AND user=? AND status=?")
            .bind(status).bind(id).bind(&server.host_key_fingerprint).bind(&server.host)
            .bind(server.port).bind(&server.user).bind(&server.status).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        if result.is_ok() {
            let snapshot = json!({"node":node, "link":link}).to_string();
            if snapshot.len() > 4096 {
                return Err(StoreError::InvalidValue("node capabilities".into()));
            }
            sqlx::query("INSERT INTO server_probes(server_id,last_probe) VALUES (?,?) ON CONFLICT(server_id) DO UPDATE SET last_probe=excluded.last_probe,probed_at=CURRENT_TIMESTAMP")
                .bind(id).bind(snapshot).execute(&mut *tx).await?;
        }
        sqlx::query(
            "INSERT INTO probe_history(server_id,automatic,status,error,rtt_us,bytes_per_second,
            disk_available_bytes,disk_total_bytes,workspace_cleanup,artifact_quota,build_cache) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(id)
        .bind(actor.is_none())
        .bind(status)
        .bind(error)
        .bind(link["rtt_us"].as_i64())
        .bind(link["bytes_per_second"].as_i64())
        .bind(node["disk_available_bytes"].as_i64())
        .bind(node["disk_total_bytes"].as_i64())
        .bind(node.get("workspace_cleanup").map(Value::to_string))
        .bind(node.get("artifact_quota").map(Value::to_string))
        .bind(node.get("build_cache").map(Value::to_string))
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM probe_history WHERE server_id=? AND id <= (SELECT id FROM probe_history WHERE server_id=? ORDER BY id DESC LIMIT 1 OFFSET 96)")
            .bind(id).bind(id).execute(&mut *tx).await?;
        let mut event = json!({"event":"server.probed","server_id":id,"actor":actor,"automatic":actor.is_none(),"status":status,"error":error});
        if actor.is_some() && result.is_ok() {
            event["capabilities"] = node.clone();
            event["link"] = link.clone();
        } else if let Some(gc) = node.get("workspace_cleanup") {
            if gc["removed"] != 0 || gc["errors"] != 0 || gc["pressure"] == true {
                event["workspace_cleanup"] = gc.clone();
            }
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(event.to_string())
            .execute(&mut *tx)
            .await?;
        let row = sqlx::query_as("SELECT s.*,p.last_probe,p.probed_at FROM servers s LEFT JOIN server_probes p ON p.server_id=s.id WHERE s.id=?")
            .bind(id).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(row)
    }
}
