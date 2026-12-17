// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform rules are pinned to user IDs; repository rules are additive.
use super::{validate_name, Store, StoreError};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::collections::BTreeSet;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS path_policies (
        repository_id TEXT PRIMARY KEY REFERENCES repositories(id), revision INTEGER NOT NULL)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS path_approvers (
        repository_id TEXT NOT NULL REFERENCES path_policies(repository_id),
        pattern TEXT NOT NULL, user_id TEXT NOT NULL REFERENCES users(id),
        PRIMARY KEY(repository_id,pattern,user_id))",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PathPolicy {
    pub revision: i64,
    pub rules: String,
}

pub struct MergePaths {
    pub paths: Vec<String>,
    pub target_rules: String,
    pub merged_rules: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PathApproval {
    pub pattern: String,
    pub username: String,
    pub approved: bool,
    pub platform: bool,
}

fn invalid() -> StoreError {
    StoreError::InvalidValue("path approval rules".into())
}

fn parse(text: &str) -> Result<BTreeSet<(&str, &str)>, StoreError> {
    if text.len() > 32768 {
        return Err(invalid());
    }
    let mut rules = BTreeSet::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let mut fields = line.split_whitespace();
        let pattern = fields.next().ok_or_else(invalid)?;
        let name = fields
            .next()
            .and_then(|s| s.strip_prefix('@'))
            .ok_or_else(invalid)?;
        validate_name(name, "username").map_err(|_| invalid())?;
        if fields.next().is_some()
            || pattern.len() > 512
            || pattern.chars().any(char::is_control)
            || (pattern != "*"
                && (pattern.contains(['*', '?', '[', ']', '\\'])
                    || pattern
                        .strip_suffix('/')
                        .unwrap_or(pattern)
                        .split('/')
                        .any(|s| matches!(s, "" | "." | ".."))))
        {
            return Err(invalid());
        }
        rules.insert((pattern, name));
        if rules.len() > 128 {
            return Err(invalid());
        }
    }
    Ok(rules)
}

fn matches(pattern: &str, path: &str) -> bool {
    pattern == "*" || pattern == path || (pattern.ends_with('/') && path.starts_with(pattern))
}

#[cfg(test)]
#[tokio::test]
async fn platform_and_tree_rules_accumulate_and_recheck_revisions() -> Result<(), StoreError> {
    use crate::{CreatePullRequestInput, CreateReviewInput, CreateUserInput};
    let file = std::env::temp_dir().join(format!("jewel-paths-{}.db", uuid::Uuid::now_v7()));
    let store = Store::connect(&file).await?;
    let admin = String::from("admin");
    let session = crate::tests::trigger_admin(&store).await?;
    let revoked = store.issue_password_session(&admin, "unused").await?;
    for (username, kind) in [("alice", "human"), ("bot", "agent")] {
        store
            .create_user(
                username,
                &CreateUserInput {
                    username,
                    kind,
                    display_name: username,
                },
            )
            .await?;
    }
    store
        .create_repository("repo", "alice", "api", "main", "private")
        .await?;
    store
        .create_pull_request(
            "pr",
            None,
            &CreatePullRequestInput {
                owner: "alice",
                repository: "api",
                source_branch: "topic",
                target_branch: None,
                title: "Add file",
                body: "",
            },
        )
        .await?;
    assert!(matches!(
        store
            .set_path_policy("alice", "api", "alice", 0, "* @alice")
            .await,
        Err(StoreError::Forbidden)
    ));
    let save = |rules: &'static str| {
        crate::with_request_actor(
            admin.clone(),
            store.set_path_policy("alice", "api", &session, 0, rules),
        )
    };
    let read =
        || crate::with_request_actor(admin.clone(), store.path_policy("alice", "api", &session));
    // Revoke only the requesting session while the policy writer waits for SQLite.
    let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
        .bind(crate::hash_token(&revoked))
        .execute(&mut *lock)
        .await?;
    let pending = crate::with_request_actor(
        admin.clone(),
        store.set_path_policy("alice", "api", &revoked, 0, "* @alice"),
    );
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
            .await
            .is_err()
    );
    lock.commit().await?;
    assert!(matches!(pending.await, Err(StoreError::Forbidden)));
    assert!(matches!(
        crate::with_request_actor(admin.clone(), store.path_policy("alice", "api", &revoked)).await,
        Err(StoreError::Forbidden)
    ));
    assert!(matches!(
        crate::with_request_actor("alice".into(), store.path_policy("alice", "api", &session))
            .await,
        Err(StoreError::Forbidden)
    ));
    sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
        .execute(&store.pool)
        .await?;
    assert!(matches!(read().await, Err(StoreError::Forbidden)));
    assert!(matches!(save("* @alice").await, Err(StoreError::Forbidden)));
    sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
        .execute(&store.pool)
        .await?;
    assert_eq!(read().await?.revision, 0);
    for bad in [
        "../x @alice",
        "a//b @alice",
        "*.md @admin",
        "/ @admin",
        "dir/ @bot",
        "* @alice @admin",
    ] {
        assert!(matches!(save(bad).await, Err(StoreError::InvalidValue(_))));
    }
    let policy = save("# team\nsrc/ @alice\nsrc/ @alice").await?;
    assert_eq!(policy.revision, 1);
    assert!(matches!(save("").await, Err(StoreError::Conflict)));
    assert_eq!(read().await?.rules, "src/ @alice");
    let mut paths = MergePaths {
        paths: vec!["src-old/lib.rs".into()],
        target_rules: "README @admin".into(),
        merged_rules: "src/lib.rs @admin".into(),
    };
    assert!(store
        .path_approvals("pr", "s", "t", &paths)
        .await?
        .is_empty());
    paths.paths.push("src/lib.rs".into());
    let review = CreateReviewInput {
        pull_request_id: "pr",
        reviewer_id: &admin,
        source_oid: "s",
        target_oid: "t",
        body: "",
        decision: "approve",
    };
    store.create_review("first", &review).await?;
    let checked = store.path_approvals("pr", "s", "t", &paths).await?;
    assert_eq!(checked.len(), 2);
    assert!(!checked[0].approved && checked[1].approved);
    assert!(matches!(
        store
            .merge_checked("pr", "s", "t", None, &paths, || panic!(
                "missing platform signature"
            ))
            .await,
        Err(StoreError::PathApprovalRequired)
    ));
    store
        .create_review(
            "second",
            &CreateReviewInput {
                reviewer_id: "alice",
                ..review
            },
        )
        .await?;
    for (s, t) in [("s", "new"), ("new", "t")] {
        assert!(store
            .path_approvals("pr", s, t, &paths)
            .await?
            .iter()
            .all(|r| !r.approved));
    }
    assert!(store
        .path_approvals("pr", "s", "t", &paths)
        .await?
        .iter()
        .all(|r| r.approved));
    store
        .create_review(
            "revoked",
            &CreateReviewInput {
                decision: "request_changes",
                ..review
            },
        )
        .await?;
    assert!(!store.path_approvals("pr", "s", "t", &paths).await?[1].approved);
    assert!(matches!(
        crate::with_request_actor(
            admin.clone(),
            store.set_path_policy("alice", "api", &session, 1, "* @admin\nsrc/ @bot")
        )
        .await,
        Err(StoreError::InvalidValue(_))
    ));
    assert_eq!(read().await?.revision, 1);
    store.pool.close().await;
    let _ = std::fs::remove_file(file);
    Ok(())
}

type Tx<'a> = Transaction<'a, Sqlite>;

async fn policy(tx: &mut Tx<'_>, owner: &str, name: &str) -> Result<(String, i64), StoreError> {
    sqlx::query_as("SELECT r.id,coalesce(p.revision,0) FROM repositories r LEFT JOIN path_policies p ON p.repository_id=r.id WHERE r.owner=? AND r.name=?")
        .bind(owner).bind(name).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)
}

async fn rules(tx: &mut Tx<'_>, repo: &str) -> Result<Vec<(String, String)>, StoreError> {
    Ok(sqlx::query_as("SELECT p.pattern,u.username FROM path_approvers p JOIN users u ON u.id=p.user_id WHERE p.repository_id=? ORDER BY p.pattern,u.username")
        .bind(repo).fetch_all(&mut **tx).await?)
}

// Only principals allowed to reach this repository's PR review endpoint.
async fn eligible(tx: &mut Tx<'_>, repo: &str) -> Result<Vec<(String, String)>, StoreError> {
    Ok(sqlx::query_as("SELECT u.username,u.id FROM users u JOIN repositories r ON r.id=?
        WHERE u.kind='human' AND (u.is_superadmin OR (u.username=r.owner AND NOT EXISTS (SELECT 1 FROM organizations WHERE slug=r.owner)))")
        .bind(repo).fetch_all(&mut **tx).await?)
}

impl Store {
    pub async fn path_policy(
        &self,
        owner: &str,
        name: &str,
        session: &str,
    ) -> Result<PathPolicy, StoreError> {
        let mut tx = self.pool.begin().await?;
        super::admin_session(&mut tx, session).await?;
        let (repo, revision) = policy(&mut tx, owner, name).await?;
        let rules = rules(&mut tx, &repo)
            .await?
            .into_iter()
            .map(|(p, u)| format!("{p} @{u}"))
            .collect::<Vec<_>>()
            .join("\n");
        tx.commit().await?;
        Ok(PathPolicy { revision, rules })
    }

    pub async fn set_path_policy(
        &self,
        owner: &str,
        name: &str,
        session: &str,
        expected: i64,
        text: &str,
    ) -> Result<PathPolicy, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = super::admin_session(&mut tx, session).await?;
        let entries = parse(text)?;
        let (repo, revision) = policy(&mut tx, owner, name).await?;
        if expected != revision {
            return Err(StoreError::Conflict);
        }
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM merge_intents WHERE repository_id=?)",
        )
        .bind(&repo)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::InvalidTransition("merge in progress".into()));
        }
        let users = eligible(&mut tx, &repo).await?;
        let revision = revision.checked_add(1).ok_or(StoreError::Conflict)?;
        sqlx::query("DELETE FROM merge_signature_wait WHERE pr_id IN (SELECT id FROM pull_requests WHERE repository_id=?)")
            .bind(&repo).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO path_policies VALUES(?,?) ON CONFLICT(repository_id) DO UPDATE SET revision=excluded.revision").bind(&repo).bind(revision).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM path_approvers WHERE repository_id=?")
            .bind(&repo)
            .execute(&mut *tx)
            .await?;
        let mut lines = Vec::new();
        let mut pinned = Vec::new();
        for (pattern, user) in entries {
            let (_, id) = users.iter().find(|(n, _)| n == user).ok_or_else(invalid)?;
            sqlx::query("INSERT INTO path_approvers VALUES(?,?,?)")
                .bind(&repo)
                .bind(pattern)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            lines.push(format!("{pattern} @{user}"));
            pinned.push((pattern, id));
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(?)").bind(serde_json::json!({"event":"path_policy.updated","actor":actor,"repository_id":repo,"revision":revision,"rules":pinned}).to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(PathPolicy {
            revision,
            rules: lines.join("\n"),
        })
    }

    pub async fn path_approvals(
        &self,
        pr: &str,
        source: &str,
        target: &str,
        evidence: &MergePaths,
    ) -> Result<Vec<PathApproval>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let result = Self::path_approvals_in(&mut tx, pr, source, target, evidence).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn path_approvals_in(
        tx: &mut Tx<'_>,
        pr: &str,
        source: &str,
        target: &str,
        evidence: &MergePaths,
    ) -> Result<Vec<PathApproval>, StoreError> {
        let repo: String = sqlx::query_scalar("SELECT repository_id FROM pull_requests WHERE id=?")
            .bind(pr)
            .fetch_one(&mut **tx)
            .await?;
        let platform = rules(tx, &repo).await?;
        let mut local = parse(&evidence.target_rules)?;
        local.extend(parse(&evidence.merged_rules)?);
        if platform.is_empty() && local.is_empty() {
            return Ok(vec![]);
        }
        let users = eligible(tx, &repo).await?;
        let approved:Vec<String>=sqlx::query_scalar("WITH latest AS (
            SELECT reviewer_id,decision,row_number() OVER (PARTITION BY reviewer_id ORDER BY sequence DESC) AS pos
            FROM current_pr_decisions WHERE pull_request_id=? AND source_oid=? AND target_oid=?)
            SELECT reviewer_id FROM latest WHERE pos=1 AND decision='approve'")
            .bind(pr).bind(source).bind(target).fetch_all(&mut **tx).await?;
        let mut result = Vec::new();
        let policy_changed = evidence.paths.iter().any(|s| s == ".jewel/owners");
        for (pattern, user, platform) in platform
            .iter()
            .map(|(p, u)| (p.as_str(), u.as_str(), true))
            .chain(local.into_iter().map(|(p, u)| (p, u, false)))
        {
            let (_, id) = users.iter().find(|(n, _)| n == user).ok_or_else(invalid)?;
            if (!platform && policy_changed) || evidence.paths.iter().any(|p| matches(pattern, p)) {
                result.push(PathApproval {
                    pattern: pattern.into(),
                    username: user.into(),
                    approved: approved.contains(id),
                    platform,
                });
            }
        }
        Ok(result)
    }
}
