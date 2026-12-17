// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve a repository's Agent profiles once, at Run creation.
use super::{audit_actor, validate_name, Store, StoreError};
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

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct CodingOption {
    pub model_id: String,
    pub name: String,
    pub scope: String,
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
    if let Some(id) = scope.strip_prefix("personal:") {
        return validate_name(id, "model user");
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
    // Keep personal profiles out of repository bindings, even on rollback.
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS personal_model_revocations (
            model_id TEXT PRIMARY KEY REFERENCES model_profiles(id), protocol TEXT NOT NULL,
            revoked_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
         CREATE VIEW IF NOT EXISTS model_profile_details AS
            SELECT m.id,m.name,m.base_url,m.model,coalesce(r.protocol,m.protocol) protocol,
                m.scope,m.harness,m.adaptation_status,m.api_key_last4,r.revoked_at
            FROM model_profiles m LEFT JOIN personal_model_revocations r ON r.model_id=m.id;
         CREATE VIEW IF NOT EXISTS revoked_coding_runs AS
            SELECT b.run_id FROM run_models b JOIN personal_model_revocations r USING(model_id)
            WHERE b.role='coder';
         CREATE TABLE IF NOT EXISTS run_creators (
            run_id TEXT PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,
            user_id TEXT NOT NULL REFERENCES users(id));
         CREATE VIEW IF NOT EXISTS personal_coders AS
            SELECT r.id repository_id,u.id user_id,m.id model_id,m.scope,m.model,m.protocol,m.harness
            FROM users u JOIN auth_accounts a ON a.user_id=u.id
            JOIN repositories r ON r.owner=u.username
            JOIN model_profiles m ON m.scope='personal:'||u.id
            WHERE u.kind='human' AND NOT a.must_change_password
            AND NOT EXISTS(SELECT 1 FROM organizations o WHERE o.slug=r.owner)
            AND m.protocol IN ('openai_compatible','anthropic');
         CREATE VIEW IF NOT EXISTS run_gateway_models AS
            SELECT r.id run_id,m.model_id FROM runs r JOIN tasks t ON t.id=r.task_id
            JOIN eligible_models m ON m.repository_id=t.repository_id
            WHERE EXISTS(SELECT 1 FROM run_models b WHERE b.run_id=r.id AND b.model_id=m.model_id)
               OR (m.scope='instance' AND NOT EXISTS(SELECT 1 FROM run_models b WHERE b.run_id=r.id))
            UNION ALL
            SELECT r.id,b.model_id FROM runs r JOIN tasks t ON t.id=r.task_id
            JOIN run_creators c ON c.run_id=r.id JOIN run_models b ON b.run_id=r.id AND b.role='coder'
            JOIN personal_coders p ON p.repository_id=t.repository_id AND p.user_id=c.user_id AND p.model_id=b.model_id;",
    ).execute(pool).await?;
    Ok(())
}

// The same ordered query drives preview and selection under the Run write lock.
// A member may use their personal allocation and the approved coder, never
// discover other shared profiles or turn a reviewer into a coding credential.
async fn options(
    tx: &mut Transaction<'_, Sqlite>,
    repo: &str,
    choice: Option<&str>,
) -> Result<Vec<CodingOption>, StoreError> {
    Ok(sqlx::query_as(
        "WITH candidates AS (
            SELECT p.model_id,0 priority FROM personal_coders p WHERE p.repository_id=?1 AND p.user_id=?2
            UNION ALL
            SELECT m.model_id,CASE WHEN m.scope GLOB 'repository:*' THEN 1
                WHEN m.scope GLOB 'organization:*' THEN 2 ELSE 3 END
            FROM eligible_models m WHERE m.repository_id=?1 AND (
                EXISTS(SELECT 1 FROM users WHERE id=?2 AND is_superadmin AND kind='human') OR
                EXISTS(SELECT 1 FROM repository_models b WHERE b.repository_id=?1 AND b.role='coder' AND b.model_id=m.model_id)))
         SELECT c.model_id,m.name,m.scope,m.model,m.protocol,m.harness FROM candidates c
         JOIN model_profiles m ON m.id=c.model_id WHERE ?3 IS NULL OR ?3='priority' OR c.model_id=?3
         ORDER BY c.priority,m.name,m.id LIMIT CASE WHEN ?3 IS NULL THEN 100 ELSE 1 END",
    ).bind(repo).bind(audit_actor()).bind(choice).fetch_all(&mut **tx).await?)
}

pub(super) async fn snapshot(
    tx: &mut Transaction<'_, Sqlite>,
    run: &str,
    repo: &str,
    group: bool,
    tester_harness: Option<&str>,
    coder_choice: Option<&str>,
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
    let mut pinned = Vec::new();
    if let Some(choice) = coder_choice {
        let option = options(tx, repo, Some(choice))
            .await?
            .pop()
            .ok_or(StoreError::Conflict)?;
        pinned.push(sqlx::query_as::<_,ModelSelection>(
            "INSERT INTO run_models(run_id,role,model_id,model,protocol,harness) VALUES (?,'coder',?,?,?,?)
             RETURNING role,model_id,model,protocol,harness")
            .bind(run).bind(option.model_id).bind(option.model).bind(option.protocol).bind(option.harness)
            .fetch_one(&mut **tx).await?);
    }
    let expected: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM repository_models WHERE repository_id=? AND (? OR role!='coder')",
    )
    .bind(repo)
    .bind(coder_choice.is_none())
    .fetch_one(&mut **tx)
    .await?;
    if expected == 0 && pinned.is_empty() {
        if tester_harness.is_some() {
            return Err(StoreError::InvalidValue("bind a coder first".into()));
        }
        return Ok(());
    }
    let bound: Vec<ModelSelection> = sqlx::query_as(
        "INSERT INTO run_models(run_id,role,model_id,model,protocol,harness)
        SELECT ?, b.role, m.model_id, m.model, m.protocol, m.harness FROM repository_models b
        JOIN eligible_models m USING(repository_id,model_id) WHERE b.repository_id=? AND (? OR b.role!='coder')
        ORDER BY b.role RETURNING role,model_id,model,protocol,harness",
    )
    .bind(run)
    .bind(repo)
    .bind(coder_choice.is_none())
    .fetch_all(&mut **tx)
    .await?;
    if bound.len() as i64 != expected {
        return Err(StoreError::InvalidValue(
            "repository model unavailable".into(),
        ));
    }
    pinned.extend(bound);
    if group {
        let tester: ModelSelection = sqlx::query_as(
            "INSERT INTO run_models(run_id,role,model_id,model,protocol,harness)
             SELECT run_id,'tester',model_id,model,protocol,coalesce(?,harness) FROM run_models WHERE run_id=? AND role='coder'
             RETURNING role,model_id,model,protocol,harness")
            .bind(tester_harness).bind(run).fetch_one(&mut **tx).await?;
        pinned.push(tester);
    }
    let mut event = serde_json::json!({"kind":"models.selected","run_id":run,"models":pinned});
    if let Some(choice) = coder_choice {
        event["coder_choice"] = choice.into();
    }
    let event = event.to_string();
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
    /// All capability challenges share the same cooldown, including older clients.
    pub async fn admit_model_probe(&self, session: &str, id: &str) -> Result<String, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM model_profile_details WHERE id=? AND revoked_at IS NULL)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::Forbidden);
        }
        let acquired = sqlx::query("INSERT INTO scheduler_leases(name,holder,expires_at)
            VALUES(?,?,datetime('now','+30 seconds')) ON CONFLICT(name) DO UPDATE SET
            holder=excluded.holder,expires_at=excluded.expires_at WHERE scheduler_leases.expires_at<=CURRENT_TIMESTAMP")
            .bind(format!("model-probe:{id}")).bind(uuid::Uuid::now_v7().to_string())
            .execute(&mut *tx).await?.rows_affected();
        if acquired == 0 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(actor)
    }

    pub async fn revoke_personal_model(
        &self,
        session: &str,
        model: &str,
        recipient: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let (scope, revoked): (String, bool) = sqlx::query_as(
            "SELECT scope,revoked_at IS NOT NULL FROM model_profile_details WHERE id=?",
        )
        .bind(model)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        if scope.strip_prefix("personal:") != Some(recipient) || recipient.is_empty() {
            return Err(StoreError::Conflict);
        }
        if revoked {
            return Ok(());
        }
        // Even the original personal_coders view and older probe/trial handlers
        // require a supported wire protocol. Keep the original for history only.
        sqlx::query("INSERT INTO personal_model_revocations(model_id,protocol) SELECT id,protocol FROM model_profiles WHERE id=?")
            .bind(model).execute(&mut *tx).await?;
        sqlx::query("UPDATE model_profiles SET protocol='revoked' WHERE id=?")
            .bind(model)
            .execute(&mut *tx)
            .await?;
        let tokens =
            sqlx::query("UPDATE gateway_tokens SET revoked=1 WHERE model_id=? AND revoked=0")
                .bind(model)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        let trials = sqlx::query("UPDATE harness_adaptation_reports SET status='cancelling' WHERE model_id=? AND status='running'")
            .bind(model).execute(&mut *tx).await?.rows_affected();
        sqlx::query("UPDATE publication_intents SET revoked=1 WHERE run_id IN (SELECT run_id FROM run_models WHERE model_id=?)")
            .bind(model).execute(&mut *tx).await?;
        super::schedules::audit(
            &mut tx,
            serde_json::json!({"event":"model.revoked","actor":actor,
            "model_id":model,"user_id":recipient,"tokens":tokens,"trials":trials}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn active_model_profile(
        &self,
        id: &str,
    ) -> Result<super::ModelProfileRecord, StoreError> {
        let profile = self.model_profile(id).await?;
        if profile.revoked_at.is_some() {
            return Err(StoreError::Forbidden);
        }
        Ok(profile)
    }

    pub async fn model_recipients(
        &self,
        session: &str,
    ) -> Result<Vec<super::UserRecord>, StoreError> {
        let mut tx = self.pool.begin().await?;
        super::admin_session(&mut tx, session).await?;
        Ok(sqlx::query_as(
            "SELECT u.* FROM users u JOIN auth_accounts a ON a.user_id=u.id
            WHERE u.kind='human' ORDER BY u.username",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    pub async fn coding_options(
        &self,
        session: &str,
        owner: &str,
        name: &str,
    ) -> Result<Vec<CodingOption>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let repo: String =
            sqlx::query_scalar("SELECT id FROM repositories WHERE owner=? AND name=?")
                .bind(owner)
                .bind(name)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        super::issues::project_writer(&mut tx, session, &repo).await?;
        options(&mut tx, &repo, None).await
    }

    pub async fn bind_repository_models(
        &self,
        owner: &str,
        name: &str,
        coder: &str,
        reviewer: Option<&str>,
        session: &str,
    ) -> Result<Vec<ModelSelection>, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        Self::replace_models(tx, owner, name, coder, reviewer, &actor).await
    }

    #[cfg(test)]
    pub(super) async fn set_repository_models(
        &self,
        owner: &str,
        name: &str,
        coder: &str,
        reviewer: Option<&str>,
        actor: &str,
    ) -> Result<Vec<ModelSelection>, StoreError> {
        let tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::replace_models(tx, owner, name, coder, reviewer, actor).await
    }

    async fn replace_models(
        mut tx: Transaction<'_, Sqlite>,
        owner: &str,
        name: &str,
        coder: &str,
        reviewer: Option<&str>,
        actor: &str,
    ) -> Result<Vec<ModelSelection>, StoreError> {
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
