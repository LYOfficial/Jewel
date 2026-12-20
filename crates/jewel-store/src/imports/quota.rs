// SPDX-License-Identifier: GPL-3.0-or-later
//! Item state is the ledger: a cancelled batch can still contain published Git trees.
use super::*;
use sqlx::Row;
use std::future::poll_fn;

#[cfg(test)]
mod tests;

pub const IMPORT_QUOTA_UNKNOWN: &str = "import_quota_unknown";
pub const IMPORT_QUOTA_EXCEEDED: &str = "import_quota_exceeded";

fn unknown() -> StoreError {
    StoreError::InvalidValue(IMPORT_QUOTA_UNKNOWN.into())
}

fn estimate(plan: &Plan) -> Result<u64, StoreError> {
    plan.size_kib.checked_mul(1024).ok_or_else(unknown)
}

// Older reports need only the original Git byte count. Read it as a u64
// directly from JSON: SQLite's numeric coercions can round large integers.
#[derive(Deserialize)]
struct GitSize {
    bytes: u64,
}

async fn usage(
    conn: &mut SqliteConnection,
    publishing: Option<&str>,
) -> Result<(u64, u64), StoreError> {
    // One snapshot, streaming even for a long history. A missing result must
    // remain visible, including for the item whose estimate will be replaced.
    let mut rows = sqlx::query(
        "SELECT i.state='succeeded' AS published, i.id IS ? AS replacing,
                i.source_url, i.target_owner, i.target_name,
                CASE WHEN i.state='succeeded' THEN r.summary ELSE r.plan END AS evidence
         FROM import_items i LEFT JOIN import_results r ON r.item_id=i.id
         WHERE i.state IN ('succeeded','queued','running')",
    )
    .bind(publishing)
    .fetch(conn);
    let (mut used, mut reserved) = (0_u64, 0_u64);
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let row = row?;
        let text = |column: &str| row.try_get::<&str, _>(column).map_err(|_| unknown());
        let raw = text("evidence")?;
        if !raw.trim_start().starts_with('{') {
            return Err(unknown());
        }
        if row.try_get::<bool, _>("published")? {
            let size: GitSize = serde_json::from_str(raw).map_err(|_| unknown())?;
            used = used.checked_add(size.bytes).ok_or_else(unknown)?;
        } else {
            let plan: Plan = serde_json::from_str(raw).map_err(|_| unknown())?;
            // A runnable item cannot be skipped or refer to a different plan.
            if plan.skip
                || plan.source != text("source_url")?
                || plan.owner != text("target_owner")?
                || plan.name != text("target_name")?
            {
                return Err(unknown());
            }
            let bytes = estimate(&plan)?;
            if !row.try_get::<bool, _>("replacing")? {
                reserved = reserved.checked_add(bytes).ok_or_else(unknown)?;
            }
        }
    }
    used.checked_add(reserved).ok_or_else(unknown)?;
    Ok((used, reserved))
}

impl Store {
    /// Site-wide (published Git bytes, pending estimated bytes), across all accounts.
    pub async fn import_quota_usage(&self) -> Result<(u64, u64), StoreError> {
        usage(&mut *self.pool.acquire().await?, None).await
    }
}

fn check(used: u64, reserved: u64, additional: u64, total_bytes: u64) -> Result<(), StoreError> {
    let projected = used
        .checked_add(reserved)
        .and_then(|n| n.checked_add(additional))
        .ok_or_else(unknown)?;
    if projected > total_bytes {
        return Err(StoreError::InvalidValue(IMPORT_QUOTA_EXCEEDED.into()));
    }
    Ok(())
}

pub(super) async fn check_enqueue(
    conn: &mut SqliteConnection,
    plans: &[Plan],
    total_bytes: u64,
) -> Result<(), StoreError> {
    if total_bytes == 0 {
        return Ok(());
    }
    let additional = plans.iter().filter(|p| !p.skip).try_fold(0_u64, |n, p| {
        n.checked_add(estimate(p)?).ok_or_else(unknown)
    })?;
    let (used, reserved) = usage(conn, None).await?;
    check(used, reserved, additional, total_bytes)
}

pub(super) async fn check_publish(
    conn: &mut SqliteConnection,
    item: &str,
    summary: &Value,
    total_bytes: u64,
) -> Result<(), StoreError> {
    if total_bytes == 0 {
        return Ok(());
    }
    let actual = summary["bytes"].as_u64().ok_or_else(unknown)?;
    let (used, reserved) = usage(conn, Some(item)).await?;
    check(used, reserved, actual, total_bytes)
}
