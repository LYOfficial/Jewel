// SPDX-License-Identifier: GPL-3.0-or-later
//! Write-only workflow settings. Each replacement has a new identity and data key.
use super::{
    schedules::{admin, audit},
    MasterKey, Store, StoreError,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS workflow_values (
        scope TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('secret','variable')), name TEXT NOT NULL,
        revision TEXT NOT NULL UNIQUE, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        wrapped_key BLOB NOT NULL, ciphertext BLOB NOT NULL, PRIMARY KEY(scope,kind,name))")
        .execute(pool).await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Metadata {
    pub scope: String,
    pub kind: String,
    pub name: String,
    pub revision: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Write {
    pub kind: String,
    pub name: String,
    pub value: String,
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
) -> Result<bool, StoreError> {
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='workflow_values')",
    )
    .fetch_one(&mut **tx)
    .await?
    {
        return Ok(true);
    }
    let sample = sqlx::query_as::<_, Envelope>("SELECT * FROM workflow_values LIMIT 1")
        .fetch_optional(&mut **tx)
        .await?;
    Ok(sample.is_none_or(|row| row.open(master).is_ok()))
}

async fn authorize(tx: &mut Transaction<'_, Sqlite>, scope: &str) -> Result<String, StoreError> {
    let actor = admin(tx).await?;
    let exists = match scope.split_once(':') {
        None if scope == "instance" => true,
        Some(("repository", id)) => {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM repositories WHERE id=?)")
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
    pub async fn workflow_values(&self, scope: &str) -> Result<Vec<Metadata>, StoreError> {
        let mut tx = self.pool.begin().await?;
        authorize(&mut tx, scope).await?;
        let rows = sqlx::query_as("SELECT scope,kind,name,revision,updated_at FROM workflow_values WHERE scope=? ORDER BY kind,name")
            .bind(scope).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub async fn write_workflow_value(
        &self,
        scope: &str,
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
            || name.is_empty()
            || name.len() > 64
            || name.starts_with(|c: char| c.is_ascii_digit())
            || name.starts_with("JEWEL_")
            || !name
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            || value.is_empty()
            || value.len() > 4096
            || value.contains(['\0', '\r', '\n'])
        {
            return Err(StoreError::InvalidValue("workflow_value".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authorize(&mut tx, scope).await?;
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
        revision: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = authorize(&mut tx, scope).await?;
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
