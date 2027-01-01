// SPDX-License-Identifier: GPL-3.0-or-later
//! Write-only workflow settings. Each replacement has a new identity and data key.
use super::{admin_session, schedules::audit, MasterKey, Store, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

mod trusted;
pub use trusted::{Approval, Binding, PostMerge, Reference};

/// Live authorization and the workspace share for the same claimed attempt.
#[derive(Debug, Clone, Copy)]
pub struct AttemptPolicy {
    pub trusted: bool,
    pub workspace_limit_bytes: Option<i64>,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS workflow_values (
        scope TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('secret','variable')), name TEXT NOT NULL,
        revision TEXT NOT NULL UNIQUE, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        wrapped_key BLOB NOT NULL, ciphertext BLOB NOT NULL, PRIMARY KEY(scope,kind,name))")
        .execute(pool).await?;
    trusted::migrate(pool).await
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[schema(as = WorkflowValueMetadata)]
pub struct Metadata {
    pub scope: String,
    #[schema(pattern = "^(secret|variable)$")]
    pub kind: String,
    pub name: String,
    pub revision: String,
    pub updated_at: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = WorkflowValueWrite)]
#[serde(deny_unknown_fields)]
pub struct Write {
    #[schema(pattern = "^(secret|variable)$")]
    pub kind: String,
    #[schema(pattern = "^(?!JEWEL_)[A-Z_][A-Z0-9_]{0,63}$")]
    pub name: String,
    /// 1–4096 UTF-8 bytes, excluding NUL, CR and LF.
    #[schema(
        write_only,
        min_length = 1,
        max_length = 4096,
        pattern = "^[^\\u0000\\r\\n]+$"
    )]
    pub value: String,
    /// Omit to create. Replacements require the current revision.
    pub expected_revision: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Envelope {
    #[sqlx(flatten)]
    meta: Metadata,
    wrapped_key: Vec<u8>,
    ciphertext: Vec<u8>,
}

fn context(scope: &str, kind: &str, name: &str, revision: &str) -> Vec<u8> {
    json!(["workflow-value-v1", scope, kind, name, revision])
        .to_string()
        .into_bytes()
}

impl Envelope {
    fn open(&self, master: &MasterKey) -> Result<Vec<u8>, StoreError> {
        let m = &self.meta;
        let aad = context(&m.scope, &m.kind, &m.name, &m.revision);
        let bytes = master.open(&self.wrapped_key, &aad)?;
        MasterKey(bytes.try_into().map_err(|_| StoreError::Encryption)?)
            .open(&self.ciphertext, &aad)
    }
}

pub(super) async fn diagnose(
    tx: &mut Transaction<'_, Sqlite>,
    master: &MasterKey,
) -> Result<Option<usize>, StoreError> {
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='workflow_values')",
    )
    .fetch_one(&mut **tx)
    .await?
    {
        return Ok(Some(0));
    }
    let sample = sqlx::query_as::<_, Envelope>("SELECT * FROM workflow_values LIMIT 1")
        .fetch_optional(&mut **tx)
        .await?;
    Ok(match sample {
        None => Some(0),
        Some(row) => row.open(master).ok().map(|_| 1),
    })
}

async fn authorize(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &str,
    session: &str,
) -> Result<String, StoreError> {
    let actor = admin_session(tx, session).await?;
    let exists = match scope.split_once(':') {
        None if scope == "instance" => true,
        Some(("repository", id)) => {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM active_repositories WHERE id=?)")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?
        }
        Some(("organization", id)) => {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM organizations WHERE id=?)")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?
        }
        _ => false,
    };
    if !exists {
        return Err(StoreError::NotFound);
    }
    Ok(actor)
}

fn stale() -> StoreError {
    StoreError::InvalidTransition("workflow_value_changed".into())
}

impl Store {
    pub async fn workflow_values(
        &self,
        scope: &str,
        session: &str,
    ) -> Result<Vec<Metadata>, StoreError> {
        let mut tx = self.pool.begin().await?;
        authorize(&mut tx, scope, session).await?;
        let rows = sqlx::query_as("SELECT scope,kind,name,revision,updated_at FROM workflow_values WHERE scope=? ORDER BY kind,name")
            .bind(scope).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub async fn write_workflow_value(
        &self,
        scope: &str,
        session: &str,
        input: &Write,
        master: &MasterKey,
    ) -> Result<Metadata, StoreError> {
        let Write {
            kind,
            name,
            value,
            expected_revision,
        } = input;
        if !matches!(kind.as_str(), "secret" | "variable")
            || !jewel_core::workflow_value_name(name)
            || value.is_empty()
            || value.len() > 4096
            || value.contains(['\0', '\r', '\n'])
        {
            return Err(StoreError::InvalidValue("workflow_value".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authorize(&mut tx, scope, session).await?;
        let revision = uuid::Uuid::now_v7().to_string();
        let aad = context(scope, kind, name, &revision);
        let data_key = MasterKey::generate();
        let wrapped = master.seal(&data_key.0, &aad)?;
        let ciphertext = data_key.seal(value.as_bytes(), &aad)?;
        let row: Metadata = if let Some(expected) = expected_revision {
            sqlx::query_as("UPDATE workflow_values SET revision=?,wrapped_key=?,ciphertext=?,updated_at=CURRENT_TIMESTAMP
                WHERE scope=? AND kind=? AND name=? AND revision=? RETURNING scope,kind,name,revision,updated_at")
                .bind(&revision).bind(wrapped).bind(ciphertext).bind(scope).bind(kind).bind(name).bind(expected)
                .fetch_optional(&mut *tx).await?.ok_or_else(stale)?
        } else {
            sqlx::query_as(
                "INSERT INTO workflow_values(scope,kind,name,revision,wrapped_key,ciphertext)
                SELECT ?,?,?,?,?,? WHERE (SELECT count(*) FROM workflow_values WHERE scope=?)<128
                ON CONFLICT DO NOTHING RETURNING scope,kind,name,revision,updated_at",
            )
            .bind(scope)
            .bind(kind)
            .bind(name)
            .bind(&revision)
            .bind(wrapped)
            .bind(ciphertext)
            .bind(scope)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(stale)?
        };
        audit(&mut tx,json!({"event":"workflow_value.saved","actor":actor,"entry":row,"previous":expected_revision})).await?;
        tx.commit().await?;
        Ok(row)
    }

    pub async fn remove_workflow_value(
        &self,
        scope: &str,
        session: &str,
        revision: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authorize(&mut tx, scope, session).await?;
        let row:Metadata=sqlx::query_as("DELETE FROM workflow_values WHERE scope=? AND revision=? RETURNING scope,kind,name,revision,updated_at")
            .bind(scope).bind(revision).fetch_optional(&mut *tx).await?.ok_or_else(stale)?;
        audit(
            &mut tx,
            json!({"event":"workflow_value.removed","actor":actor,"entry":row}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::with_request_actor;

    #[tokio::test]
    async fn logout_while_waiting_for_vault_writer_blocks_mutations() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("values-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('admin','admin','Admin',1);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('admin','unused',0);")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("admin", "unused").await?;
        let other = store.issue_password_session("admin", "unused").await?;
        let key = MasterKey::generate();
        let mut input = Write {
            kind: "variable".into(),
            name: "CHANNEL".into(),
            value: "stable".into(),
            expected_revision: None,
        };
        with_request_actor("admin".into(), async {
            let row = store
                .write_workflow_value("instance", &session, &input, &key)
                .await?;
            input.expected_revision = Some(row.revision.clone());
            input.value = "next".into();
            let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(crate::hash_token(&session))
                .execute(&mut *tx)
                .await?;
            let replace = store.write_workflow_value("instance", &session, &input, &key);
            tokio::pin!(replace);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut replace)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(replace.await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store.workflow_values("instance", &session).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .remove_workflow_value("instance", &session, &row.revision)
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(
                store.workflow_values("instance", &other).await?[0].revision,
                row.revision
            );
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                store
                    .write_workflow_value("instance", &other, &input, &key)
                    .await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log")
                    .fetch_one(store.pool())
                    .await?,
                1
            );
            Ok::<_, StoreError>(())
        })
        .await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn replacements_bind_both_envelopes_and_commit_with_audit() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("values-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::query("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('admin','admin','Admin',1)")
            .execute(store.pool()).await?;
        sqlx::query("INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('admin','unused',0)")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("admin", "unused").await?;
        let key = MasterKey::generate();
        let request = Write {
            kind: "secret".into(),
            name: "SIGNING_KEY".into(),
            value: "值".repeat(1365) + "!",
            expected_revision: None,
        };
        let read = || {
            sqlx::query_as::<_, Envelope>("SELECT * FROM workflow_values WHERE name='SIGNING_KEY'")
                .fetch_one(store.pool())
        };
        with_request_actor("admin".into(), async {
            let first = store.write_workflow_value("instance", &session, &request, &key).await?;
            let mut old = read().await?;
            assert_eq!(old.open(&key)?, request.value.as_bytes());
            assert!(old.open(&MasterKey::generate()).is_err());
            old.meta.name.push('X');
            assert!(old.open(&key).is_err());
            old.meta.name.clone_from(&first.name);
            old.meta.kind = "variable".into();
            assert!(old.open(&key).is_err());
            old.meta.kind.clone_from(&first.kind);
            old.meta.scope = "repository:other".into();
            assert!(old.open(&key).is_err());
            old.meta.scope.clone_from(&first.scope);
            old.meta.revision.push('X');
            assert!(old.open(&key).is_err());
            old.meta = first;
            let replacement = Write { value: "replacement".into(), expected_revision: Some(old.meta.revision.clone()), ..request };
            sqlx::query("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'no audit'); END")
                .execute(store.pool()).await?;
            assert!(store.write_workflow_value("instance", &session, &replacement, &key).await.is_err());
            assert!(store.remove_workflow_value("instance", &session, &old.meta.revision).await.is_err());
            assert_eq!(read().await?.ciphertext, old.ciphertext);
            sqlx::query("DROP TRIGGER fail_audit").execute(store.pool()).await?;
            let replace = || store.write_workflow_value("instance", &session, &replacement, &key);
            let pair = tokio::join!(replace(), replace());
            assert!(matches!(pair, (Ok(_), Err(StoreError::InvalidTransition(_))) | (Err(StoreError::InvalidTransition(_)), Ok(_))));
            let mut new = read().await?;
            assert_eq!(new.open(&key)?, b"replacement");
            let data_key = |row: &Envelope| {
                let m = &row.meta;
                key.open(&row.wrapped_key, &context(&m.scope, &m.kind, &m.name, &m.revision))
            };
            assert_ne!(data_key(&new)?, data_key(&old)?);
            std::mem::swap(&mut new.ciphertext, &mut old.ciphertext);
            assert!(new.open(&key).is_err());
            std::mem::swap(&mut new.wrapped_key, &mut old.wrapped_key);
            assert!(new.open(&key).is_err());
            assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit_log").fetch_one(store.pool()).await?, 2);
            let mut entry = Write { expected_revision: None, kind: "variable".into(), ..replacement };
            for i in 1..128 {
                entry.name = format!("VAR_{i}");
                store.write_workflow_value("instance", &session, &entry, &key).await?;
            }
            entry.name = "LIMIT".into();
            assert!(matches!(store.write_workflow_value("instance", &session, &entry, &key).await, Err(StoreError::InvalidTransition(_))));
            entry.name = new.meta.name;
            entry.kind = new.meta.kind;
            entry.expected_revision = Some(new.meta.revision);
            store.write_workflow_value("instance", &session, &entry, &key).await?;
            assert_eq!(store.workflow_values("instance", &session).await?.len(), 128);
            Ok::<_, StoreError>(())
        }).await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }
}
