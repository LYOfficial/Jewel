// SPDX-License-Identifier: GPL-3.0-or-later
//! An explicit grant binds one writer, feature branch and reviewed workflow.
//! Reserve delivery order under Git's ref lock. Only confirmed updates may
//! enter the scheduler. Job creation and consumption are one transaction.
use super::{admin_session, schedules::audit, CreateJobInput, Store, StoreError, WorkflowPin};
use serde::Serialize;
use serde_json::json;
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection, SqlitePool};
use uuid::Uuid;

pub(super) async fn migrate(pool: &SqlitePool, columns: &[String]) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (name, migration) in [
        ("push_oid", "ALTER TABLE jobs ADD COLUMN push_oid TEXT"),
        (
            "push_branch",
            "ALTER TABLE jobs ADD COLUMN push_branch TEXT",
        ),
    ] {
        if !columns.iter().any(|column| column == name) {
            sqlx::query(migration).execute(&mut *tx).await?;
        }
    }
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS push_grants (
        id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id), run_id TEXT NOT NULL REFERENCES runs(id),
        actor TEXT NOT NULL REFERENCES users(id), branch TEXT NOT NULL, revision TEXT NOT NULL,
        path TEXT NOT NULL, digest TEXT NOT NULL, watch TEXT NOT NULL, paused INTEGER NOT NULL DEFAULT 0,
        last_oid TEXT, outcome TEXT, UNIQUE(repository_id,watch,path));
        CREATE TABLE IF NOT EXISTS pending_pushes (
        id INTEGER PRIMARY KEY, receipt TEXT NOT NULL, grant_id TEXT NOT NULL REFERENCES push_grants(id) ON DELETE CASCADE,
        old_oid TEXT NOT NULL, new_oid TEXT NOT NULL, transport TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, UNIQUE(receipt,grant_id));
        CREATE INDEX IF NOT EXISTS pushes_by_grant ON pending_pushes(grant_id,done,id);
        CREATE INDEX IF NOT EXISTS pushes_due ON pending_pushes(id) WHERE done=0;
        CREATE TRIGGER IF NOT EXISTS revoke_pushes AFTER UPDATE OF is_superadmin,kind ON users
        WHEN NEW.is_superadmin=0 OR NEW.kind<>'human' BEGIN
          INSERT INTO audit_log(event) SELECT json_object('event','push.revoked','id',id,'actor',actor,'run_id',run_id)
            FROM push_grants WHERE actor=NEW.id AND NOT paused;
          UPDATE push_grants SET paused=1,outcome='revoked' WHERE actor=NEW.id AND NOT paused;
          DELETE FROM pending_pushes WHERE grant_id IN (SELECT id FROM push_grants WHERE actor=NEW.id);
        END;").execute(&mut *tx).await?;
    // Existing unconsumed receipts are immediately eligible after upgrade.
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_pushes') WHERE name='failures')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::raw_sql(
            "ALTER TABLE pending_pushes ADD COLUMN failures INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE pending_pushes ADD COLUMN due INTEGER NOT NULL DEFAULT 0;",
        )
        .execute(&mut *tx)
        .await?;
    }
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_pushes') WHERE name='confirmed')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        // Previous versions only wrote receipts after Git reported success.
        sqlx::raw_sql(
            "ALTER TABLE pending_pushes ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 1;
             ALTER TABLE pending_pushes ADD COLUMN prepared_at INTEGER;
             ALTER TABLE pending_pushes ADD COLUMN confirm_after INTEGER;
             ALTER TABLE pending_pushes ADD COLUMN unresolved INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE pending_pushes ADD COLUMN done_at INTEGER;
             UPDATE pending_pushes SET done_at=unixepoch() WHERE done=1;
             CREATE INDEX pushes_unconfirmed ON pending_pushes(confirm_after,id) WHERE done=0 AND confirmed=0;
             CREATE INDEX pushes_unresolved ON pending_pushes(id) WHERE done=1 AND confirmed=0 AND unresolved=1;
             CREATE INDEX pushes_finished ON pending_pushes(done_at) WHERE done=1;
             CREATE TRIGGER push_finished AFTER UPDATE OF done ON pending_pushes WHEN NEW.done=1 AND OLD.done=0 BEGIN
               UPDATE pending_pushes SET done_at=unixepoch() WHERE id=NEW.id;
             END;",
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[schema(as = PushGrant)]
pub struct Grant {
    pub id: String,
    pub run_id: String,
    pub actor: String,
    pub branch: String,
    pub revision: String,
    pub path: String,
    pub watch: String,
    pub paused: bool,
    #[schema(required = true)]
    pub last_oid: Option<String>,
    #[schema(required = true)]
    pub outcome: Option<String>,
    #[sqlx(default)]
    pub pending: i64,
    #[sqlx(default)]
    pub unconfirmed: i64,
    #[sqlx(default)]
    pub retrying: i64,
}

#[derive(sqlx::FromRow, Debug)]
pub struct Reservation {
    pub id: i64,
    pub grant_id: String,
    pub receipt: String,
    pub owner: String,
    pub name: String,
    pub watch: String,
    pub new_oid: String,
    pub expired: bool,
}

#[derive(sqlx::FromRow, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: i64,
    pub failures: i64,
    pub receipt: String,
    pub transport: String,
    pub grant_id: String,
    pub run_id: String,
    pub actor: String,
    pub branch: String,
    pub watch: String,
    pub path: String,
    pub digest: String,
    pub old_oid: String,
    pub new_oid: String,
}

pub enum Outcome<'a> {
    Queue(&'a [(&'a str, CreateJobInput<'a>)]),
    Filtered,
    LimitExceeded,
    Changed,
    Unavailable,
}

impl Store {
    pub async fn push_grants(&self, run: &str, session: &str) -> Result<Vec<Grant>, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        let grants = sqlx::query_as(
            "SELECT g.*,count(e.id) pending,count(e.id) FILTER (WHERE e.confirmed=0) unconfirmed,
                count(e.id) FILTER (WHERE e.failures>0) retrying FROM push_grants g
                LEFT JOIN pending_pushes e ON e.grant_id=g.id AND e.done=0
                WHERE g.run_id=? GROUP BY g.id ORDER BY g.path,g.watch",
        )
        .bind(run)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(grants)
    }

    pub async fn enable_push(
        &self,
        run: &str,
        session: &str,
        pin: WorkflowPin<'_>,
        watch: &str,
    ) -> Result<Grant, StoreError> {
        let WorkflowPin {
            branch,
            revision,
            path,
            digest,
        } = pin;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let grant:Grant=sqlx::query_as("INSERT INTO push_grants(id,repository_id,run_id,actor,branch,revision,path,digest,watch)
            SELECT ?,p.id,r.id,?,p.default_branch,?,?,?,? FROM runs r JOIN tasks t ON t.id=r.task_id JOIN repositories p ON p.id=t.repository_id
            WHERE r.id=? AND p.default_branch=? AND ? NOT IN ('main',p.default_branch)
            AND (SELECT count(*) FROM push_grants WHERE repository_id=p.id)<32 ON CONFLICT DO NOTHING RETURNING *")
            .bind(Uuid::now_v7().to_string()).bind(actor).bind(revision).bind(path).bind(digest).bind(watch).bind(run).bind(branch).bind(watch)
            .fetch_optional(&mut *tx).await?.ok_or_else(||StoreError::InvalidTransition("push grant conflict".into()))?;
        audit(
            &mut tx,
            json!({"event":"push.enabled","grant":grant,"digest":digest}),
        )
        .await?;
        tx.commit().await?;
        Ok(grant)
    }

    pub async fn stop_push(&self, run: &str, session: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let grant: Grant =
            sqlx::query_as("DELETE FROM push_grants WHERE run_id=? AND id=? RETURNING *")
                .bind(run)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        audit(
            &mut tx,
            json!({"event":"push.removed","actor":actor,"grant":grant}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    // Capture IDs before starting receive-pack. A later enable or re-enable
    // must not retroactively authorize an in-flight receive.
    pub async fn push_watches(
        &self,
        owner: &str,
        name: &str,
        user: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT g.id,g.watch FROM repositories p JOIN push_grants g ON p.id=g.repository_id
            WHERE p.owner=? AND p.name=? AND g.actor=? AND NOT g.paused",
        )
        .bind(owner)
        .bind(name)
        .bind(user)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn push_reservations(&self) -> Result<Vec<Reservation>, StoreError> {
        Ok(sqlx::query_as("SELECT e.id,e.receipt,e.grant_id,e.new_oid,g.watch,p.owner,p.name,
            e.prepared_at<=unixepoch()-660 expired FROM pending_pushes e
            JOIN push_grants g ON g.id=e.grant_id JOIN repositories p ON p.id=g.repository_id
            WHERE e.done=0 AND e.confirmed=0 AND e.confirm_after<=unixepoch() AND NOT g.paused
            AND NOT EXISTS(SELECT 1 FROM pending_pushes prev WHERE prev.grant_id=e.grant_id AND prev.done=0 AND prev.id<e.id)
            ORDER BY e.confirm_after,e.id LIMIT 8").fetch_all(&self.pool).await?)
    }

    pub async fn push_proof_needed(&self, receipt: &str, watch: &str) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pending_pushes e JOIN push_grants g ON g.id=e.grant_id
            WHERE e.receipt=? AND g.watch=? AND e.confirmed=0 AND e.done=0)",
        )
        .bind(receipt)
        .bind(watch)
        .fetch_one(&self.pool)
        .await?)
    }

    // A missing proof can be a receive still in progress. Wait past both
    // transports' 600s deadline before releasing an unproven reservation.
    pub async fn reconcile_push(
        &self,
        event: &Reservation,
        proven: bool,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let expired = event.expired && !proven;
        let changed = sqlx::query("UPDATE pending_pushes SET confirmed=?1,done=?2,unresolved=?2,due=CASE WHEN ?1 THEN 0 ELSE due END,confirm_after=unixepoch()+10
            WHERE id=?3 AND grant_id=?4 AND receipt=?5 AND new_oid=?6 AND done=0 AND confirmed=0 AND confirm_after<=unixepoch()
            AND (NOT ?2 OR prepared_at<=unixepoch()-660)
            AND EXISTS (SELECT 1 FROM push_grants g JOIN repositories p ON p.id=g.repository_id
                WHERE g.id=pending_pushes.grant_id AND NOT g.paused AND g.watch=?7 AND p.owner=?8 AND p.name=?9)")
            .bind(proven).bind(expired).bind(event.id).bind(&event.grant_id).bind(&event.receipt)
            .bind(&event.new_oid).bind(&event.watch).bind(&event.owner).bind(&event.name)
            .execute(&mut *tx).await?.rows_affected();
        if changed == 0 || (!proven && !expired) {
            tx.commit().await?;
            return Ok(false);
        }
        if expired {
            sqlx::query("UPDATE push_grants SET outcome='unconfirmed',last_oid=? WHERE id=?")
                .bind(&event.new_oid)
                .bind(&event.grant_id)
                .execute(&mut *tx)
                .await?;
        }
        audit(
            &mut tx,
            json!({"event":if proven {"push.recovered"} else {"push.unconfirmed"},
            "id":event.grant_id,"receipt":event.receipt,"branch":event.watch,"new":event.new_oid}),
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn prune_push_receipts(&self) -> Result<u64, StoreError> {
        sqlx::query("DELETE FROM webhook_receives WHERE expires<=unixepoch()")
            .execute(&self.pool)
            .await?;
        Ok(sqlx::query(
            "DELETE FROM pending_pushes WHERE id IN (SELECT id FROM pending_pushes
            WHERE done=1 AND done_at<unixepoch()-2592000 ORDER BY done_at LIMIT 256)",
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    pub async fn pending_pushes(&self) -> Result<Vec<Pending>, StoreError> {
        // A deferred receipt only blocks its own grant. Never let later pushes
        // on that grant pass it, or fill the page with ineligible successors.
        Ok(sqlx::query_as("SELECT e.*,g.run_id,g.actor,g.branch,g.watch,g.path,g.digest FROM pending_pushes e
            JOIN push_grants g ON g.id=e.grant_id WHERE e.done=0 AND e.confirmed=1 AND NOT g.paused AND e.due<=unixepoch()
            AND NOT EXISTS(SELECT 1 FROM pending_pushes prev WHERE prev.grant_id=e.grant_id AND prev.done=0 AND prev.id<e.id)
            ORDER BY e.id LIMIT 8")
            .fetch_all(&self.pool).await?)
    }

    pub async fn finish_push(
        &self,
        event: &Pending,
        outcome: Outcome<'_>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current:Option<Pending>=sqlx::query_as("SELECT e.*,g.run_id,g.actor,g.branch,g.watch,g.path,g.digest FROM pending_pushes e
            JOIN push_grants g ON g.id=e.grant_id WHERE NOT g.paused AND e.id=? AND e.confirmed=1 AND e.due<=unixepoch()
            AND e.id=(SELECT min(id) FROM pending_pushes WHERE grant_id=g.id AND done=0)")
            .bind(event.id).fetch_optional(&mut *tx).await?;
        if current.as_ref() != Some(event) {
            return Ok(());
        }
        let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM push_grants g JOIN users u ON u.id=g.actor
            JOIN runs r ON r.id=g.run_id JOIN tasks t ON t.id=r.task_id JOIN repositories p ON p.id=t.repository_id
            WHERE g.id=? AND u.kind='human' AND u.is_superadmin AND g.repository_id=p.id AND g.branch=p.default_branch AND g.watch NOT IN ('main',p.default_branch))")
            .bind(&event.grant_id).fetch_one(&mut *tx).await?;
        let mut ids = Vec::new();
        let result = if !allowed {
            "revoked"
        } else {
            match outcome {
                Outcome::Queue(jobs) => {
                    Self::validate_workflow(jobs, None)?;
                    let first = &jobs[0].1;
                    if first.run_id != event.run_id
                        || first.workflow_name != event.path
                        || first.trust_level != "presubmit"
                        || first.runner_server_id.is_some()
                    {
                        return Err(StoreError::Forbidden);
                    }
                    Self::enqueue_workflow_in(&mut tx, jobs, None, None, None).await?;
                    for (id, _) in jobs {
                        sqlx::query("UPDATE jobs SET push_oid=?,push_branch=? WHERE id=?")
                            .bind(&event.new_oid)
                            .bind(&event.watch)
                            .bind(*id)
                            .execute(&mut *tx)
                            .await?;
                        ids.push(*id);
                    }
                    "queued"
                }
                Outcome::Filtered => "filtered",
                Outcome::LimitExceeded => "limit_exceeded",
                Outcome::Changed => "changed",
                Outcome::Unavailable if event.failures < 5 => {
                    sqlx::query("UPDATE pending_pushes SET failures=failures+1,due=unixepoch()+(1 << failures) WHERE id=?")
                        .bind(event.id).execute(&mut *tx).await?;
                    tx.commit().await?;
                    return Ok(());
                }
                Outcome::Unavailable => "unavailable",
            }
        };
        let pause = matches!(result, "revoked" | "changed");
        sqlx::query("UPDATE pending_pushes SET done=1 WHERE grant_id=? AND done=0 AND (id=? OR ?)")
            .bind(&event.grant_id)
            .bind(event.id)
            .bind(pause)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE push_grants SET outcome=?,paused=?,last_oid=? WHERE id=?")
            .bind(result)
            .bind(pause)
            .bind(&event.new_oid)
            .bind(&event.grant_id)
            .execute(&mut *tx)
            .await?;
        audit(&mut tx,json!({"event":"push.processed","actor":event.actor,"run_id":event.run_id,"id":event.grant_id,
            "receipt":event.receipt,"retries":event.failures,"transport":event.transport,"path":event.path,"branch":event.watch,"old":event.old_oid,"new":event.new_oid,"outcome":result,"jobs":ids})).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Prepared,
    Committed,
    Aborted,
}

// Never run migrations or create a database from a hook. Only prepared may
// insert a row; late callbacks cannot resurrect a revoked or pruned receipt.
pub async fn record(
    db: &std::path::Path,
    ids: &[String],
    receipt: &str,
    transport: &str,
    updates: &std::collections::HashMap<String, (String, String)>,
    phase: Phase,
) -> Result<Vec<String>, StoreError> {
    let mut conn =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(db)).await?;
    let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
    let mut watches = std::collections::BTreeSet::new();
    for id in ids {
        let watch: Option<String> =
            sqlx::query_scalar("SELECT watch FROM push_grants WHERE id=? AND NOT paused")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(watch) = watch else { continue };
        let Some((old, new)) = updates.get(&watch) else {
            continue;
        };
        match phase {
            Phase::Prepared => {
                // Keep unconfirmed rows ineligible even after a binary downgrade.
                sqlx::query("INSERT INTO pending_pushes(receipt,grant_id,old_oid,new_oid,transport,confirmed,prepared_at,confirm_after,due)
                    VALUES(?,?,?,?,?,0,unixepoch(),unixepoch()+5,9223372036854775807) ON CONFLICT DO NOTHING")
                    .bind(receipt).bind(id).bind(old).bind(new).bind(transport).execute(&mut *tx).await?;
                watches.insert(watch);
            }
            Phase::Committed | Phase::Aborted => {
                let sql = if phase == Phase::Committed {
                    "UPDATE pending_pushes SET confirmed=1,due=0 WHERE receipt=? AND grant_id=? AND old_oid=? AND new_oid=? AND transport=? AND confirmed=0 AND done=0"
                } else {
                    "DELETE FROM pending_pushes WHERE receipt=? AND grant_id=? AND old_oid=? AND new_oid=? AND transport=? AND confirmed=0 AND done=0"
                };
                sqlx::query(sql)
                    .bind(receipt)
                    .bind(id)
                    .bind(old)
                    .bind(new)
                    .bind(transport)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    tx.commit().await?;
    Ok(watches.into_iter().collect())
}
