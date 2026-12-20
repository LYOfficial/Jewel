// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform rules pin user or team IDs; repository rules only add individuals.
use super::{validate_name, PullRequestRecord, Store, StoreError};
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

pub(super) async fn migrate_teams(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('merge_intents') WHERE name='team_policy_revision')",
    ).fetch_one(&mut *tx).await? {
        sqlx::query("ALTER TABLE merge_intents ADD COLUMN team_policy_revision INTEGER")
            .execute(&mut *tx).await?;
    }
    sqlx::raw_sql(include_str!("team_approvals.sql"))
        .execute(&mut *tx)
        .await?;
    super::merge_pool::migrate_team_queue(&mut tx).await?;
    tx.commit().await?;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
}

fn invalid() -> StoreError {
    StoreError::InvalidValue("path approval rules".into())
}

fn parse(text: &str, platform: bool) -> Result<BTreeSet<(&str, &str)>, StoreError> {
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
        if let Some((org, team)) = name.split_once('/') {
            if !platform {
                return Err(invalid());
            }
            validate_name(org, "organization").map_err(|_| invalid())?;
            validate_name(team, "team name").map_err(|_| invalid())?;
        } else {
            validate_name(name, "username").map_err(|_| invalid())?;
        }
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
    crate::remove_fixture_files(file);
    Ok(())
}

type Tx<'a> = Transaction<'a, Sqlite>;

async fn policy(tx: &mut Tx<'_>, owner: &str, name: &str) -> Result<(String, i64), StoreError> {
    sqlx::query_as("SELECT r.id,coalesce(p.revision,0) FROM active_repositories r LEFT JOIN path_policies p ON p.repository_id=r.id WHERE r.owner=? AND r.name=?")
        .bind(owner).bind(name).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)
}

async fn individual_rules(
    tx: &mut Tx<'_>,
    repo: &str,
) -> Result<Vec<(String, String)>, StoreError> {
    Ok(sqlx::query_as("SELECT p.pattern,u.username FROM path_approvers p JOIN users u ON u.id=p.user_id WHERE p.repository_id=? ORDER BY p.pattern,u.username")
        .bind(repo).fetch_all(&mut **tx).await?)
}

// Check the original session and assignment again inside the signing transaction.
// Do not expose whether an unassigned PR exists.
async fn assigned_pull(
    tx: &mut Tx<'_>,
    pr: &str,
    session: &str,
) -> Result<(String, PullRequestRecord), StoreError> {
    let actor = super::human_session(tx, session, false).await?;
    let pull = sqlx::query_as("SELECT p.* FROM forge_pulls p WHERE p.id=? AND p.state='open'
        AND p.imported_at IS NULL AND NOT EXISTS (SELECT 1 FROM merge_intents WHERE pr_id=p.id)
        AND EXISTS (SELECT 1 FROM path_team_approvers a JOIN eligible_team_approvers e USING(repository_id,team_id)
            WHERE a.repository_id=p.repository_id AND e.user_id=?)")
        .bind(pr).bind(&actor).fetch_optional(&mut **tx).await?.ok_or(StoreError::Forbidden)?;
    Ok((actor, pull))
}

#[derive(sqlx::FromRow)]
struct TeamRule {
    pattern: String,
    username: String,
    team_id: String,
    signed_by: Option<String>,
}

impl From<TeamRule> for PathApproval {
    fn from(rule: TeamRule) -> Self {
        Self {
            pattern: rule.pattern,
            username: rule.username,
            approved: rule.signed_by.is_some(),
            platform: true,
            signed_by: rule.signed_by,
        }
    }
}

// The merge and general preview pass no actor: they must see even a team that
// can no longer sign. Only the restricted signing endpoint filters assignments.
async fn team_rules(
    tx: &mut Tx<'_>,
    pr: &str,
    source: &str,
    target: &str,
    evidence: &MergePaths,
    actor: Option<&str>,
) -> Result<Vec<TeamRule>, StoreError> {
    let mut rules: Vec<TeamRule> = sqlx::query_as(
        "SELECT a.pattern,a.username,a.team_id,(
            SELECT u.username FROM team_signatures s JOIN users u ON u.id=s.user_id
            JOIN eligible_team_approvers e USING(repository_id,team_id,user_id)
            WHERE s.pr_id=p.id AND s.edit_revision=p.edit_revision AND s.source_oid=?1 AND s.target_oid=?2
                AND s.policy_revision=v.revision AND s.repository_id=a.repository_id
                AND s.pattern=a.pattern AND s.team_id=a.team_id ORDER BY s.rowid LIMIT 1
         ) AS signed_by
         FROM pull_requests p JOIN path_team_approvers a USING(repository_id)
         JOIN path_policies v USING(repository_id) WHERE p.id=?3
         AND (?4 IS NULL OR EXISTS (SELECT 1 FROM eligible_team_approvers e
            WHERE e.repository_id=a.repository_id AND e.team_id=a.team_id AND e.user_id=?4))
         ORDER BY a.pattern,a.username",
    ).bind(source).bind(target).bind(pr).bind(actor).fetch_all(&mut **tx).await?;
    rules.retain(|rule| evidence.paths.iter().any(|p| matches(&rule.pattern, p)));
    Ok(rules)
}

// Only principals allowed to reach this repository's PR review endpoint.
async fn eligible(tx: &mut Tx<'_>, repo: &str) -> Result<Vec<(String, String)>, StoreError> {
    Ok(sqlx::query_as("SELECT u.username,u.id FROM users u JOIN active_repositories r ON r.id=?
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
        let mut entries = individual_rules(&mut tx, &repo).await?;
        entries.extend(
            sqlx::query_as::<_, (String, String)>(
                "SELECT pattern,username FROM path_team_approvers WHERE repository_id=?",
            )
            .bind(&repo)
            .fetch_all(&mut *tx)
            .await?,
        );
        entries.sort();
        let rules = entries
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
        let entries = parse(text, true)?;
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
        // Only a team-aware writer can retire the old assignments before bumping
        // the policy. An old binary must not replace a policy it cannot display.
        sqlx::query("DELETE FROM path_team_approvers WHERE repository_id=?")
            .bind(&repo)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO path_policies VALUES(?,?) ON CONFLICT(repository_id) DO UPDATE SET revision=excluded.revision").bind(&repo).bind(revision).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM path_approvers WHERE repository_id=?")
            .bind(&repo)
            .execute(&mut *tx)
            .await?;
        let mut lines = Vec::new();
        let mut pinned = Vec::new();
        let mut teams = Vec::new();
        for (pattern, user) in entries {
            lines.push(format!("{pattern} @{user}"));
            if user.contains('/') {
                let team: String = sqlx::query_scalar(
                    "INSERT INTO path_team_approvers(repository_id,pattern,team_id,username)
                    SELECT repository_id,?,team_id,username FROM eligible_team_approvers
                    WHERE repository_id=? AND username=? LIMIT 1 RETURNING team_id",
                )
                .bind(pattern)
                .bind(&repo)
                .bind(user)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(invalid)?;
                teams.push((pattern, team));
                continue;
            }
            let (_, id) = users.iter().find(|(n, _)| n == user).ok_or_else(invalid)?;
            sqlx::query("INSERT INTO path_approvers VALUES(?,?,?)")
                .bind(&repo)
                .bind(pattern)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            pinned.push((pattern, id));
        }
        super::schedules::audit(
            &mut tx,
            serde_json::json!({"event":"path_policy.updated","actor":actor,
            "repository_id":repo,"revision":revision,"rules":pinned,"teams":teams}),
        )
        .await?;
        tx.commit().await?;
        Ok(PathPolicy {
            revision,
            rules: lines.join("\n"),
        })
    }

    /// Internal preflight for computing Git evidence. Never return the record
    /// directly to a team signer; team access does not confer general PR access.
    pub async fn team_pull(
        &self,
        pr: &str,
        session: &str,
    ) -> Result<PullRequestRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let (_, pull) = assigned_pull(&mut tx, pr, session).await?;
        tx.commit().await?;
        Ok(pull)
    }

    pub async fn team_approval(
        &self,
        pr: &PullRequestRecord,
        session: &str,
        source: &str,
        target: &str,
        evidence: &MergePaths,
        sign: Option<(i64, &str)>,
    ) -> Result<(i64, String, Vec<PathApproval>), StoreError> {
        let mut tx = if sign.is_some() {
            self.pool.begin_with("BEGIN IMMEDIATE").await?
        } else {
            self.pool.begin().await?
        };
        let (actor, current) = assigned_pull(&mut tx, &pr.id, session).await?;
        if &current != pr {
            return Err(StoreError::PullRequestChanged);
        }
        let revision: i64 =
            sqlx::query_scalar("SELECT revision FROM path_policies WHERE repository_id=?")
                .bind(&pr.repository_id)
                .fetch_one(&mut *tx)
                .await?;
        if sign.is_some_and(|(expected, _)| expected != revision) {
            return Err(StoreError::Conflict);
        }
        let mut rules = team_rules(&mut tx, &pr.id, source, target, evidence, Some(&actor)).await?;
        if rules.is_empty() {
            return Err(StoreError::Forbidden);
        }
        if source.is_empty() || target.is_empty() {
            return Err(StoreError::InvalidValue("review fields".into()));
        }
        parse(&evidence.target_rules, false)?;
        parse(&evidence.merged_rules, false)?;
        // An unchanged policy and pair of commits can acquire additional
        // assignments. Bind the button to what this member actually reviewed,
        // including a revoke/regrant between GET and POST. Signatures themselves
        // don't change this token, so replaying a confirmed POST is idempotent.
        let roster: String = sqlx::query_scalar(
            "SELECT v.revision FROM organization_roster_versions v
            JOIN organization_teams t USING(organization_id) WHERE t.id=?",
        )
        .bind(&rules[0].team_id)
        .fetch_one(&mut *tx)
        .await?;
        let assignments: Vec<_> = rules.iter().map(|r| (&r.team_id, &r.pattern)).collect();
        let assignment_revision =
            super::hash_token(&serde_json::json!([pr.id, actor, roster, assignments]).to_string());
        if let Some((_, expected)) = sign {
            if expected != assignment_revision {
                return Err(StoreError::Conflict);
            }
            for rule in &rules {
                sqlx::query("INSERT INTO team_signatures(pr_id,repository_id,edit_revision,source_oid,target_oid,
                    policy_revision,pattern,team_id,user_id) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING")
                    .bind(&pr.id).bind(&pr.repository_id).bind(pr.edit_revision).bind(source).bind(target)
                    .bind(revision).bind(&rule.pattern).bind(&rule.team_id).bind(&actor).execute(&mut *tx).await?;
            }
            rules = team_rules(&mut tx, &pr.id, source, target, evidence, Some(&actor)).await?;
        }
        tx.commit().await?;
        Ok((
            revision,
            assignment_revision,
            rules.into_iter().map(PathApproval::from).collect(),
        ))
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
        let platform = individual_rules(tx, &repo).await?;
        let mut local = parse(&evidence.target_rules, false)?;
        local.extend(parse(&evidence.merged_rules, false)?);
        let mut result: Vec<_> = team_rules(tx, pr, source, target, evidence, None)
            .await?
            .into_iter()
            .map(PathApproval::from)
            .collect();
        if platform.is_empty() && local.is_empty() {
            return Ok(result);
        }
        let users = eligible(tx, &repo).await?;
        let approved:Vec<String>=sqlx::query_scalar("WITH latest AS (
            SELECT reviewer_id,decision,row_number() OVER (PARTITION BY reviewer_id ORDER BY sequence DESC) AS pos
            FROM current_pr_decisions WHERE pull_request_id=? AND source_oid=? AND target_oid=?)
            SELECT reviewer_id FROM latest WHERE pos=1 AND decision='approve'")
            .bind(pr).bind(source).bind(target).fetch_all(&mut **tx).await?;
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
                    signed_by: None,
                });
            }
        }
        result.sort_by(|a, b| {
            (!a.platform, &a.pattern, &a.username).cmp(&(!b.platform, &b.pattern, &b.username))
        });
        Ok(result)
    }
}

#[cfg(test)]
mod team_tests {
    use super::*;
    use crate::{empty_paths, with_request_actor};

    async fn fixture() -> Result<(Store, std::path::PathBuf, String), StoreError> {
        let path =
            std::env::temp_dir().join(format!("team-signatures-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let admin = crate::tests::trigger_admin(&store).await?;
        sqlx::raw_sql(
            "INSERT INTO organizations(id,slug,name) VALUES('o','acme','Acme'),('x','other','Other');
             INSERT INTO users(id,username,display_name) VALUES('a','alice','Alice'),('b','bob','Bob');
             INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0),('b','unused',0);
             INSERT INTO organization_memberships VALUES('o','a','team_only'),('o','b','guest'),('o','admin','owner'),('x','a','guest');
             INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('r','acme','code','main','private');
             INSERT INTO organization_teams VALUES('dev','o','dev'),('ops','o','ops'),('none','o','none'),('foreign','x','dev'),('empty','o','empty');
             INSERT INTO team_members VALUES('dev','a'),('dev','b'),('ops','b'),('none','a'),('foreign','a'),('empty','admin');
             INSERT INTO team_grants VALUES('dev','r','read'),('ops','r','write'),('foreign','r','write'),('empty','r','read');
             INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch) VALUES('pr','r','Title','','topic','main');
             INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework) VALUES('task','r','App','','single','human_required',2);
             INSERT INTO runs(id,task_id,state) VALUES('run','task','Reviewing');
             INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level) VALUES('job','run','CI','check','periodic');",
        ).execute(store.pool()).await?;
        Ok((store, path, admin))
    }

    #[tokio::test]
    async fn team_signatures_are_scoped_and_independent_of_reviews() -> Result<(), StoreError> {
        let (store, path, admin) = fixture().await?;
        let alice = store.issue_password_session("a", "unused").await?;
        let bob = store.issue_password_session("b", "unused").await?;
        let policy = "docs/ @acme/dev\nsrc/ @acme/dev\nsrc/ @acme/ops\nsrc/ @admin";
        with_request_actor("admin".into(), async {
            for bad in [
                "* @other/dev",
                "* @acme/none",
                "* @acme/empty",
                "* @acme/dev/ops",
                "* @acme/",
            ] {
                assert!(matches!(
                    store.set_path_policy("acme", "code", &admin, 0, bad).await,
                    Err(StoreError::InvalidValue(_))
                ));
            }
            store
                .set_path_policy("acme", "code", &admin, 0, policy)
                .await?;
            assert_eq!(
                store.path_policy("acme", "code", &admin).await?.rules,
                policy
            );
            assert!(matches!(
                store.team_pull("pr", &admin).await,
                Err(StoreError::Forbidden)
            ));
            Ok::<_, StoreError>(())
        })
        .await?;
        let mut evidence = MergePaths {
            paths: vec!["src/main.rs".into()],
            ..empty_paths()
        };
        evidence.merged_rules = "* @acme/dev".into();
        assert!(matches!(
            store.path_approvals("pr", "s", "t", &evidence).await,
            Err(StoreError::InvalidValue(_))
        ));
        evidence.merged_rules.clear();
        let pr = with_request_actor("a".into(), store.team_pull("pr", &alice)).await?;
        let sign = |revision| {
            with_request_actor(
                "a".into(),
                store.team_approval(&pr, &alice, "s", "t", &evidence, revision),
            )
        };
        let (revision, seen, items) = sign(None).await?;
        assert_eq!(items.len(), 1);
        assert_eq!(
            serde_json::json!(items[0]),
            serde_json::json!({"pattern":"src/","username":"acme/dev","platform":true,"approved":false})
        );
        assert!(matches!(
            with_request_actor(
                "a".into(),
                store.team_approval(
                    &pr,
                    &alice,
                    "s",
                    "t",
                    &empty_paths(),
                    Some((revision, &seen))
                )
            )
            .await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            sign(Some((0, &seen))).await,
            Err(StoreError::Conflict)
        ));
        sqlx::query("INSERT INTO team_members VALUES('ops','a')")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            sign(Some((revision, &seen))).await,
            Err(StoreError::Conflict)
        ));
        let (_, _, added) = sign(None).await?;
        assert_eq!(added.len(), 2);
        assert!(added.iter().all(|item| !item.approved));
        sqlx::query("DELETE FROM team_members WHERE team_id='ops' AND user_id='a'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            sign(Some((revision, &seen))).await,
            Err(StoreError::Conflict)
        ));
        let (_, refreshed, _) = sign(None).await?;
        for _ in 0..2 {
            let (_, _, items) = sign(Some((revision, &refreshed))).await?;
            assert_eq!(items[0].signed_by.as_deref(), Some("alice"));
        }
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM reviews),(SELECT count(*) FROM team_signatures),
            (SELECT count(*) FROM audit_log WHERE event->>'$.event'='path_approval.signed'
                AND event->>'$.actor'='a' AND event->>'$.team_id'='dev')",
        )
        .fetch_one(store.pool())
        .await?;
        assert_eq!(counts, (0, 1, 1));
        for (s, t) in [("s2", "t"), ("s", "t2")] {
            assert!(store
                .path_approvals("pr", s, t, &evidence)
                .await?
                .iter()
                .all(|a| !a.approved));
        }
        store
            .create_review(
                "review",
                &crate::CreateReviewInput {
                    pull_request_id: "pr",
                    reviewer_id: "admin",
                    source_oid: "s",
                    target_oid: "t",
                    body: "",
                    decision: "approve",
                },
            )
            .await?;
        assert!(matches!(
            store
                .merge_checked("pr", "s", "t", None, &evidence, || panic!(
                    "missing ops signature"
                ))
                .await,
            Err(StoreError::PathApprovalRequired)
        ));
        let (_, bob_seen, _) = with_request_actor(
            "b".into(),
            store.team_approval(&pr, &bob, "s", "t", &evidence, None),
        )
        .await?;
        let (_, _, items) = with_request_actor(
            "b".into(),
            store.team_approval(&pr, &bob, "s", "t", &evidence, Some((revision, &bob_seen))),
        )
        .await?;
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|a| a.approved));
        sqlx::query("DELETE FROM team_members WHERE user_id='a'")
            .execute(store.pool())
            .await?;
        let all = store.path_approvals("pr", "s", "t", &evidence).await?;
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|a| a.approved));
        assert_eq!(all[0].signed_by.as_deref(), Some("bob"));
        assert!(serde_json::json!(all[2]).get("signed_by").is_none());
        let legacy = sqlx::query("INSERT INTO merge_intents(attempt,pr_id,repository_id,target_branch,actor,source_oid,target_oid,tree_oid,merge_oid,approvals)
            VALUES('old','pr','r','main','admin','s','t','tree','merge','[]')").execute(store.pool()).await.unwrap_err();
        assert!(legacy.to_string().contains("team policy requires upgrade"));
        assert!(
            sqlx::query("UPDATE path_policies SET revision=2 WHERE repository_id='r'")
                .execute(store.pool())
                .await
                .unwrap_err()
                .to_string()
                .contains("team policy requires upgrade")
        );
        let attempt = store
            .prepare_checked(("pr", 0, None), "s", "t", None, &evidence, || {
                Ok(crate::PreparedMerge {
                    method: Default::default(),
                    tree_oid: "tree".into(),
                    merge_oid: "merge".into(),
                })
            })
            .await?;
        sqlx::raw_sql("DELETE FROM team_grants WHERE team_id='ops'; INSERT INTO team_grants VALUES('ops','r','read');")
            .execute(store.pool()).await?;
        assert!(matches!(
            store
                .resolve_merge(&attempt, false, |_| panic!("revoked before publication"))
                .await,
            Err(StoreError::PathApprovalRequired)
        ));
        assert!(store.pending_merges(true).await?.is_empty());
        assert_eq!(store.pull_request("pr").await?.state, "open");
        with_request_actor(
            "admin".into(),
            store.set_path_policy("acme", "code", &admin, revision, policy),
        )
        .await?;
        let all = store.path_approvals("pr", "s", "t", &evidence).await?;
        assert!(!all[0].approved && !all[1].approved && all[2].approved);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn team_revocation_is_permanent_and_wakes_waiters() -> Result<(), StoreError> {
        let (store, path, admin) = fixture().await?;
        let session = store.issue_password_session("a", "unused").await?;
        with_request_actor(
            "admin".into(),
            store.set_path_policy("acme", "code", &admin, 0, "* @acme/dev"),
        )
        .await?;
        let evidence = MergePaths {
            paths: vec!["file".into()],
            ..empty_paths()
        };
        let pr = with_request_actor("a".into(), store.team_pull("pr", &session)).await?;
        let sign = || async {
            with_request_actor("a".into(), async {
                let (_, seen, _) = store
                    .team_approval(&pr, &session, "s", "t", &evidence, None)
                    .await?;
                store
                    .team_approval(&pr, &session, "s", "t", &evidence, Some((1, &seen)))
                    .await
            })
            .await
        };
        let park = || {
            sqlx::query("INSERT INTO merge_signature_wait VALUES('pr','job')").execute(store.pool())
        };
        let waiting = || {
            sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM merge_signature_wait)")
                .fetch_one(store.pool())
        };
        for (revoke, restore) in [
            (
                "DELETE FROM team_members WHERE team_id='dev' AND user_id='a'",
                "INSERT INTO team_members VALUES('dev','a')",
            ),
            (
                "DELETE FROM team_grants WHERE team_id='dev'",
                "INSERT INTO team_grants VALUES('dev','r','write')",
            ),
            (
                "DELETE FROM organization_memberships WHERE organization_id='o' AND user_id='a'",
                "INSERT INTO organization_memberships VALUES('o','a','guest');
                 INSERT INTO team_members VALUES('dev','a')",
            ),
        ] {
            park().await?;
            assert!(sign().await?.2[0].approved);
            assert!(!waiting().await?);
            park().await?;
            sqlx::query(revoke).execute(store.pool()).await?;
            assert!(!waiting().await?);
            assert!(matches!(sign().await, Err(StoreError::Forbidden)));
            sqlx::raw_sql(restore).execute(store.pool()).await?;
            assert!(!store.path_approvals("pr", "s", "t", &evidence).await?[0].approved);
        }
        sign().await?;
        sqlx::query("UPDATE pull_requests SET edit_revision=1")
            .execute(store.pool())
            .await?;
        assert!(matches!(sign().await, Err(StoreError::PullRequestChanged)));
        assert!(!store.path_approvals("pr", "s", "t", &evidence).await?[0].approved);
        sqlx::raw_sql(
            "DELETE FROM organization_teams WHERE id='dev';
            INSERT INTO organization_teams VALUES('replacement','o','dev');
            INSERT INTO team_members VALUES('replacement','a');
            INSERT INTO team_grants VALUES('replacement','r','read');",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            with_request_actor("a".into(), store.team_pull("pr", &session)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(!store.path_approvals("pr", "s", "t", &evidence).await?[0].approved);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn signing_rechecks_session_after_lock_and_rolls_back_on_audit_failure(
    ) -> Result<(), StoreError> {
        let (store, path, admin) = fixture().await?;
        let revoked = store.issue_password_session("a", "unused").await?;
        let live = store.issue_password_session("a", "unused").await?;
        with_request_actor(
            "admin".into(),
            store.set_path_policy("acme", "code", &admin, 0, "* @acme/dev"),
        )
        .await?;
        let evidence = MergePaths {
            paths: vec!["file".into()],
            ..empty_paths()
        };
        with_request_actor("a".into(), async {
            let pr = store.team_pull("pr", &revoked).await?;
            let (_, seen, _) = store.team_approval(&pr, &revoked, "s", "t", &evidence, None).await?;
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(crate::hash_token(&revoked)).execute(&mut *lock).await?;
            let pending = store.team_approval(&pr, &revoked, "s", "t", &evidence, Some((1, &seen)));
            tokio::pin!(pending);
            assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending).await.is_err());
            lock.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            sqlx::raw_sql("INSERT INTO merge_signature_wait VALUES('pr','job');
                CREATE TRIGGER fail_signature BEFORE INSERT ON audit_log
                WHEN NEW.event->>'$.event'='path_approval.signed' BEGIN SELECT RAISE(ABORT,'audit failed'); END;")
                .execute(store.pool()).await?;
            assert!(matches!(store.team_approval(&pr, &live, "s", "t", &evidence, Some((1, &seen))).await, Err(StoreError::Database(_))));
            assert!(!store.path_approvals("pr", "s", "t", &evidence).await?[0].approved);
            assert!(sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM merge_signature_wait)").fetch_one(store.pool()).await?);
            Ok::<_, StoreError>(())
        }).await?;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }
}
