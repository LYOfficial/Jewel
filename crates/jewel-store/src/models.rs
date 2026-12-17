// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve a repository's Agent profiles once, at Run creation.
use super::{validate_name, Store, StoreError};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};

#[derive(Debug, PartialEq, Eq, Serialize, serde::Deserialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelSelection {
    pub role: String,
    pub model_id: String,
    pub model: String,
    pub protocol: String,
    pub harness: String,
}

pub(super) fn validate_scope(scope: &str) -> Result<(), StoreError> {
    if scope == "instance" {
        return Ok(());
    }
    if let Some(owner) = scope.strip_prefix("organization:") {
        return validate_name(owner, "model organization");
    }
    if let Some((owner, repo)) = scope
        .strip_prefix("repository:")
        .and_then(|s| s.split_once('/'))
    {
        validate_name(owner, "model owner")?;
        return validate_name(repo, "model repository");
    }
    Err(StoreError::InvalidValue("model scope".into()))
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS repository_models (
        repository_id TEXT NOT NULL REFERENCES repositories(id), role TEXT NOT NULL CHECK(role IN ('coder','reviewer')),
        model_id TEXT NOT NULL REFERENCES model_profiles(id), PRIMARY KEY(repository_id,role))")
        .execute(pool).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS run_models (
        run_id TEXT NOT NULL REFERENCES runs(id), role TEXT NOT NULL, model_id TEXT NOT NULL REFERENCES model_profiles(id),
        model TEXT NOT NULL, protocol TEXT NOT NULL, harness TEXT NOT NULL, PRIMARY KEY(run_id,role))")
        .execute(pool).await?;
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS eligible_models AS
        SELECT r.id repository_id, m.id model_id, m.model, m.protocol, m.scope, m.harness
        FROM repositories r LEFT JOIN organizations o ON o.slug=r.owner
        JOIN model_profiles m ON m.scope IN
        ('instance','organization:'||o.slug,'repository:'||r.owner||'/'||r.name)
        WHERE m.protocol IN ('openai_compatible','anthropic')",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn snapshot(
    tx: &mut Transaction<'_, Sqlite>,
    run: &str,
    repo: &str,
    group: bool,
    tester_harness: Option<&str>,
) -> Result<(), StoreError> {
    if let Some(harness) = tester_harness {
        if !group
            || !matches!(
                harness,
                "minimal@1"
                    | "text-tools@1"
                    | "jewel-native@1"
                    | "edit-apply-patch@1"
                    | "edit-str-replace@1"
                    | "edit-unified-diff@1"
            )
        {
            return Err(StoreError::InvalidValue("invalid tester Harness".into()));
        }
    }
    let expected: i64 =
        sqlx::query_scalar("SELECT count(*) FROM repository_models WHERE repository_id=?")
            .bind(repo)
            .fetch_one(&mut **tx)
            .await?;
    if expected == 0 {
        if tester_harness.is_some() {
            return Err(StoreError::InvalidValue("bind a coder first".into()));
        }
        return Ok(());
    }
    let mut pinned: Vec<ModelSelection> = sqlx::query_as(
        "INSERT INTO run_models(run_id,role,model_id,model,protocol,harness)
        SELECT ?, b.role, m.model_id, m.model, m.protocol, m.harness FROM repository_models b
        JOIN eligible_models m USING(repository_id,model_id) WHERE b.repository_id=?
        ORDER BY b.role RETURNING role,model_id,model,protocol,harness",
    )
    .bind(run)
    .bind(repo)
    .fetch_all(&mut **tx)
    .await?;
    if pinned.len() as i64 != expected {
        return Err(StoreError::InvalidValue(
            "repository model unavailable".into(),
        ));
    }
    if group {
        let tester: ModelSelection = sqlx::query_as(
            "INSERT INTO run_models(run_id,role,model_id,model,protocol,harness)
             SELECT run_id,'tester',model_id,model,protocol,coalesce(?,harness) FROM run_models WHERE run_id=? AND role='coder'
             RETURNING role,model_id,model,protocol,harness")
            .bind(tester_harness).bind(run).fetch_one(&mut **tx).await?;
        pinned.push(tester);
    }
    let event =
        serde_json::json!({"kind":"models.selected","run_id":run,"models":pinned}).to_string();
    sqlx::query("INSERT INTO run_events(run_id,sequence,state,message) VALUES (?,1,'Created',?)")
        .bind(run)
        .bind(&event)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
        .bind(event)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

impl Store {
    pub async fn set_repository_models(
        &self,
        owner: &str,
        name: &str,
        coder: &str,
        reviewer: Option<&str>,
        actor: &str,
    ) -> Result<Vec<ModelSelection>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let repo: String =
            sqlx::query_scalar("SELECT id FROM repositories WHERE owner=? AND name=?")
                .bind(owner)
                .bind(name)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        sqlx::query("DELETE FROM repository_models WHERE repository_id=?")
            .bind(&repo)
            .execute(&mut *tx)
            .await?;
        let mut selections = Vec::new();
        for (role, id) in [("coder", Some(coder)), ("reviewer", reviewer)] {
            let Some(id) = id else { continue };
            let selection: ModelSelection = sqlx::query_as(
                "SELECT ? AS role, model_id, model, protocol, harness FROM eligible_models
                WHERE repository_id=? AND model_id=?",
            )
            .bind(role)
            .bind(&repo)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| StoreError::InvalidValue("model unavailable for repository".into()))?;
            sqlx::query(
                "INSERT INTO repository_models(repository_id,role,model_id) VALUES (?,?,?)",
            )
            .bind(&repo)
            .bind(role)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            selections.push(selection);
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(serde_json::json!({"event":"repository.models","actor":actor,"repository_id":repo,"models":selections}).to_string())
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(selections)
    }

    pub async fn repository_models(
        &self,
        owner: &str,
        name: &str,
    ) -> Result<Vec<ModelSelection>, StoreError> {
        let repo: String =
            sqlx::query_scalar("SELECT id FROM repositories WHERE owner=? AND name=?")
                .bind(owner)
                .bind(name)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(StoreError::NotFound)?;
        Ok(sqlx::query_as("SELECT b.role,m.model_id,m.model,m.protocol,m.harness FROM repository_models b
            JOIN eligible_models m USING(repository_id,model_id) WHERE b.repository_id=? ORDER BY b.role")
            .bind(repo).fetch_all(&self.pool).await?)
    }

    pub async fn run_models(&self, run: &str) -> Result<Vec<ModelSelection>, StoreError> {
        self.run(run).await?;
        Ok(sqlx::query_as("SELECT role,model_id,model,protocol,harness FROM run_models WHERE run_id=? ORDER BY role")
            .bind(run).fetch_all(&self.pool).await?)
    }
}
