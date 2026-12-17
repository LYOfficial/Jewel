// SPDX-License-Identifier: GPL-3.0-or-later
//! A benchmark holds one worker slot, never a repository or a business Run.
use super::{admin_session, validate_harness_name, ModelProfileRecord, Store, StoreError};
use serde_json::json;
use sqlx::SqlitePool;

#[derive(serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct HarnessUsage {
    pub run_id: String,
    pub role: String,
    pub harness: String,
    pub attempts: i64,
    pub steps: i64,
    pub tool_parse_failures: i64,
    pub edit_failures: i64,
    pub loops: i64,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct AdaptationReports {
    pub items: Vec<super::HarnessAdaptationReportRecord>,
    pub health: HarnessHealth,
}

#[derive(serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct HarnessHealth {
    pub samples: i64,
    pub steps: i64,
    pub tool_parse_failures: i64,
    pub edit_failures: i64,
    pub loops: i64,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS harness_metrics(
        id INTEGER PRIMARY KEY, model_id TEXT NOT NULL REFERENCES model_profiles(id),
        run_id TEXT NOT NULL REFERENCES runs(id), attempt TEXT NOT NULL, role TEXT NOT NULL,
        harness TEXT NOT NULL, steps INTEGER NOT NULL CHECK(steps BETWEEN 1 AND 16),
        tool_parse_failures INTEGER NOT NULL, edit_failures INTEGER NOT NULL, loops INTEGER NOT NULL,
        UNIQUE(run_id,attempt,role))").execute(pool).await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS harness_samples ON harness_metrics(model_id,harness,id)",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS harness_baselines(model_id TEXT PRIMARY KEY REFERENCES model_profiles(id),
        after_id INTEGER NOT NULL)").execute(pool).await?;
    // An old plan must not authorize another paid trial after a cancellation,
    // a same-value reset or an A -> B -> A selection by another administrator.
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS harness_versions(
        model_id TEXT PRIMARY KEY REFERENCES model_profiles(id) ON DELETE CASCADE, generation TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS harness_selection_version AFTER UPDATE OF harness ON model_profiles BEGIN
            INSERT INTO harness_versions VALUES(NEW.id,hex(randomblob(16)))
            ON CONFLICT(model_id) DO UPDATE SET generation=excluded.generation;
        END;
        CREATE TRIGGER IF NOT EXISTS harness_trial_version AFTER INSERT ON harness_adaptation_reports BEGIN
            INSERT INTO harness_versions VALUES(NEW.model_id,hex(randomblob(16)))
            ON CONFLICT(model_id) DO UPDATE SET generation=excluded.generation;
        END;").execute(pool).await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS reset_harness_baseline AFTER UPDATE OF harness ON model_profiles BEGIN
        INSERT INTO harness_baselines VALUES(NEW.id, (SELECT coalesce(max(id),0) FROM harness_metrics))
        ON CONFLICT(model_id) DO UPDATE SET after_id=excluded.after_id; END").execute(pool).await?;
    sqlx::query("CREATE VIEW IF NOT EXISTS harness_health AS SELECT m.id AS model_id, count(h.id) samples,
        coalesce(sum(h.steps),0) steps, coalesce(sum(h.tool_parse_failures),0) tool_parse_failures,
        coalesce(sum(h.edit_failures),0) edit_failures, coalesce(sum(h.loops),0) loops
        FROM model_profiles m LEFT JOIN harness_baselines b ON b.model_id=m.id
        LEFT JOIN harness_metrics h ON h.id IN (SELECT id FROM harness_metrics
            WHERE model_id=m.id AND harness=m.harness AND id>coalesce(b.after_id,0) ORDER BY id DESC LIMIT 50)
        GROUP BY m.id").execute(pool).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS harness_trials(
        model_id TEXT PRIMARY KEY REFERENCES model_profiles(id), report TEXT UNIQUE NOT NULL REFERENCES harness_adaptation_reports(id),
        worker TEXT NOT NULL REFERENCES servers(id), expires TEXT NOT NULL)").execute(pool).await?;
    sqlx::query(
        "CREATE VIEW IF NOT EXISTS worker_slots AS SELECT worker,slots FROM agent_slots
        UNION ALL SELECT worker,1 FROM harness_trials WHERE expires>CURRENT_TIMESTAMP",
    )
    .execute(pool)
    .await?;
    // Legacy reports tested only configuration fields, not actual edits.
    sqlx::query("UPDATE model_profiles SET adaptation_status='needs_retest' WHERE adaptation_status='adapted'
        AND (SELECT substr(checks,1,1) FROM harness_adaptation_reports WHERE model_id=model_profiles.id ORDER BY rowid DESC LIMIT 1)='['")
        .execute(pool).await?;
    Ok(())
}

impl Store {
    pub async fn check_harness_version(
        &self,
        model: &super::ModelProfileRecord,
        outdated: bool,
    ) -> Result<(), StoreError> {
        sqlx::query("UPDATE model_profiles SET adaptation_status='needs_retest'
            WHERE id=? AND model=? AND harness=? AND (? OR (adaptation_status='adapted' AND model !=
                (SELECT json_extract(checks,'$.model') FROM harness_adaptation_reports
                 WHERE model_id=model_profiles.id AND status='adapted' AND json_valid(checks) ORDER BY rowid DESC LIMIT 1)))")
            .bind(&model.id).bind(&model.model).bind(&model.harness).bind(outdated).execute(&self.pool).await?;
        Ok(())
    }

    pub(super) async fn harness_usage(
        db: &mut sqlx::SqliteConnection,
        model: &str,
    ) -> Result<Vec<HarnessUsage>, StoreError> {
        Ok(sqlx::query_as("SELECT run_id,role,harness,count(*) attempts,sum(steps) steps,
            sum(tool_parse_failures) tool_parse_failures,sum(edit_failures) edit_failures,sum(loops) loops
            FROM harness_metrics WHERE model_id=? GROUP BY run_id,role,harness ORDER BY run_id,role")
            .bind(model).fetch_all(db).await?)
    }

    pub async fn harness_adaptation_reports(
        &self,
        model: &str,
        session: Option<&str>,
    ) -> Result<AdaptationReports, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::managed_model(&mut tx, model, session).await?;
        let items = sqlx::query_as("SELECT id, model_id, selected_harness, status, score, checks, created_at FROM harness_adaptation_reports WHERE model_id = ? ORDER BY created_at DESC, rowid DESC")
            .bind(model).fetch_all(&mut *tx).await?;
        let health = sqlx::query_as("SELECT * FROM harness_health WHERE model_id=?")
            .bind(model)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        Ok(AdaptationReports { items, health })
    }

    async fn harness_admin(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        model: &str,
        session: &str,
    ) -> Result<(String, ModelProfileRecord, String), StoreError> {
        let actor = admin_session(tx, session).await?;
        let profile: ModelProfileRecord =
            sqlx::query_as("SELECT * FROM model_profile_details WHERE id=?")
                .bind(model)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        if profile.revoked_at.is_some() {
            return Err(StoreError::Forbidden);
        }
        let generation: Option<String> =
            sqlx::query_scalar("SELECT generation FROM harness_versions WHERE model_id=?")
                .bind(model)
                .fetch_optional(&mut **tx)
                .await?;
        let revision = super::hash_token(
            &serde_json::to_string(&(model, &profile.harness, generation))
                .expect("serializable Harness selection"),
        );
        Ok((actor, profile, revision))
    }

    pub async fn harness_profile(
        &self,
        model: &str,
        session: &str,
    ) -> Result<(ModelProfileRecord, String), StoreError> {
        let mut tx = self.pool.begin().await?;
        let (_, profile, revision) = Self::harness_admin(&mut tx, model, session).await?;
        Ok((profile, revision))
    }

    async fn expire_trials_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), StoreError> {
        // Both statements must see the same deadline, even across a second boundary.
        let now: String = sqlx::query_scalar("SELECT CURRENT_TIMESTAMP")
            .fetch_one(&mut **tx)
            .await?;
        sqlx::query("UPDATE harness_adaptation_reports SET status=CASE status WHEN 'cancelling' THEN 'cancelled' ELSE 'interrupted' END
            WHERE id IN (SELECT report FROM harness_trials WHERE expires<=?)")
            .bind(&now).execute(&mut **tx).await?;
        sqlx::query("DELETE FROM harness_trials WHERE expires<=?")
            .bind(now)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    pub async fn expire_trials(&self) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::expire_trials_in(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn start_trial(
        &self,
        model: &str,
        id: &str,
        session: &str,
        checks: &str,
        expected_revision: Option<&str>,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (actor, _, revision) = Self::harness_admin(&mut tx, model, session).await?;
        if expected_revision.is_some_and(|expected| expected != revision) {
            return Err(StoreError::InvalidTransition("Harness 已更改".into()));
        }
        Self::expire_trials_in(&mut tx).await?;
        let worker:String=sqlx::query_scalar("SELECT s.id FROM agent_workers_v1 s
            WHERE NOT EXISTS(SELECT 1 FROM harness_trials WHERE model_id=?)
            AND (SELECT coalesce(sum(slots),0) FROM worker_slots)<8
            AND s.capacity > (SELECT count(*) FROM jobs WHERE runner_server_id=s.id AND state='running')
                + (SELECT coalesce(sum(slots),0) FROM worker_slots WHERE worker=s.id)
            ORDER BY s.id LIMIT 1").bind(model).fetch_optional(&mut *tx).await?
            .ok_or_else(|| StoreError::InvalidTransition("模型正在评测或没有空闲的就绪工作机".into()))?;
        sqlx::query("INSERT INTO harness_adaptation_reports(id,model_id,selected_harness,status,score,checks)
            SELECT ?,id,harness,'running',0,? FROM model_profiles WHERE id=?")
            .bind(id).bind(checks).bind(model).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO harness_trials VALUES(?,?,?,datetime('now','+660 seconds'))")
            .bind(model)
            .bind(id)
            .bind(&worker)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)").bind(json!({"event":"harness.started","actor":actor,"report":id,"model":model,"worker":worker}).to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(worker)
    }

    pub async fn trial_active(&self, id: &str) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM harness_trials t JOIN harness_adaptation_reports r ON r.id=t.report
            WHERE r.id=? AND r.status='running' AND t.expires>CURRENT_TIMESTAMP)").bind(id).fetch_one(&self.pool).await?)
    }

    pub async fn trial_progress(&self, id: &str, checks: &str) -> Result<(), StoreError> {
        sqlx::query("UPDATE harness_adaptation_reports SET checks=? WHERE id=? AND status IN ('running','cancelling')")
            .bind(checks).bind(id).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn cancel_trial(
        &self,
        model: &str,
        id: &str,
        session: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (actor, _, _) = Self::harness_admin(&mut tx, model, session).await?;
        if sqlx::query("UPDATE harness_adaptation_reports SET status='cancelling' WHERE model_id=? AND id=? AND status='running'
            AND EXISTS(SELECT 1 FROM harness_trials WHERE report=harness_adaptation_reports.id AND expires>CURRENT_TIMESTAMP)")
            .bind(model).bind(id).execute(&mut *tx).await?.rows_affected()!=1{return Err(StoreError::InvalidTransition("评测已经结束".into()));}
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(json!({"event":"harness.cancel","actor":actor,"report":id}).to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn finish_trial(
        &self,
        id: &str,
        status: &str,
        winner: Option<&str>,
        score: i64,
        checks: &str,
    ) -> Result<(), StoreError> {
        if let Some(harness) = winner {
            validate_harness_name(harness)?;
        }
        if !matches!(
            status,
            "adapted" | "needs_retest" | "failed" | "budget_exhausted"
        ) || (status == "adapted") != winner.is_some()
            || !(0..=100).contains(&score)
        {
            return Err(StoreError::InvalidValue("trial outcome".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let model:String=sqlx::query_scalar("DELETE FROM harness_trials WHERE report=? AND expires>CURRENT_TIMESTAMP RETURNING model_id")
            .bind(id).fetch_optional(&mut *tx).await?.ok_or(StoreError::Conflict)?;
        let actual:String=sqlx::query_scalar("UPDATE harness_adaptation_reports SET checks=?,score=?,
            selected_harness=CASE WHEN status='cancelling' THEN selected_harness ELSE coalesce(?,selected_harness) END,
            status=CASE WHEN status='cancelling' THEN 'cancelled' ELSE ? END WHERE id=? RETURNING status")
            .bind(checks).bind(score).bind(winner).bind(status).bind(id).fetch_one(&mut *tx).await?;
        if matches!(actual.as_str(), "adapted" | "needs_retest") {
            sqlx::query("UPDATE model_profiles SET harness=coalesce(?,harness),adaptation_status=? WHERE id=?")
                .bind(winner).bind(&actual).bind(&model).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(
                json!({"event":"harness.finished","report":id,"status":actual,"model":model})
                    .to_string(),
            )
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn override_harness(
        &self,
        model: &str,
        harness: &str,
        session: &str,
        expected_revision: Option<&str>,
    ) -> Result<(), StoreError> {
        validate_harness_name(harness)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (actor, _, revision) = Self::harness_admin(&mut tx, model, session).await?;
        if expected_revision.is_some_and(|expected| expected != revision) {
            return Err(StoreError::InvalidTransition("Harness 已更改".into()));
        }
        if sqlx::query("UPDATE model_profiles SET harness=?, adaptation_status='unadapted' WHERE id=?
            AND NOT EXISTS(SELECT 1 FROM personal_model_revocations WHERE model_id=model_profiles.id)
            AND NOT EXISTS(SELECT 1 FROM harness_trials WHERE model_id=? AND expires>CURRENT_TIMESTAMP)")
            .bind(harness).bind(model).bind(model).execute(&mut *tx).await?.rows_affected()!=1{return Err(StoreError::InvalidTransition("请先结束评测".into()));}
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
            .bind(
                json!({"event":"harness.override","actor":actor,"model":model,"harness":harness})
                    .to_string(),
            )
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
