// SPDX-License-Identifier: GPL-3.0-or-later
//! Create the first Run and its Task together, using the bindings shown in the form.
use super::{audit_actor, CreateTaskInput, ModelSelection, RunRecord, Store, StoreError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskPreview {
    pub repository_id: String,
    pub default_branch: String,
    /// Ordered coder and reviewer after applying the optional coding choice.
    #[schema(max_items = 2)]
    pub models: Vec<ModelSelection>,
    /// Override only the coder with a permitted profile ID or `priority`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coder_choice: Option<String>,
    pub tester_harness: Option<String>,
    // Preserve the digest of requests created before issue linking shipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<super::IssuePin>,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS task_requests (
        actor TEXT NOT NULL, request_id TEXT NOT NULL, digest BLOB NOT NULL,
        run_id TEXT NOT NULL UNIQUE REFERENCES runs(id) ON DELETE CASCADE,
        PRIMARY KEY(actor,request_id))",
    )
    .execute(pool)
    .await?;
    Ok(())
}

impl Store {
    pub async fn create_task_run(
        &self,
        session: Option<&str>,
        request_id: &str,
        input: &CreateTaskInput<'_>,
        preview: &TaskPreview,
    ) -> Result<RunRecord, StoreError> {
        if request_id.len() != 32
            || !request_id.bytes().all(|b| b.is_ascii_hexdigit())
            || preview.models.len() > 2
        {
            return Err(StoreError::InvalidValue("task request".into()));
        }
        let actor = audit_actor();
        let digest = Sha256::digest(
            serde_json::to_vec(&(input, preview)).expect("serializable task fields"),
        );
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(session) = session {
            super::issues::project_writer(&mut tx, session, &preview.repository_id).await?;
            if input.merge_policy == "auto" {
                super::admin_session(&mut tx, session).await?;
            }
        } else if preview.issue.is_some() || preview.coder_choice.is_some() {
            return Err(StoreError::Forbidden);
        }
        // Resolve a lost response before checking bindings that may since have changed.
        if let Some((previous, run)) = sqlx::query_as::<_, (Vec<u8>, String)>(
            "SELECT digest,run_id FROM task_requests WHERE actor=? AND request_id=?",
        )
        .bind(&actor)
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            if previous != digest[..] {
                return Err(StoreError::Conflict);
            }
            tx.commit().await?;
            return self.run(&run).await;
        }

        let task_id = uuid::Uuid::now_v7().to_string();
        let task = Self::insert_task(&mut tx, &task_id, input).await?;
        let branch: String =
            sqlx::query_scalar("SELECT default_branch FROM repositories WHERE id=?")
                .bind(&task.repository_id)
                .fetch_one(&mut *tx)
                .await?;
        if task.repository_id != preview.repository_id || branch != preview.default_branch {
            return Err(StoreError::Conflict);
        }
        if let Some(pin) = &preview.issue {
            super::issues::apply_link(
                &mut tx,
                &task.repository_id,
                &pin.id,
                super::IssueLink {
                    expected_revision: pin.expected_revision,
                    target: super::issues::LinkTarget::Task(task_id),
                    linked: true,
                },
            )
            .await?;
        }
        let id = uuid::Uuid::now_v7().to_string();
        let run = Self::insert_run(
            &mut tx,
            &id,
            &task,
            preview.tester_harness.as_deref(),
            preview.coder_choice.as_deref(),
        )
        .await?;
        let models: Vec<ModelSelection> = sqlx::query_as(
            "SELECT role,model_id,model,protocol,harness FROM run_models WHERE run_id=? AND role!='tester' ORDER BY role"
        ).bind(&id).fetch_all(&mut *tx).await?;
        if models != preview.models {
            return Err(StoreError::Conflict);
        }
        let coder = models.iter().find(|m| m.role == "coder");
        let reviewer = models.iter().find(|m| m.role == "reviewer");
        if (input.mode == "group" && coder.is_none())
            || (input.merge_policy != "human_required" && (coder.is_none() || reviewer.is_none()))
            || (input.merge_policy == "auto"
                && coder
                    .zip(reviewer)
                    .is_some_and(|(c, r)| c.model_id == r.model_id))
        {
            return Err(StoreError::InvalidValue("task models".into()));
        }
        sqlx::query("INSERT INTO task_requests(actor,request_id,digest,run_id) VALUES (?,?,?,?)")
            .bind(actor)
            .bind(request_id)
            .bind(&digest[..])
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(run)
    }
}
