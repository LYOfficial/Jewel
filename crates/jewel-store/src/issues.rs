// SPDX-License-Identifier: GPL-3.0-or-later
//! Local discussion metadata is separate from imported authorship and agent instructions.
use super::*;
use serde_json::json;
use sqlx::{Sqlite, Transaction};

type Tx<'a> = Transaction<'a, Sqlite>;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('issues') WHERE name='edit_revision')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query("ALTER TABLE issues ADD COLUMN edit_revision INTEGER NOT NULL DEFAULT 0")
            .execute(&mut *tx)
            .await?;
    }
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS issue_links (
        issue_id TEXT NOT NULL REFERENCES issues(id), task_id TEXT REFERENCES tasks(id),
        pr_id TEXT REFERENCES pull_requests(id), CHECK((task_id IS NULL) != (pr_id IS NULL)),
        UNIQUE(issue_id, task_id), UNIQUE(issue_id, pr_id));
        CREATE INDEX IF NOT EXISTS comments_by_issue ON issue_comments(issue_id,created_at,id);
        CREATE INDEX IF NOT EXISTS issues_by_repo ON issues(repository_id,created_at,id);
        CREATE VIEW IF NOT EXISTS issue_details AS SELECT i.*,
            (SELECT json_group_array(t.id) FROM issue_links l JOIN tasks t ON t.id=l.task_id
              WHERE l.issue_id=i.id AND t.repository_id=i.repository_id) AS task_ids,
            (SELECT json_group_array(p.id) FROM issue_links l JOIN pull_requests p ON p.id=l.pr_id
              WHERE l.issue_id=i.id AND p.repository_id=i.repository_id) AS pull_request_ids,
            (SELECT count(*) FROM issue_comments c WHERE c.issue_id=i.id) AS comment_count
            FROM forge_issues i;
        CREATE TRIGGER IF NOT EXISTS issue_legacy_revision AFTER UPDATE OF title,body,state ON issues
        WHEN NEW.edit_revision=OLD.edit_revision BEGIN
            UPDATE issues SET edit_revision=edit_revision+1 WHERE id=NEW.id;
        END;").execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize, Serialize, Debug, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IssuePin {
    pub id: String,
    pub expected_revision: i64,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct IssueQuery {
    /// Return 25 summaries per page. Any filter or offset also enables this mode.
    pub summary: Option<bool>,
    /// `open`, `closed`, or empty for both.
    pub state: Option<String>,
    /// Literal title substring, case-insensitive for ASCII.
    #[param(max_length = 128)]
    pub q: Option<String>,
    pub offset: Option<u32>,
}

#[derive(sqlx::FromRow, Serialize, utoipa::ToSchema)]
#[schema(as = IssueSummary)]
pub struct Summary {
    pub id: String,
    pub title: String,
    pub state: String,
    pub author: String,
    pub created_at: String,
    pub edit_revision: i64,
    pub comment_count: i64,
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub origin: imports::Origin,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct IssuePage {
    items: Vec<Summary>,
    open: i64,
    closed: i64,
    more: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueLink {
    pub expected_revision: i64,
    pub target: LinkTarget,
    pub linked: bool,
}

#[derive(Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkTarget {
    Task(String),
    PullRequest(String),
}

pub(super) async fn project_writer(
    tx: &mut Tx<'_>,
    session: &str,
    repo: &str,
) -> Result<String, StoreError> {
    sqlx::query_scalar(
        "SELECT u.username FROM repository_git_access r JOIN users u ON u.id=r.user_id
        JOIN auth_sessions s ON s.user_id=u.id JOIN auth_accounts a ON a.user_id=u.id
        WHERE r.id=? AND r.project_access AND u.id=? AND s.token_hash=?
        AND s.expires_at>CURRENT_TIMESTAMP AND NOT a.must_change_password",
    )
    .bind(repo)
    .bind(audit_actor())
    .bind(hash_token(session))
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::Forbidden)
}

async fn current(tx: &mut Tx<'_>, id: &str) -> Result<IssueRecord, StoreError> {
    sqlx::query_as("SELECT * FROM issue_details WHERE id=?")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)
}

async fn audit(
    tx: &mut Tx<'_>,
    issue: &IssueRecord,
    event: &str,
    detail: serde_json::Value,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO audit_log(event) VALUES(?)")
        .bind(
            json!({
                "event":event,"actor":audit_actor(),"repository_id":issue.repository_id,
                "issue_id":issue.id,"edit_revision":issue.edit_revision,"detail":detail
            })
            .to_string(),
        )
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn validate(title: &str, body: &str) -> Result<(), StoreError> {
    if title.trim().is_empty() || title.len() > 200 || body.len() > 100_000 {
        return Err(StoreError::InvalidValue("issue fields".into()));
    }
    Ok(())
}

impl Store {
    pub async fn issue_page(
        &self,
        owner: &str,
        repo: &str,
        query: IssueQuery,
    ) -> Result<IssuePage, StoreError> {
        let state = query.state.as_deref().unwrap_or("");
        let q = query.q.as_deref().unwrap_or_default().trim();
        if !matches!(state, "open" | "closed" | "")
            || q.chars().count() > 128
            || q.chars().any(char::is_control)
        {
            return Err(StoreError::InvalidValue("issue query".into()));
        }
        let mut tx = self.pool.begin().await?;
        let repo_id: String =
            sqlx::query_scalar("SELECT id FROM active_repositories WHERE owner=? AND name=?")
                .bind(owner)
                .bind(repo)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        let (open, closed) = sqlx::query_as(
            "SELECT count(*) FILTER(WHERE state='open'),count(*) FILTER(WHERE state='closed')
            FROM issues WHERE repository_id=?1 AND (?2='' OR instr(lower(title),lower(?2))>0)",
        )
        .bind(&repo_id)
        .bind(q)
        .fetch_one(&mut *tx)
        .await?;
        let mut items: Vec<Summary> = sqlx::query_as(
            "SELECT id,title,state,author,created_at,edit_revision,comment_count,
            source_provider,original_number,source_url,external_author_id,original_login,local_author,imported_at
            FROM issue_details WHERE repository_id=?1 AND (?2='' OR instr(lower(title),lower(?2))>0)
            AND (?3='' OR state=?3) ORDER BY created_at DESC,id DESC LIMIT 26 OFFSET ?4",
        )
        .bind(repo_id)
        .bind(q)
        .bind(state)
        .bind(query.offset.unwrap_or_default())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let more = items.len() > 25;
        items.truncate(25);
        Ok(IssuePage {
            items,
            open,
            closed,
            more,
        })
    }

    pub async fn create_issue(
        &self,
        id: &str,
        input: &CreateIssueInput<'_>,
    ) -> Result<IssueRecord, StoreError> {
        validate(input.title, input.body)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let repo: String =
            sqlx::query_scalar("SELECT id FROM active_repositories WHERE owner=? AND name=?")
                .bind(input.owner)
                .bind(input.repository)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        let author = project_writer(&mut tx, input.session, &repo).await?;
        sqlx::query("INSERT INTO issues(id,repository_id,title,body,author) VALUES(?,?,?,?,?)")
            .bind(id)
            .bind(repo)
            .bind(input.title)
            .bind(input.body)
            .bind(author)
            .execute(&mut *tx)
            .await?;
        let issue = current(&mut tx, id).await?;
        audit(&mut tx, &issue, "issue.created", json!({})).await?;
        tx.commit().await?;
        Ok(issue)
    }

    pub async fn update_issue(
        &self,
        id: &str,
        input: &UpdateIssueInput<'_>,
    ) -> Result<IssueRecord, StoreError> {
        validate(input.title, input.body)?;
        if !matches!(input.state, "open" | "closed") {
            return Err(StoreError::InvalidValue("issue fields".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let old = current(&mut tx, id).await?;
        project_writer(&mut tx, input.session, &old.repository_id).await?;
        if old.origin.imported_at.is_some() {
            return Err(StoreError::Forbidden);
        }
        if old.edit_revision != input.expected_revision
            || (old.title == input.title && old.body == input.body && old.state == input.state)
        {
            return Err(StoreError::Conflict);
        }
        sqlx::query("UPDATE issues SET title=?,body=?,state=?,updated_at=CURRENT_TIMESTAMP,edit_revision=edit_revision+1 WHERE id=?")
            .bind(input.title).bind(input.body).bind(input.state).bind(id).execute(&mut *tx).await?;
        let issue = current(&mut tx, id).await?;
        audit(
            &mut tx,
            &issue,
            "issue.updated",
            json!({"from":old.state,"to":input.state}),
        )
        .await?;
        tx.commit().await?;
        Ok(issue)
    }

    pub async fn create_issue_comment(
        &self,
        id: &str,
        input: &CreateIssueCommentInput<'_>,
    ) -> Result<IssueCommentRecord, StoreError> {
        if input.body.trim().is_empty() || input.body.len() > 100_000 {
            return Err(StoreError::InvalidValue("issue comment fields".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let issue = current(&mut tx, input.issue_id).await?;
        let author = project_writer(&mut tx, input.session, &issue.repository_id).await?;
        sqlx::query("INSERT INTO issue_comments(id,issue_id,author,body) VALUES(?,?,?,?)")
            .bind(id)
            .bind(input.issue_id)
            .bind(author)
            .bind(input.body)
            .execute(&mut *tx)
            .await?;
        let comment = sqlx::query_as("SELECT * FROM forge_comments WHERE id=?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        audit(&mut tx, &issue, "issue.commented", json!({"comment_id":id})).await?;
        tx.commit().await?;
        Ok(comment)
    }

    pub async fn change_issue_link(
        &self,
        session: &str,
        id: &str,
        change: IssueLink,
    ) -> Result<IssueRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let issue = current(&mut tx, id).await?;
        project_writer(&mut tx, session, &issue.repository_id).await?;
        let updated = apply_link(&mut tx, &issue.repository_id, id, change).await?;
        tx.commit().await?;
        Ok(updated)
    }
}

// Called after project authorization, including inside the initial Task + Run transaction.
pub(super) async fn apply_link(
    tx: &mut Tx<'_>,
    repo: &str,
    id: &str,
    change: IssueLink,
) -> Result<IssueRecord, StoreError> {
    let changed = sqlx::query(
        "UPDATE issues SET edit_revision=edit_revision+1,updated_at=CURRENT_TIMESTAMP
        WHERE id=? AND repository_id=? AND edit_revision=?",
    )
    .bind(id)
    .bind(repo)
    .bind(change.expected_revision)
    .execute(&mut **tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(StoreError::Conflict);
    }
    let (task, pr) = match &change.target {
        LinkTarget::Task(key) => (Some(key), None),
        LinkTarget::PullRequest(key) => (None, Some(key)),
    };
    let query = if change.linked {
        "INSERT INTO issue_links(issue_id,task_id,pr_id) SELECT ?1,?2,?3
         WHERE (SELECT count(*) FROM issue_links WHERE issue_id=?1)<64 AND
          (EXISTS(SELECT 1 FROM tasks WHERE id=?2 AND repository_id=?4) OR
           EXISTS(SELECT 1 FROM pull_requests WHERE id=?3 AND repository_id=?4))
         ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM issue_links WHERE issue_id=?1 AND task_id IS ?2 AND pr_id IS ?3 AND
          (EXISTS(SELECT 1 FROM tasks WHERE id=?2 AND repository_id=?4) OR
           EXISTS(SELECT 1 FROM pull_requests WHERE id=?3 AND repository_id=?4))"
    };
    let result = sqlx::query(query)
        .bind(id)
        .bind(task)
        .bind(pr)
        .bind(repo)
        .execute(&mut **tx)
        .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Conflict);
    }
    let issue = current(tx, id).await?;
    audit(
        tx,
        &issue,
        if change.linked {
            "issue.linked"
        } else {
            "issue.unlinked"
        },
        json!({"target":change.target}),
    )
    .await?;
    Ok(issue)
}
