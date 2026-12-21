// SPDX-License-Identifier: GPL-3.0-or-later
//! Durable repository outbox. Network requests never hold a SQLite transaction.
use super::*;
use serde_json::json;
use sqlx::{Connection, SqliteConnection};
use utoipa::ToSchema;

#[cfg(test)]
mod history_tests;

#[derive(Serialize, Deserialize, ToSchema, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    Push,
    Pr,
    Review,
    Run,
    Deploy,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Webhook {
    pub id: String,
    pub host: String,
    #[sqlx(json)]
    pub events: Vec<Event>,
    pub paused: bool,
    pub dropped: i64,
    pub created_at: String,
    pub pending: i64,
    #[sqlx(skip)]
    pub recent: Vec<Delivery>,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct Delivery {
    #[schema(pattern = "^[0-9a-f]{32}$")]
    pub id: String,
    #[schema(pattern = "^(ping|push|pr|review|run|deploy)$")]
    pub event: String,
    pub created_at: String,
    #[schema(pattern = "^(pending|delivered|failed)$")]
    pub state: String,
    #[schema(minimum = 0, maximum = 5)]
    pub attempts: i64,
    #[schema(required = true)]
    pub status: Option<i64>,
    #[schema(required = true)]
    pub error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct DeliveryPage {
    pub hook_id: String,
    pub failed: bool,
    /// Newest first, in enqueue order.
    #[schema(max_items = 20)]
    pub items: Vec<Delivery>,
    /// Last returned delivery ID, present only when older matches exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, required = false, pattern = "^[0-9a-f]{32}$")]
    pub next_before: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct WebhookReceipt {
    pub id: String,
    /// Use the literal string as the HMAC key. Returned only on creation.
    pub secret: String,
}

#[derive(sqlx::FromRow)]
pub struct Claim {
    pub id: String,
    pub hook: String,
    pub repository_id: String,
    pub event: String,
    pub created_at: String,
    pub payload: String,
    pub attempts: i64,
    pub host: String,
    sealed: Vec<u8>,
}

impl Claim {
    pub fn destination(&self, key: &MasterKey) -> Result<(String, String), StoreError> {
        let aad = format!("webhook:{}:{}:{}", self.repository_id, self.hook, self.host);
        serde_json::from_slice(&key.open(&self.sealed, aad.as_bytes())?)
            .map_err(|_| StoreError::Encryption)
    }
}

async fn authorize(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    session: &str,
    repo: &str,
) -> Result<String, StoreError> {
    let actor = admin_session(tx, session).await?;
    sqlx::query("SELECT id FROM active_repositories WHERE id=?")
        .bind(repo)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)?;
    Ok(actor)
}

impl Store {
    pub async fn webhooks(&self, session: &str, repo: &str) -> Result<Vec<Webhook>, StoreError> {
        let mut tx = self.pool.begin().await?;
        authorize(&mut tx, session, repo).await?;
        let mut items:Vec<Webhook>=sqlx::query_as("SELECT w.*, (SELECT count(*) FROM webhook_deliveries WHERE hook=w.id AND state='pending') pending
            FROM webhooks w WHERE repository_id=? ORDER BY id DESC").bind(repo).fetch_all(&mut *tx).await?;
        for item in &mut items {
            item.recent=sqlx::query_as("SELECT id,event,created_at,state,attempts,status,error FROM webhook_deliveries WHERE hook=? ORDER BY seq DESC LIMIT 20")
                .bind(&item.id).fetch_all(&mut *tx).await?;
        }
        Ok(items)
    }

    pub async fn webhook_history(
        &self,
        session: &str,
        repo: &str,
        hook: &str,
        failed: bool,
        before: Option<&str>,
    ) -> Result<DeliveryPage, StoreError> {
        let mut tx = self.pool.begin().await?;
        authorize(&mut tx, session, repo).await?;
        sqlx::query("SELECT 1 FROM webhooks WHERE repository_id=? AND id=?")
            .bind(repo)
            .bind(hook)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;

        let mut query = sqlx::QueryBuilder::new(
            "SELECT id,event,created_at,state,attempts,status,error FROM webhook_deliveries WHERE hook=",
        );
        query.push_bind(hook);
        if failed {
            query.push(" AND state='failed'");
        }
        if let Some(id) = before {
            if id.len() != 32 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(StoreError::NotFound);
            }
            // Resolve in the same snapshot as the page: retention may remove a cursor.
            let seq: i64 = sqlx::query_scalar(
                "SELECT seq FROM webhook_deliveries WHERE id=? AND hook=? AND (NOT ? OR state='failed')",
            )
            .bind(id)
            .bind(hook)
            .bind(failed)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
            query.push(" AND seq<").push_bind(seq);
        }
        let mut items: Vec<Delivery> = query
            .push(" ORDER BY seq DESC LIMIT 21")
            .build_query_as()
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let next_before = if items.len() > 20 {
            items.truncate(20);
            items.last().map(|item| item.id.clone())
        } else {
            None
        };
        Ok(DeliveryPage {
            hook_id: hook.into(),
            failed,
            items,
            next_before,
        })
    }

    pub async fn add_webhook(
        &self,
        session: &str,
        repo: &str,
        host: &str,
        url: &str,
        mut events: Vec<Event>,
        key: &MasterKey,
    ) -> Result<WebhookReceipt, StoreError> {
        events.sort();
        if events.is_empty() || events.windows(2).any(|w| w[0] == w[1]) {
            return Err(StoreError::InvalidValue("webhook_events".into()));
        }
        let id = uuid::Uuid::now_v7().to_string();
        let secret = hex::encode(rand::random::<[u8; 32]>());
        let aad = format!("webhook:{repo}:{id}:{host}");
        let sealed = key.seal(json!([url, secret]).to_string().as_bytes(), aad.as_bytes())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authorize(&mut tx, session, repo).await?;
        let inserted=sqlx::query("INSERT INTO webhooks(id,repository_id,host,sealed,events) SELECT ?,?,?,?,?
            WHERE (SELECT count(*) FROM webhooks WHERE repository_id=?)<8 AND (SELECT count(*) FROM webhooks)<128")
            .bind(&id).bind(repo).bind(host).bind(sealed).bind(sqlx::types::Json(&events)).bind(repo).execute(&mut *tx).await?;
        if inserted.rows_affected() == 0 {
            return Err(StoreError::Conflict);
        }
        schedules::audit(&mut tx,json!({"event":"webhook.created","actor":actor,"repository_id":repo,"hook":id,"events":events})).await?;
        tx.commit().await?;
        Ok(WebhookReceipt { id, secret })
    }

    pub async fn webhook_action(
        &self,
        session: &str,
        repo: &str,
        id: &str,
        action: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authorize(&mut tx, session, repo).await?;
        let paused: bool =
            sqlx::query_scalar("SELECT paused FROM webhooks WHERE id=? AND repository_id=?")
                .bind(id)
                .bind(repo)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        match action {
            "remove"=>{sqlx::query("DELETE FROM webhooks WHERE id=?").bind(id).execute(&mut *tx).await?;},
            "test" if !paused=>{
                if sqlx::query("INSERT INTO webhook_deliveries(hook,event,payload) SELECT ?,'ping','{}'
                    WHERE NOT EXISTS(SELECT 1 FROM webhook_deliveries WHERE hook=? AND event='ping' AND state='pending')")
                    .bind(id).bind(id).execute(&mut *tx).await?.rows_affected()==0{return Err(StoreError::Conflict);}
            },
            "resume" if paused=>{sqlx::query("UPDATE webhooks SET paused=0 WHERE id=?").bind(id).execute(&mut *tx).await?;},
            _=>return Err(StoreError::Conflict),
        }
        schedules::audit(&mut tx,json!({"event":format!("webhook.{action}"),"actor":actor,"repository_id":repo,"hook":id})).await?;
        tx.commit().await?;
        Ok(())
    }

    // Restore must not replay pending external side effects on a second host.
    pub async fn pause_restored_webhooks(path: &Path) -> Result<(), StoreError> {
        let mut db =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path)).await?;
        let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE webhooks SET paused=1")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM webhook_deliveries WHERE state='pending'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM webhook_receives")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        db.close().await?;
        Ok(())
    }

    pub async fn due_webhook(&self) -> Result<Option<Claim>, StoreError> {
        // Do not take a writer lock on empty ticks. The attempt is also the
        // fencing token; a crashed final attempt cannot be retried forever.
        // Pick the least recently served destination, then its oldest due row.
        // A full queue for one slow receiver must not monopolize all workers.
        let Some((id, hook)) = sqlx::query_as::<_, (String,String)>(
            "SELECT d.id,w.id FROM webhooks w JOIN webhook_deliveries d ON d.seq=(
                SELECT seq FROM webhook_deliveries WHERE hook=w.id AND state='pending' AND due<=unixepoch()
                ORDER BY due,seq LIMIT 1)
             WHERE NOT w.paused ORDER BY w.last_claim,d.due,d.seq LIMIT 1")
            .fetch_optional(&self.pool).await? else {return Ok(None)};
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let attempts:Option<i64>=sqlx::query_scalar("UPDATE webhook_deliveries SET attempts=attempts+1,due=unixepoch()+60,leased=1
            WHERE id=? AND state='pending' AND due<=unixepoch() AND hook IN (SELECT id FROM webhooks WHERE NOT paused) RETURNING attempts")
            .bind(&id).fetch_optional(&mut *tx).await?;
        let Some(attempts) = attempts else {
            return Ok(None);
        };
        sqlx::query(
            "UPDATE webhooks SET last_claim=(SELECT max(last_claim)+1 FROM webhooks) WHERE id=?",
        )
        .bind(hook)
        .execute(&mut *tx)
        .await?;
        if attempts > 5 {
            sqlx::query("UPDATE webhook_deliveries SET state='failed',leased=0,attempts=5,status=NULL,error='interrupted' WHERE id=?").bind(id).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(None);
        }
        let item=sqlx::query_as("SELECT d.*,w.repository_id,w.host,w.sealed FROM webhook_deliveries d JOIN webhooks w ON w.id=d.hook WHERE d.id=?")
            .bind(id).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(Some(item))
    }

    pub async fn webhook_active(&self, item: &Claim) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM webhook_deliveries d JOIN webhooks w ON w.id=d.hook
            WHERE d.id=? AND d.attempts=? AND d.state='pending' AND d.leased AND d.due>unixepoch() AND NOT w.paused)")
            .bind(&item.id).bind(item.attempts).fetch_one(&self.pool).await?)
    }

    pub async fn finish_webhook(
        &self,
        item: &Claim,
        result: Result<u16, &'static str>,
    ) -> Result<(), StoreError> {
        let (state, error) = match result {
            Ok(200..=299) => ("delivered", None),
            _ => (
                if item.attempts >= 5 {
                    "failed"
                } else {
                    "pending"
                },
                Some(result.err().unwrap_or("http")),
            ),
        };
        let delay = [5, 30, 120, 600, 0][(item.attempts - 1) as usize];
        sqlx::query(
            "UPDATE webhook_deliveries SET state=?,status=?,error=?,due=unixepoch()+?,leased=0
            WHERE id=? AND state='pending' AND attempts=? AND leased AND due>unixepoch()",
        )
        .bind(state)
        .bind(result.ok().map(i64::from))
        .bind(error)
        .bind(delay)
        .bind(&item.id)
        .bind(item.attempts)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn push_webhooks(&self, owner: &str, name: &str) -> Result<Vec<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT w.id FROM webhooks w JOIN repositories r ON r.id=w.repository_id
            WHERE r.owner=? AND r.name=? AND NOT paused AND 'push' IN (SELECT value FROM json_each(w.events))")
            .bind(owner).bind(name).fetch_all(&self.pool).await?)
    }

    pub async fn end_webhook_receive(&self, receipt: uuid::Uuid) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM webhook_receives WHERE receipt=?")
            .bind(receipt.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[derive(Default)]
pub struct PushBatch {
    updates: Vec<(String, String, String)>,
    overflow: i64,
}

type Fingerprints = std::collections::HashSet<String>;

fn fingerprint((reference, before, after): &(String, String, String)) -> String {
    // Both OIDs have exactly 40 bytes.
    hex::encode(Sha256::digest(format!("{before}{after}{reference}")))
}

impl PushBatch {
    pub fn add(&mut self, reference: &str, before: &str, after: &str) {
        if self.updates.len() < 1024 {
            self.updates
                .push((reference.into(), before.into(), after.into()));
        } else {
            self.overflow += 1;
        }
    }

    // Never mistake a packed-refs rewrite, symbolic target or an unrelated
    // internal Git transaction for an update requested by this receive-pack.
    pub async fn reserve(&self, db: &Path, receipt: uuid::Uuid) -> Result<(), StoreError> {
        let remaining = (self.overflow == 0).then(|| {
            self.updates
                .iter()
                .map(fingerprint)
                .collect::<Fingerprints>()
        });
        let mut conn =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(db)).await?;
        let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM webhook_receives WHERE expires<=unixepoch()")
            .execute(&mut *tx)
            .await?;
        let result = sqlx::query(
            "INSERT INTO webhook_receives(receipt,remaining,expires)
            SELECT ?,?,unixepoch()+660 WHERE (SELECT count(*) FROM webhook_receives)<256",
        )
        .bind(receipt.to_string())
        .bind(sqlx::types::Json(remaining))
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    // Committed and post-receive are independent positive acknowledgments.
    // Consume each pin in the same transaction as fan-out. Never recover by
    // comparing a ref's current OID: a later writer could have installed it.
    pub async fn confirm(
        self,
        db: &Path,
        ids: &str,
        receipt: uuid::Uuid,
        last: bool,
    ) -> Result<(), StoreError> {
        if !last && self.updates.is_empty() {
            return Ok(());
        }
        let receipt = receipt.to_string();
        let mut conn =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(db)).await?;
        let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
        let Some(sqlx::types::Json(mut remaining)) =
            sqlx::query_scalar::<_, sqlx::types::Json<Option<Fingerprints>>>(
                "SELECT remaining FROM webhook_receives WHERE receipt=? AND expires>unixepoch()",
            )
            .bind(&receipt)
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(());
        };
        if remaining.is_none() && !last {
            return Ok(());
        }
        let payloads: Vec<_> = self.updates.into_iter()
            .filter(|u| remaining.as_mut().is_none_or(|pins| pins.remove(&fingerprint(u))))
            .map(|(reference,before,after)| json!({"receipt":receipt,"ref":reference,"before":before,"after":after}))
            .collect();
        if !payloads.is_empty() {
            sqlx::query(
                "INSERT INTO webhook_deliveries(hook,event,payload)
                SELECT w.id,'push',p.value FROM webhooks w CROSS JOIN json_each(?) p
                WHERE w.id IN (SELECT value FROM json_each(?)) AND NOT w.paused
                AND 'push' IN (SELECT value FROM json_each(w.events))",
            )
            .bind(sqlx::types::Json(payloads))
            .bind(ids)
            .execute(&mut *tx)
            .await?;
        }
        if last && self.overflow != 0 {
            sqlx::query(
                "UPDATE webhooks SET dropped=dropped+? WHERE id IN (SELECT value FROM json_each(?))
                AND NOT paused AND 'push' IN (SELECT value FROM json_each(events))",
            )
            .bind(self.overflow)
            .bind(ids)
            .execute(&mut *tx)
            .await?;
        }
        if last || remaining.as_ref().is_some_and(Fingerprints::is_empty) {
            sqlx::query("DELETE FROM webhook_receives WHERE receipt=?")
                .bind(receipt)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("UPDATE webhook_receives SET remaining=? WHERE receipt=?")
                .bind(sqlx::types::Json(remaining))
                .bind(receipt)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
