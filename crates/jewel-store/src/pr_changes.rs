// SPDX-License-Identifier: GPL-3.0-or-later
//! Ordinary pull requests. The edit revision accompanies the two Git tips:
//! even a close/reopen with unchanged refs requires a new decision.
use super::*;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (table, migration) in [
        (
            "pull_requests",
            "ALTER TABLE pull_requests ADD COLUMN edit_revision INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "reviews",
            "ALTER TABLE reviews ADD COLUMN edit_revision INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "merge_intents",
            "ALTER TABLE merge_intents ADD COLUMN edit_revision INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name='edit_revision')",
        )
        .bind(table)
        .fetch_one(&mut *tx)
        .await?
        {
            sqlx::query(migration).execute(&mut *tx).await?;
        }
    }
    sqlx::query("CREATE VIEW IF NOT EXISTS current_pr_decisions AS
        SELECT r.rowid AS sequence,r.pull_request_id,r.decision,v.reviewer_id,v.source_oid,v.target_oid
        FROM reviews r JOIN review_revisions v ON v.review_id=r.id
        JOIN pull_requests p ON p.id=r.pull_request_id AND p.edit_revision=r.edit_revision
        WHERE r.decision!='comment'").execute(&mut *tx).await?;
    // Older servers only know revision zero. A rollback must not allow them
    // to reserve an edited PR on the strength of an obsolete approval.
    sqlx::query(
        "CREATE TRIGGER IF NOT EXISTS pin_merge_edit BEFORE INSERT ON merge_intents
        WHEN NEW.edit_revision != (SELECT edit_revision FROM pull_requests WHERE id=NEW.pr_id)
        BEGIN SELECT RAISE(ABORT,'pull_request_changed'); END",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn check_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    id: &str,
    session: &str,
) -> Result<(), StoreError> {
    Store::check_pr_reader(tx, id, Some(session)).await?;
    Ok(())
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PullRequestChange {
    Edit {
        expected_revision: i64,
        title: String,
        body: String,
    },
    Close {
        expected_revision: i64,
    },
    Reopen {
        expected_revision: i64,
    },
}

impl Store {
    pub async fn change_pull_request(
        &self,
        session: &str,
        id: &str,
        change: PullRequestChange,
    ) -> Result<PullRequestRecord, StoreError> {
        let actor = audit_actor();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let pr: PullRequestRecord = sqlx::query_as("SELECT * FROM forge_pulls WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        check_session(&mut tx, id, session).await?;
        if pr.origin.imported_at.is_some()
            || pr.source_branch.starts_with("agent/")
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM merge_intents WHERE pr_id=?1)
                OR EXISTS(SELECT 1 FROM agent_dispatch WHERE pr_id=?1)
                OR EXISTS(SELECT 1 FROM merge_revisions WHERE pr_id=?1)",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
        {
            return Err(StoreError::Conflict);
        }
        let (event, expected, state, title, body) = match change {
            PullRequestChange::Edit {
                expected_revision,
                title,
                body,
            } if pr.state == "open" => {
                if title.trim().is_empty() || title.len() > 200 || body.len() > 100_000 {
                    return Err(StoreError::InvalidValue("pull request fields".into()));
                }
                if title == pr.title && body == pr.body {
                    return Err(StoreError::Conflict);
                }
                (
                    "pull_request.edited",
                    expected_revision,
                    "open",
                    title,
                    body,
                )
            }
            PullRequestChange::Close { expected_revision } if pr.state == "open" => (
                "pull_request.closed",
                expected_revision,
                "closed",
                pr.title,
                pr.body,
            ),
            PullRequestChange::Reopen { expected_revision } if pr.state == "closed" => (
                "pull_request.reopened",
                expected_revision,
                "open",
                pr.title,
                pr.body,
            ),
            _ => return Err(StoreError::Conflict),
        };
        if expected != pr.edit_revision {
            return Err(StoreError::Conflict);
        }
        let updated = sqlx::query("UPDATE pull_requests SET title=?,body=?,state=?,
            edit_revision=edit_revision+1,updated_at=CURRENT_TIMESTAMP WHERE id=? AND edit_revision=?")
            .bind(title).bind(body).bind(state).bind(id).bind(expected).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        let result: PullRequestRecord = sqlx::query_as("SELECT * FROM forge_pulls WHERE id=?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        schedules::audit(
            &mut tx,
            serde_json::json!({"event":event,"actor":actor,
            "pull_request_id":id,"repository_id":pr.repository_id,"previous_state":pr.state,
            "state":result.state,"edit_revision":result.edit_revision}),
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }
}

#[cfg(test)]
#[tokio::test]
async fn revisions_fence_parallel_edits_old_clients_and_revoked_sessions() -> Result<(), StoreError>
{
    let file = std::env::temp_dir().join(format!("jewel-edits-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&file).await?;
    store
        .create_repository("repo", "alice", "demo", "main", "private")
        .await?;
    sqlx::raw_sql("INSERT INTO users(id,username,display_name) VALUES('owner','alice','Alice');
        INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('owner','fixture',0);
        INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch)
        VALUES('pr','repo','Title','','topic','main');
        INSERT INTO reviews(id,pull_request_id,reviewer,decision,body) VALUES('old','pr','alice','approve','');
        INSERT INTO review_revisions VALUES('old','owner','s','t');
        DROP TRIGGER pin_merge_edit; DROP VIEW current_pr_decisions;
        ALTER TABLE reviews DROP COLUMN edit_revision;
        ALTER TABLE pull_requests DROP COLUMN edit_revision;
        ALTER TABLE merge_intents DROP COLUMN edit_revision;")
        .execute(store.pool()).await?;
    migrate(store.pool()).await?;
    let session = store.issue_password_session("owner", "fixture").await?;
    let exercise = async {
        let paths = empty_paths();
        let reserve = |revision| {
            store.prepare_checked(
                ("pr", revision, Some(&session)),
                "s",
                "t",
                None,
                &paths,
                || {
                    Ok(PreparedMerge {
                        method: Default::default(),
                        tree_oid: "tree".into(),
                        merge_oid: "merged".into(),
                    })
                },
            )
        };
        let edit = |title: &str| {
            store.change_pull_request(
                &session,
                "pr",
                PullRequestChange::Edit {
                    expected_revision: 0,
                    title: title.to_owned(),
                    body: String::new(),
                },
            )
        };
        // Revision-zero records survive the migration. A reserved merge
        // excludes even an otherwise valid edit until recovery releases it.
        let attempt = reserve(0).await?;
        assert!(matches!(
            edit("during merge").await,
            Err(StoreError::Conflict)
        ));
        assert!(!store.resolve_merge(&attempt, true, |_| Ok(false)).await?);
        let (a, b) = tokio::join!(edit("First"), edit("Second"));
        assert!(matches!(
            (a, b),
            (Ok(_), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(_))
        ));
        assert_eq!(store.pull_request("pr").await?.edit_revision, 1);
        assert!(matches!(
            reserve(0).await,
            Err(StoreError::PullRequestChanged)
        ));
        assert!(matches!(
            reserve(1).await,
            Err(StoreError::InvalidTransition(_))
        ));
        let legacy = sqlx::query("INSERT INTO merge_intents(attempt,pr_id,repository_id,target_branch,actor,source_oid,target_oid,tree_oid,merge_oid,approvals)
            VALUES('old','pr','repo','main','owner','s','t','tree','merged','[]')").execute(store.pool()).await.unwrap_err();
        assert!(legacy.to_string().contains("pull_request_changed"));
        let input = CreateReviewInput {
            pull_request_id: "pr",
            reviewer_id: "owner",
            source_oid: "s",
            target_oid: "t",
            decision: "approve",
            body: "",
        };
        store
            .create_review_at("fresh", &input, None, 1, &session)
            .await?;
        // Legacy data can have an organization that shadows the personal
        // namespace. A still-valid session then loses its project rights.
        let draft = CreatePullRequestInput {
            owner: "alice",
            repository: "demo",
            title: "another",
            body: "",
            source_branch: "another",
            target_branch: None,
        };
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES('org','Alice','alice')")
            .execute(store.pool())
            .await?;
        assert!(store.list_pulls(Some(&session)).await?.is_empty());
        assert!(matches!(
            store.import_notes("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.pull_detail("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.read_reviews("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.read_pull("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(reserve(1).await, Err(StoreError::Forbidden)));
        assert!(matches!(
            store
                .create_pull_request("another", Some(&session), &draft)
                .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store
                .create_review_at("no-project", &input, None, 1, &session)
                .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store
                .change_pull_request(
                    &session,
                    "pr",
                    PullRequestChange::Close {
                        expected_revision: 1
                    }
                )
                .await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("DELETE FROM organizations WHERE id='org'")
            .execute(store.pool())
            .await?;
        let fresh = reserve(1).await?;
        assert!(!store.resolve_merge(&fresh, true, |_| Ok(false)).await?);
        store.revoke_session(&session).await?;
        let replacement = store.issue_password_session("owner", "fixture").await?;
        assert!(matches!(
            store.import_notes("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(store
            .import_notes("pr", Some(&replacement))
            .await?
            .is_empty());
        assert!(matches!(
            store.list_pulls(Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.pull_detail("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.read_reviews("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.read_pull("pr", Some(&session)).await,
            Err(StoreError::Forbidden)
        ));
        let (pull, publication) = store.pull_detail("pr", Some(&replacement)).await?;
        assert!(publication.is_none());
        assert_eq!(store.read_pull("pr", Some(&replacement)).await?, pull);
        assert_eq!(store.list_pulls(Some(&replacement)).await?, [pull]);
        assert_eq!(store.read_reviews("pr", Some(&replacement)).await?.len(), 2);
        assert!(matches!(
            store
                .create_pull_request("another", Some(&session), &draft)
                .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.create_pull_request("another", None, &draft).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store.pull_request("another").await,
            Err(StoreError::NotFound)
        ));
        assert!(matches!(reserve(1).await, Err(StoreError::Forbidden)));
        assert!(matches!(
            store
                .create_review_at("late", &input, None, 1, &session)
                .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store
                .change_pull_request(
                    &session,
                    "pr",
                    PullRequestChange::Close {
                        expected_revision: 1
                    }
                )
                .await,
            Err(StoreError::Forbidden)
        ));
        Ok::<_, StoreError>(())
    };
    with_request_actor("owner".into(), exercise).await?;
    store.pool.close().await;
    std::fs::remove_file(file).unwrap();
    Ok(())
}
