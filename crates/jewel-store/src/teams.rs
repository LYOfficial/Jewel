// SPDX-License-Identifier: GPL-3.0-or-later
//! Organization teams grant repository access only to current organization members.
use super::*;
use sqlx::{types::Json, Sqlite, Transaction};
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS organization_teams(
            id TEXT PRIMARY KEY NOT NULL,
            organization_id TEXT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
            name TEXT NOT NULL, UNIQUE(organization_id,name COLLATE NOCASE));
        CREATE TABLE IF NOT EXISTS team_members(
            team_id TEXT NOT NULL REFERENCES organization_teams(id) ON DELETE CASCADE,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            PRIMARY KEY(team_id,user_id));
        CREATE INDEX IF NOT EXISTS teams_by_user ON team_members(user_id,team_id);
        CREATE TABLE IF NOT EXISTS team_grants(
            team_id TEXT NOT NULL REFERENCES organization_teams(id) ON DELETE CASCADE,
            repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
            role TEXT NOT NULL CHECK(role IN ('read','write')),
            PRIMARY KEY(team_id,repository_id));
        CREATE INDEX IF NOT EXISTS teams_by_repository ON team_grants(repository_id,team_id);

        CREATE TRIGGER IF NOT EXISTS leave_teams AFTER DELETE ON organization_memberships BEGIN
            DELETE FROM team_members WHERE user_id=OLD.user_id AND team_id IN
                (SELECT id FROM organization_teams WHERE organization_id=OLD.organization_id);
        END;
        CREATE TRIGGER IF NOT EXISTS move_team_member AFTER UPDATE OF organization_id,user_id ON organization_memberships
        WHEN OLD.organization_id<>NEW.organization_id OR OLD.user_id<>NEW.user_id BEGIN
            DELETE FROM team_members WHERE user_id=OLD.user_id AND team_id IN
                (SELECT id FROM organization_teams WHERE organization_id=OLD.organization_id);
        END;
        CREATE TRIGGER IF NOT EXISTS remove_ineligible_team_member AFTER UPDATE OF kind,is_superadmin ON users
        WHEN NEW.kind<>'human' OR NEW.is_superadmin BEGIN
            DELETE FROM team_members WHERE user_id=OLD.id;
        END;
        CREATE TRIGGER IF NOT EXISTS remove_team_login AFTER DELETE ON auth_accounts BEGIN
            DELETE FROM team_members WHERE user_id=OLD.user_id;
        END;

        -- A team insert establishes the shared version even on pre-roster databases.
        -- Subsequent changes also invalidate reviews of inherited repository access.
        CREATE TRIGGER IF NOT EXISTS team_insert AFTER INSERT ON organization_teams BEGIN
            INSERT INTO organization_roster_versions VALUES(NEW.organization_id,hex(randomblob(16)))
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;
        CREATE TRIGGER IF NOT EXISTS team_delete AFTER DELETE ON organization_teams BEGIN
            UPDATE organization_roster_versions SET revision=hex(randomblob(16))
            WHERE organization_id=OLD.organization_id;
        END;
        CREATE TRIGGER IF NOT EXISTS team_immutable BEFORE UPDATE ON organization_teams BEGIN
            SELECT RAISE(ABORT,'immutable team identity');
        END;
        CREATE TRIGGER IF NOT EXISTS team_member_insert AFTER INSERT ON team_members BEGIN
            UPDATE organization_roster_versions SET revision=hex(randomblob(16))
            WHERE organization_id=(SELECT organization_id FROM organization_teams WHERE id=NEW.team_id);
        END;
        CREATE TRIGGER IF NOT EXISTS team_member_delete AFTER DELETE ON team_members BEGIN
            UPDATE organization_roster_versions SET revision=hex(randomblob(16))
            WHERE organization_id=(SELECT organization_id FROM organization_teams WHERE id=OLD.team_id);
        END;
        CREATE TRIGGER IF NOT EXISTS team_member_update AFTER UPDATE ON team_members BEGIN
            UPDATE organization_roster_versions SET revision=hex(randomblob(16))
            WHERE organization_id IN (SELECT organization_id FROM organization_teams WHERE id IN (OLD.team_id,NEW.team_id));
        END;
        CREATE TRIGGER IF NOT EXISTS team_grant_insert AFTER INSERT ON team_grants BEGIN
            UPDATE organization_roster_versions SET revision=hex(randomblob(16))
            WHERE organization_id=(SELECT organization_id FROM organization_teams WHERE id=NEW.team_id);
        END;
        CREATE TRIGGER IF NOT EXISTS team_grant_delete AFTER DELETE ON team_grants BEGIN
            UPDATE organization_roster_versions SET revision=hex(randomblob(16))
            WHERE organization_id=(SELECT organization_id FROM organization_teams WHERE id=OLD.team_id);
        END;
        CREATE TRIGGER IF NOT EXISTS team_grant_update AFTER UPDATE ON team_grants BEGIN
            UPDATE organization_roster_versions SET revision=hex(randomblob(16))
            WHERE organization_id IN (SELECT organization_id FROM organization_teams WHERE id IN (OLD.team_id,NEW.team_id));
        END;

        -- Repository catalog changes affect the team editor, not unrelated role edits.
        CREATE TABLE IF NOT EXISTS team_repository_versions(
            organization_id TEXT PRIMARY KEY REFERENCES organizations(id) ON DELETE CASCADE,
            revision TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS team_repo_insert AFTER INSERT ON repositories BEGIN
            INSERT INTO team_repository_versions SELECT id,hex(randomblob(16)) FROM organizations WHERE slug=NEW.owner
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;
        CREATE TRIGGER IF NOT EXISTS team_repo_delete AFTER DELETE ON repositories BEGIN
            INSERT INTO team_repository_versions SELECT id,hex(randomblob(16)) FROM organizations WHERE slug=OLD.owner
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;
        CREATE TRIGGER IF NOT EXISTS team_repo_update AFTER UPDATE ON repositories BEGIN
            DELETE FROM team_grants WHERE repository_id=OLD.id AND OLD.owner<>NEW.owner;
            INSERT INTO team_repository_versions SELECT id,hex(randomblob(16)) FROM organizations WHERE slug IN (OLD.owner,NEW.owner)
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;
        CREATE TRIGGER IF NOT EXISTS team_org_rename AFTER UPDATE OF slug ON organizations WHEN OLD.slug<>NEW.slug BEGIN
            DELETE FROM team_grants WHERE team_id IN (SELECT id FROM organization_teams WHERE organization_id=OLD.id);
            INSERT INTO team_repository_versions VALUES(NEW.id,hex(randomblob(16)))
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
struct TeamMember {
    user_id: String,
    username: String,
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
struct TeamRepository {
    id: String,
    name: String,
}

#[derive(Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeamGrant {
    pub repository_id: String,
    #[schema(pattern = "^(read|write)$")]
    pub role: String,
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
struct OrganizationTeam {
    id: String,
    name: String,
    #[sqlx(json)]
    user_ids: Vec<String>,
    #[sqlx(json)]
    grants: Vec<TeamGrant>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TeamRoster {
    revision: String,
    members: Vec<TeamMember>,
    repositories: Vec<TeamRepository>,
    items: Vec<OrganizationTeam>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeamChange {
    pub expected_revision: String,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub team_id: Option<String>,
    #[schema(min_length = 1, max_length = 100)]
    pub name: String,
    pub user_ids: Vec<String>,
    pub grants: Vec<TeamGrant>,
}

async fn roster(tx: &mut Transaction<'_, Sqlite>, org: &str) -> Result<TeamRoster, StoreError> {
    let version: String = sqlx::query_scalar(
        "SELECT json_array(o.id,o.slug,v.revision,r.revision) FROM organizations o
         LEFT JOIN organization_roster_versions v ON v.organization_id=o.id
         LEFT JOIN team_repository_versions r ON r.organization_id=o.id WHERE o.id=?",
    )
    .bind(org)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    let members: Vec<TeamMember> = sqlx::query_as(
        "SELECT m.user_id,u.username FROM organization_memberships m
         JOIN users u ON u.id=m.user_id JOIN auth_accounts a ON a.user_id=m.user_id
         WHERE m.organization_id=? AND u.kind='human' AND NOT u.is_superadmin ORDER BY u.username",
    )
    .bind(org)
    .fetch_all(&mut **tx)
    .await?;
    let repositories = sqlx::query_as(
        "SELECT r.id,r.name FROM active_repositories r JOIN organizations o ON o.slug=r.owner
         WHERE o.id=? ORDER BY r.name",
    )
    .bind(org)
    .fetch_all(&mut **tx)
    .await?;
    let items = sqlx::query_as(
        "SELECT t.id,t.name,
            (SELECT json_group_array(user_id ORDER BY user_id) FROM team_members WHERE team_id=t.id) AS user_ids,
            (SELECT json_group_array(json_object('repository_id',repository_id,'role',role) ORDER BY repository_id)
             FROM team_grants WHERE team_id=t.id) AS grants
         FROM organization_teams t WHERE t.organization_id=? ORDER BY t.name",
    )
    .bind(org)
    .fetch_all(&mut **tx)
    .await?;
    Ok(TeamRoster {
        revision: hash_token(&serde_json::json!([version, members]).to_string()),
        members,
        repositories,
        items,
    })
}

impl TeamRoster {
    fn validate(&self, change: &TeamChange) -> Result<Option<&OrganizationTeam>, StoreError> {
        if self.revision != change.expected_revision {
            return Err(StoreError::Conflict);
        }
        validate_name(&change.name, "team name")?;
        let users: BTreeSet<_> = change.user_ids.iter().collect();
        let grants: BTreeMap<_, _> = change
            .grants
            .iter()
            .map(|g| (&g.repository_id, &g.role))
            .collect();
        if users.len() != change.user_ids.len() || grants.len() != change.grants.len() {
            return Err(StoreError::InvalidValue(
                "duplicate team member or repository".into(),
            ));
        }
        if grants
            .values()
            .any(|role| !matches!(role.as_str(), "read" | "write"))
        {
            return Err(StoreError::InvalidValue("team grant role".into()));
        }
        let matched_users = self
            .members
            .iter()
            .filter(|m| users.contains(&m.user_id))
            .count();
        let matched_repos = self
            .repositories
            .iter()
            .filter(|r| grants.contains_key(&r.id))
            .count();
        if matched_users != users.len() || matched_repos != grants.len() {
            return Err(StoreError::NotFound);
        }
        let Some(id) = &change.team_id else {
            return Ok(None);
        };
        let team = self
            .items
            .iter()
            .find(|t| &t.id == id)
            .ok_or(StoreError::NotFound)?;
        if team.name != change.name {
            return Err(StoreError::InvalidValue("team name".into()));
        }
        // The roster orders both arrays by ID; reordering a request is not a change.
        if users.into_iter().eq(&team.user_ids)
            && grants
                .into_iter()
                .eq(team.grants.iter().map(|g| (&g.repository_id, &g.role)))
        {
            return Err(StoreError::Conflict);
        }
        Ok(Some(team))
    }
}

impl Store {
    pub async fn organization_teams(
        &self,
        session: &str,
        org: &str,
    ) -> Result<TeamRoster, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        roster(&mut tx, org).await
    }

    pub async fn save_organization_team(
        &self,
        session: &str,
        org: &str,
        change: &TeamChange,
    ) -> Result<TeamRoster, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let current = roster(&mut tx, org).await?;
        let previous = current.validate(change)?;
        let id: String = if let Some(team) = previous {
            // Preserve unchanged assignments: removal permanently retires signatures.
            sqlx::query("DELETE FROM team_members WHERE team_id=? AND user_id NOT IN (SELECT value FROM json_each(?))")
                .bind(&team.id)
                .bind(Json(&change.user_ids))
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM team_grants WHERE team_id=? AND repository_id NOT IN (SELECT value->>'$.repository_id' FROM json_each(?))")
                .bind(&team.id)
                .bind(Json(&change.grants))
                .execute(&mut *tx)
                .await?;
            team.id.clone()
        } else {
            sqlx::query_scalar(
                "INSERT INTO organization_teams(id,organization_id,name) VALUES(?,?,?)
                ON CONFLICT DO NOTHING RETURNING id",
            )
            .bind(uuid::Uuid::now_v7().to_string())
            .bind(org)
            .bind(&change.name)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::Conflict)?
        };
        sqlx::query("INSERT INTO team_members(team_id,user_id) SELECT ?,value FROM json_each(?) WHERE true ON CONFLICT(team_id,user_id) DO NOTHING")
            .bind(&id)
            .bind(Json(&change.user_ids))
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO team_grants(team_id,repository_id,role)
            SELECT ?,value->>'$.repository_id',value->>'$.role' FROM json_each(?) WHERE true
            ON CONFLICT(team_id,repository_id) DO UPDATE SET role=excluded.role WHERE team_grants.role<>excluded.role",
        )
        .bind(&id)
        .bind(Json(&change.grants))
        .execute(&mut *tx)
        .await?;
        let result = roster(&mut tx, org).await?;
        if result.revision == current.revision {
            return Err(StoreError::Conflict);
        }
        // Two valid 64 KiB rosters together can exceed the audit reader's JSON limit.
        let summary =
            serde_json::json!({"event":"organization.team","actor":actor,"organization_id":org});
        let mut event = summary.clone();
        event["team_id"] = id.into();
        event["name"] = serde_json::json!(change.name);
        event["previous"] = serde_json::json!(previous);
        event["user_ids"] = serde_json::json!(change.user_ids);
        event["grants"] = serde_json::json!(change.grants);
        event["revision"] = serde_json::json!(result.revision);
        sqlx::query("INSERT INTO audit_log(event,summary) VALUES(?,?)")
            .bind(Json(event))
            .bind(Json(summary))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn fixture() -> Result<(Store, std::path::PathBuf, String), StoreError> {
        let path = std::env::temp_dir().join(format!("teams-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        let session = crate::tests::trigger_admin(&store).await?;
        sqlx::raw_sql(
            "INSERT INTO organizations(id,slug,name) VALUES('o','acme','Acme'),('other','outside','Other');
             INSERT INTO users(id,username,display_name,kind) VALUES
                ('u','alice','Alice','human'),('v','bob','Bob','human'),('bot','bot','Bot','agent');
             INSERT INTO auth_accounts(user_id,password_hash,must_change_password)
                VALUES('u','unused',0),('v','unused',0),('bot','unused',0);
             INSERT INTO organization_memberships VALUES('o','u','team_only'),('o','bot','guest'),
                ('o','admin','owner'),('other','v','guest'),('other','u','guest');
             INSERT INTO repositories(id,owner,name,default_branch,visibility)
                VALUES('r','acme','code','main','private'),('s','outside','code','main','private');
             INSERT INTO organization_teams VALUES('foreign-team','other','ops');
             INSERT INTO team_members VALUES('foreign-team','u');",
        )
        .execute(store.pool())
        .await?;
        Ok((store, path, session))
    }

    fn create(revision: String) -> TeamChange {
        serde_json::from_value(json!({"expected_revision":revision,"team_id":null,
            "name":"builders","user_ids":["u"],"grants":[{"repository_id":"r","role":"read"}]}))
        .unwrap()
    }

    #[tokio::test]
    async fn revisions_cover_roles_teams_and_repository_aba() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let check = async {
            let read = || store.organization_teams(&session, "o");
            let initial = read().await?;
            assert_eq!(
                json!(initial.members),
                json!([{"user_id":"u","username":"alice"}])
            );
            assert_eq!(
                json!(initial.repositories),
                json!([{"id":"r","name":"code"}])
            );
            let reviewed = json!(store.repository_members(&session, "r").await?);
            let mut change = create(initial.revision);
            let created = store.save_organization_team(&session, "o", &change).await?;
            assert_eq!(json!(read().await?), json!(created));
            let direct = RepositoryRoleChange {
                username: "alice".into(),
                role: "write".into(),
                expected_revision: reviewed["revision"].as_str().unwrap().into(),
            };
            assert!(matches!(
                store.change_repository_role(&session, "r", &direct).await,
                Err(StoreError::Conflict)
            ));
            change.expected_revision = created.revision;
            assert!(matches!(
                store.save_organization_team(&session, "o", &change).await,
                Err(StoreError::Conflict)
            ));
            change.team_id = Some(created.items[0].id.clone());
            change.name = "renamed".into();
            assert!(matches!(
                store.save_organization_team(&session, "o", &change).await,
                Err(StoreError::InvalidValue(_))
            ));
            change.name = "builders".into();
            assert!(matches!(
                store.save_organization_team(&session, "o", &change).await,
                Err(StoreError::Conflict)
            ));
            change.grants[0].role = "write".into();
            let updated = store.save_organization_team(&session, "o", &change).await?;
            assert_eq!(updated.items[0].grants[0].role, "write");
            change.expected_revision = updated.revision;
            change.grants.clear();
            change.user_ids.clear();
            sqlx::query("UPDATE organization_memberships SET role='guest' WHERE organization_id='o' AND user_id='u'")
                .execute(store.pool()).await?;
            assert_eq!(read().await?.items[0].user_ids, ["u"]);
            assert!(matches!(
                store.save_organization_team(&session, "o", &change).await,
                Err(StoreError::Conflict)
            ));
            sqlx::raw_sql(
                "DELETE FROM organization_memberships WHERE organization_id='o' AND user_id='u';
                INSERT INTO organization_memberships VALUES('o','u','team_only');",
            )
            .execute(store.pool())
            .await?;
            let rejoined = read().await?;
            assert!(rejoined.items[0].user_ids.is_empty());
            assert_eq!(rejoined.items[0].grants[0].role, "write");
            assert_eq!(
                store.organization_teams(&session, "other").await?.items[0].user_ids,
                ["u"]
            );
            change.expected_revision = rejoined.revision;
            sqlx::raw_sql("INSERT INTO repositories(id,owner,name,default_branch,visibility)
                VALUES('tmp','acme','new','main','private'); DELETE FROM repositories WHERE id='tmp';")
                .execute(store.pool()).await?;
            assert!(matches!(
                store.save_organization_team(&session, "o", &change).await,
                Err(StoreError::Conflict)
            ));
            change.expected_revision = read().await?.revision;
            let cleared = store.save_organization_team(&session, "o", &change).await?;
            assert!(cleared.items[0].grants.is_empty() && cleared.items[0].user_ids.is_empty());
            let events: Vec<Json<serde_json::Value>> = sqlx::query_scalar(
                "SELECT event FROM audit_log WHERE event->>'$.event'='organization.team' ORDER BY id",
            ).fetch_all(store.pool()).await?;
            assert_eq!(events.len(), 3);
            assert_eq!(events[2]["actor"], "admin");
            assert_eq!(events[2]["previous"]["grants"][0]["role"], "write");
            assert_eq!(events[2]["revision"], cleared.revision);
            Ok::<_, StoreError>(())
        };
        with_request_actor("admin".into(), check).await?;
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn reject_ineligible_users_foreign_ids_and_duplicates() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let check = async {
            let initial = store.organization_teams(&session, "o").await?;
            for patch in [
                json!({"user_ids":["u","u"]}),
                json!({"user_ids":["v"]}),
                json!({"user_ids":["bot"]}),
                json!({"user_ids":["admin"]}),
                json!({"name":".."}),
                json!({"team_id":"foreign-team"}),
                json!({"grants":[{"repository_id":"s","role":"read"}]}),
                json!({"grants":[{"repository_id":"r","role":"admin"}]}),
                json!({"grants":[{"repository_id":"r","role":"write"},{"repository_id":"r","role":"read"}]}),
            ] {
                let mut change = json!({"expected_revision":initial.revision,"team_id":null,"name":"builders",
                    "user_ids":["u"],"grants":[]});
                change
                    .as_object_mut()
                    .unwrap()
                    .extend(patch.as_object().unwrap().clone());
                let change = serde_json::from_value(change).unwrap();
                assert!(
                    matches!(
                        store.save_organization_team(&session, "o", &change).await,
                        Err(StoreError::NotFound | StoreError::InvalidValue(_))
                    ),
                    "{patch}"
                );
            }
            assert_eq!(
                json!(store.organization_teams(&session, "o").await?),
                json!(initial)
            );
            Ok::<_, StoreError>(())
        };
        with_request_actor("admin".into(), check).await?;
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn large_team_replacements_remain_searchable() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let check = async {
            sqlx::raw_sql("WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<900)
                INSERT INTO users(id,username,display_name) SELECT hex(randomblob(18)),'member'||i,'Member' FROM seq;
                INSERT INTO auth_accounts(user_id,password_hash,must_change_password) SELECT id,'unused',0 FROM users WHERE username LIKE 'member%';
                INSERT INTO organization_memberships SELECT 'o',id,'team_only' FROM users WHERE username LIKE 'member%';")
                .execute(store.pool()).await?;
            let initial = store.organization_teams(&session, "o").await?;
            let mut change = create(initial.revision);
            change.user_ids = initial.members.into_iter().map(|m| m.user_id).collect();
            let saved = store.save_organization_team(&session, "o", &change).await?;
            change.team_id = Some(saved.items[0].id.clone());
            change.expected_revision = saved.revision;
            change.grants.clear();
            store.save_organization_team(&session, "o", &change).await?;
            let size: i64 =
                sqlx::query_scalar("SELECT length(event) FROM audit_log ORDER BY id DESC LIMIT 1")
                    .fetch_one(store.pool())
                    .await?;
            assert!(size > 65536);
            let page = store
                .search_audit(
                    &session,
                    AuditSearch {
                        q: Some("organization.team".into()),
                        before: None,
                    },
                )
                .await?;
            assert_eq!(page.items.len(), 2);
            assert!(!json!(page).to_string().contains("member900"));
            Ok::<_, StoreError>(())
        };
        with_request_actor("admin".into(), check).await?;
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn locked_session_revocation_and_audit_failure_are_atomic() -> Result<(), StoreError> {
        let (store, path, session) = fixture().await?;
        let member = store.issue_password_session("u", "unused").await?;
        assert!(matches!(
            with_request_actor("u".into(), store.organization_teams(&member, "o")).await,
            Err(StoreError::Forbidden)
        ));
        let check = async {
            let initial = store.organization_teams(&session, "o").await?;
            let change = create(initial.revision.clone());
            let revoked = store.issue_password_session("admin", "unused").await?;
            let mut lock = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
                .bind(hash_token(&revoked))
                .execute(&mut *lock)
                .await?;
            let pending = store.save_organization_team(&revoked, "o", &change);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            lock.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            sqlx::query("CREATE TRIGGER fail_team_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'audit failed'); END")
                .execute(store.pool()).await?;
            assert!(matches!(
                store.save_organization_team(&session, "o", &change).await,
                Err(StoreError::Database(_))
            ));
            assert_eq!(
                json!(store.organization_teams(&session, "o").await?),
                json!(initial)
            );
            Ok::<_, StoreError>(())
        };
        with_request_actor("admin".into(), check).await?;
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }
}
