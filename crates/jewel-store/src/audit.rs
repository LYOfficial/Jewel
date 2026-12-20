// SPDX-License-Identifier: GPL-3.0-or-later
//! Append-only events and a bounded, metadata-only view for human administrators.
use super::*;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    // REPLACE can implicitly delete a row without firing DELETE triggers when
    // recursive_triggers is off. Reject collisions before conflict handling.
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS audit_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT, event TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
         CREATE TRIGGER IF NOT EXISTS audit_no_update BEFORE UPDATE ON audit_log
            BEGIN SELECT RAISE(ABORT,'audit log is append only'); END;
         CREATE TRIGGER IF NOT EXISTS audit_no_delete BEFORE DELETE ON audit_log
            BEGIN SELECT RAISE(ABORT,'audit log is append only'); END;
         CREATE TRIGGER IF NOT EXISTS audit_no_replace BEFORE INSERT ON audit_log
            WHEN EXISTS(SELECT 1 FROM audit_log WHERE id=NEW.id)
            BEGIN SELECT RAISE(ABORT,'audit log is append only'); END;
         CREATE TRIGGER IF NOT EXISTS audit_order AFTER INSERT ON audit_log
            WHEN NEW.id <= 0 OR EXISTS(SELECT 1 FROM audit_log WHERE id>NEW.id)
            BEGIN SELECT RAISE(ABORT,'audit log is append only'); END;",
    )
    .execute(pool)
    .await?;
    // Large, server-authored changes can carry a small immutable search envelope.
    // Keep the existing scan bound even for malformed or client-supplied events.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('audit_log') WHERE name='summary')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query("ALTER TABLE audit_log ADD COLUMN summary TEXT CHECK(length(CAST(summary AS BLOB))<=1024)")
            .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AuditSearch {
    /// Literal substring of the event code, actor ID, current login or resource ID.
    #[schema(max_length = 128)]
    pub q: Option<String>,
    /// Exclusive decimal cursor returned by the previous page.
    pub before: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct AuditPage {
    pub items: Vec<AuditEntry>,
    /// May be present even on an empty filtered page. Continue until null.
    pub next: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct AuditEntry {
    id: String,
    created_at: String,
    event: String,
    actor: Option<String>,
    username: Option<String>,
    resource_id: Option<String>,
}

impl Store {
    pub async fn submit_audit(
        &self,
        session: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<(), StoreError> {
        let reader = ReplayReader::capture(session)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if reader.operator(&mut tx).await?.member().is_some() {
            return Err(StoreError::Forbidden);
        }
        schedules::audit(
            &mut tx,
            serde_json::json!({
                "event":"client.submitted", "actor":reader.actor(), "payload":payload
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn search_audit(
        &self,
        session: &str,
        search: AuditSearch,
    ) -> Result<AuditPage, StoreError> {
        let q = search.q.unwrap_or_default();
        if q.chars().count() > 128 || q.chars().any(char::is_control) {
            return Err(StoreError::InvalidValue("audit search".into()));
        }
        let last = match search.before {
            None => i64::MAX,
            Some(cursor) => {
                cursor
                    .parse::<i64>()
                    .ok()
                    .filter(|n| *n > 0 && n.to_string() == cursor)
                    .ok_or_else(|| StoreError::InvalidValue("audit cursor".into()))?
                    - 1
            }
        };
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        // Limit the primary-key walk before extracting metadata. Do not search
        // raw JSON: even a hit count could disclose private payload contents.
        let rows: Vec<AuditRow> = sqlx::query_as(
            "WITH recent AS MATERIALIZED (
                SELECT id,created_at,CASE WHEN summary IS NOT NULL AND json_valid(summary) THEN summary
                   WHEN length(CAST(event AS BLOB))<=65536 THEN CASE WHEN json_valid(event) THEN event END END AS e
                FROM audit_log WHERE id<=? ORDER BY id DESC LIMIT 257)
             SELECT w.id,w.created_at,CASE WHEN json_type(e,'$.event')='text' THEN e->>'$.event'
                WHEN json_type(e,'$.event') IS NULL AND json_type(e,'$.kind')='text' THEN e->>'$.kind' END AS event,
                CAST(e->>'$.actor' AS TEXT) AS actor,u.username,
                CAST(coalesce(e->>'$.deployment_id',e->>'$.job_id',e->>'$.pull_request_id',e->>'$.pr_id',e->>'$.issue_id',
                         e->>'$.run_id',e->>'$.repository_id',e->>'$.server_id',e->>'$.organization_id',
                         e->>'$.task_id',e->>'$.model_id',e->>'$.registry_id',e->>'$.id') AS TEXT) AS resource_id
             FROM recent w LEFT JOIN users u ON u.id=(e->>'$.actor') ORDER BY w.id DESC",
        ).bind(last).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let mut page = AuditPage {
            items: Vec::new(),
            next: None,
        };
        let q = q.trim().to_ascii_lowercase();
        let mut previous = None;
        for (index, row) in rows.into_iter().enumerate() {
            if index == 256 || page.items.len() == 25 {
                page.next = previous;
                break;
            }
            let entry = row.summary();
            previous = Some(entry.id.clone());
            if q.is_empty()
                || [
                    Some(&entry.event),
                    entry.actor.as_ref(),
                    entry.username.as_ref(),
                    entry.resource_id.as_ref(),
                ]
                .into_iter()
                .flatten()
                .any(|s| s.to_ascii_lowercase().contains(&q))
            {
                page.items.push(entry);
            }
        }
        // Recheck on a new snapshot so a revocation during the scan wins.
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        tx.commit().await?;
        Ok(page)
    }
}

#[derive(sqlx::FromRow)]
struct AuditRow {
    id: i64,
    created_at: String,
    event: Option<String>,
    actor: Option<String>,
    username: Option<String>,
    resource_id: Option<String>,
}

impl AuditRow {
    fn summary(self) -> AuditEntry {
        let event = self.event.filter(|s| {
            !s.is_empty()
                && s.len() <= 96
                && s.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_')
                })
        });
        let username = self.username.filter(|_| event.is_some());
        let actor = self.actor.filter(|a| {
            event.is_some()
                && (username.is_some()
                    || matches!(a.as_str(), "system" | "api-token" | "service")
                    || uuid::Uuid::parse_str(a).is_ok())
        });
        let resource_id = self.resource_id.filter(|id| {
            event
                .as_deref()
                .is_some_and(|code| code != "client.submitted")
                && uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == *id)
        });
        AuditEntry {
            id: self.id.to_string(),
            created_at: self.created_at,
            event: event.unwrap_or_else(|| "unclassified".into()),
            actor,
            username,
            resource_id,
        }
    }
}
