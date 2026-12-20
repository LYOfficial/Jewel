// SPDX-License-Identifier: GPL-3.0-or-later
//! Untrusted HTML declared by a successful PR check in its retained stdout.
use super::{ReplayReader, Store, StoreError};
use serde::Serialize;
use sqlx::{Sqlite, Transaction};

#[cfg(test)]
mod tests;

const MAX_SEGMENTS: i64 = 256;
const MAX_STDOUT: i64 = 256 * 1024;
const MAX_HTML: usize = 128 * 1024;
const MARKER: &str = "JEWEL_PREVIEW_HTML ";

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct CheckPreview {
    pub job_id: String,
    pub run_id: String,
    pub state_version: i64,
    pub attempt: i64,
    pub pr_id: String,
    pub source_oid: String,
    pub target_oid: String,
    /// Job-supplied content. Render only in an isolated, network-disabled sandbox.
    #[sqlx(skip)]
    pub html: String,
}

impl Store {
    pub async fn check_preview(
        &self,
        id: &str,
        reader: &ReplayReader,
    ) -> Result<CheckPreview, StoreError> {
        reader.session_hash()?;
        let mut tx = self.pool.begin().await?;
        reader.check_job(&mut tx, id).await?;
        let mut preview: CheckPreview = sqlx::query_as(
            "SELECT j.id AS job_id,j.run_id,j.state_version,j.attempts AS attempt,
                    c.pr_id,c.source_oid,c.target_oid
             FROM jobs j JOIN workflow_checks c ON c.job_id=j.id
             JOIN job_attempts a ON a.job_id=j.id AND a.attempt=j.attempts
             WHERE j.id=? AND j.trust_level='presubmit' AND j.state='succeeded'
               AND a.role='worker' AND a.state='succeeded' AND a.ended_at>=a.claimed_at
               AND a.server_id=j.runner_server_id AND a.server_id<>''
               AND NOT EXISTS(SELECT 1 FROM job_attempts WHERE job_id=j.id AND attempt>j.attempts)
               AND NOT EXISTS(SELECT 1 FROM trusted_jobs WHERE job_id=j.id)
               AND NOT EXISTS(SELECT 1 FROM merge_check_jobs WHERE job_id=j.id)
               AND NOT EXISTS(SELECT 1 FROM dispatched_jobs WHERE job_id=j.id)
               AND NOT (j.workflow_name='Jewel required' AND j.job_key='required-'||j.id)
               AND NOT EXISTS(SELECT 1 FROM job_log_retention WHERE job_id=j.id AND purge_before IS NOT NULL)
               AND octet_length(c.source_oid) IN (40,64)
               AND octet_length(c.target_oid)=octet_length(c.source_oid)
               AND c.source_oid=lower(hex(unhex(c.source_oid)))
               AND c.target_oid=lower(hex(unhex(c.target_oid)))",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let stdout = final_stdout(&mut tx, id, preview.attempt).await?;
        tx.commit().await?;
        preview.html = extract_html(&stdout)
            .ok_or(StoreError::NotFound)?
            .to_owned();
        Ok(preview)
    }
}

async fn final_stdout(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    attempt: i64,
) -> Result<Vec<u8>, StoreError> {
    // octet_length(column) reads SQLite's record header without loading the text.
    // NULL flags an expiry or ambiguous ownership. Never splice across such a row,
    // even if the remaining bytes would form a valid marker.
    let sizes: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT CASE WHEN attempt=?2 AND stream='stdout' THEN octet_length(content) END
         FROM job_logs WHERE job_id=?1 AND sequence>=0 AND (
             (attempt=?2 AND stream='stdout') OR stream='expired' OR attempt IS NULL OR attempt>?2
             OR (attempt<?2 AND sequence>(SELECT min(sequence) FROM job_logs WHERE job_id=?1 AND attempt=?2))
         ) ORDER BY sequence LIMIT ?3",
    )
    .bind(id)
    .bind(attempt)
    .bind(MAX_SEGMENTS + 1)
    .fetch_all(&mut **tx)
    .await?;
    if sizes.len() > MAX_SEGMENTS as usize
        || sizes
            .into_iter()
            .sum::<Option<i64>>()
            .is_none_or(|n| !(1..=MAX_STDOUT).contains(&n))
    {
        return Err(StoreError::NotFound);
    }
    // Same snapshot and order as the size check. Decode only after joining, so
    // neither a segment boundary nor a different stream creates a line break.
    let segments: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT CAST(content AS BLOB) FROM job_logs
         WHERE job_id=? AND sequence>=0 AND attempt=? AND stream='stdout' ORDER BY sequence LIMIT ?",
    )
    .bind(id)
    .bind(attempt)
    .bind(MAX_SEGMENTS)
    .fetch_all(&mut **tx)
    .await?;
    Ok(segments.concat())
}

fn extract_html(stdout: &[u8]) -> Option<&str> {
    let mut html = None;
    for line in std::str::from_utf8(stdout).ok()?.split_inclusive('\n') {
        if let Some(body) = line.strip_prefix(MARKER) {
            let body = body.strip_suffix('\n')?;
            if html.is_some()
                || body.len() > MAX_HTML
                || body.contains(['\r', '\0'])
                || body.trim().is_empty()
            {
                return None;
            }
            html = Some(body);
        } else if line.starts_with("JEWEL_PREVIEW_HTML") || MARKER.starts_with(line) {
            return None;
        }
    }
    html
}
