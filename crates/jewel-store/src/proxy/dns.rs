// SPDX-License-Identifier: GPL-3.0-or-later
use super::{ProxyRoute, Store, StoreError};
use jewel_core::registry::valid_operation;

fn validate(zone_id: &str, operation: &str, value: &str) -> Result<(), StoreError> {
    if zone_id.len() != 32
        || !zone_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || !valid_operation(operation)
        || value.len() != 43
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(StoreError::InvalidValue("DNS-01 challenge".into()));
    }
    Ok(())
}

async fn audit(
    tx: &mut sqlx::SqliteConnection,
    action: &str,
    host: &str,
) -> Result<(), StoreError> {
    let inserted = sqlx::query(
        "INSERT INTO audit_log(event) VALUES(json_object('kind','proxy','actor','system:acme','action',?,'host',?))",
    ).bind(action).bind(host).execute(tx).await?;
    if inserted.rows_affected() != 1 {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

impl Store {
    /// Reserve the single DNS write before sending a create request. The
    /// committed record is also the recovery information for a lost response.
    pub async fn begin_dns_challenge(
        &self,
        route: &ProxyRoute,
        zone_id: &str,
        operation: &str,
        value: &str,
    ) -> Result<(), StoreError> {
        validate(zone_id, operation, value)?;
        if route.source != "acme-dns01" {
            return Err(StoreError::Conflict);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        route.check_acme(&mut tx).await?;
        let inserted = sqlx::query(
            "INSERT INTO acme_dns_challenge(slot,hostname,zone_id,operation,value)
             VALUES(1,?,?,?,?) ON CONFLICT(slot) DO NOTHING",
        )
        .bind(&route.hostname)
        .bind(zone_id)
        .bind(operation)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        audit(&mut tx, "dns_begin", &route.hostname).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Returns (hostname, zone_id, operation, TXT value), independent of any
    /// subsequent changes to the approved route. No provider token is stored.
    pub async fn dns_challenge(
        &self,
    ) -> Result<Option<(String, String, String, String)>, StoreError> {
        let pending: Option<(String, String, String, String)> =
            sqlx::query_as("SELECT hostname,zone_id,operation,value FROM acme_dns_challenge")
                .fetch_optional(&self.pool)
                .await?;
        if let Some((_, zone, operation, value)) = &pending {
            validate(zone, operation, value)?;
        }
        Ok(pending)
    }

    /// An interrupted POST may still be in flight while a first GET looks empty.
    /// Do not release its reservation until one full propagation interval later.
    pub async fn dns_cleanup_due(&self, operation: &str) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT started <= unixepoch()-60 FROM acme_dns_challenge WHERE slot=1 AND operation=?",
        )
        .bind(operation)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Call only after the provider has confirmed cleanup for this operation.
    pub async fn finish_dns_challenge(&self, operation: &str) -> Result<(), StoreError> {
        if !valid_operation(operation) {
            return Err(StoreError::InvalidValue("DNS-01 operation".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let host: String = sqlx::query_scalar(
            "DELETE FROM acme_dns_challenge WHERE slot=1 AND operation=? RETURNING hostname",
        )
        .bind(operation)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        audit(&mut tx, "dns_finish", &host).await?;
        tx.commit().await?;
        Ok(())
    }
}
