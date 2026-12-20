// SPDX-License-Identifier: GPL-3.0-or-later
//! Repository-scoped code grants and visibility share one revision.
use super::*;
use jewel_core::policy::RepositoryAccess as Access;
use sqlx::{Sqlite, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS repository_grants(
        repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        role TEXT NOT NULL CHECK(role IN ('read','write','admin')),
        PRIMARY KEY(repository_id,user_id));
        CREATE TABLE IF NOT EXISTS repository_roster_versions(
        repository_id TEXT PRIMARY KEY REFERENCES repositories(id) ON DELETE CASCADE,
        revision TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS repository_visibility_changed
        AFTER UPDATE OF visibility ON repositories WHEN NEW.visibility <> OLD.visibility BEGIN
            INSERT INTO repository_roster_versions VALUES(NEW.id,hex(randomblob(16)))
            ON CONFLICT(repository_id) DO UPDATE SET revision=excluded.revision;
        END;
        CREATE VIEW IF NOT EXISTS repository_code_access AS
        SELECT r.*,g.role AS direct_role FROM repository_git_access r
        LEFT JOIN repository_grants g ON g.repository_id=r.id AND g.user_id=r.user_id;
        CREATE VIEW IF NOT EXISTS repository_team_access AS
        SELECT r.*, (SELECT max(g.role) FROM team_members tm
            JOIN organization_teams t ON t.id=tm.team_id
            JOIN organizations o ON o.id=t.organization_id AND o.slug=r.owner
            JOIN organization_memberships m ON m.organization_id=o.id AND m.user_id=tm.user_id
            JOIN team_grants g ON g.team_id=t.id AND g.repository_id=r.id
            WHERE tm.user_id=r.user_id AND g.role IN ('read','write')) AS team_role
        FROM repository_code_access r;",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
struct Collaborator {
    username: String,
    role: String,
    #[serde(skip)]
    #[sqlx(flatten)]
    roles: git_access::CodeRoles,
    #[sqlx(skip)]
    inherited: Access,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RepositoryRoster {
    revision: String,
    visibility: String,
    can_assign_admin: bool,
    items: Vec<Collaborator>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryRoleChange {
    pub username: String,
    pub expected_revision: String,
    #[schema(value_type = Access)]
    pub role: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VisibilityChange {
    #[schema(pattern = "^(private|internal|public)$")]
    pub visibility: String,
    pub expected_revision: String,
}

pub(super) fn validate_visibility(visibility: &str) -> Result<(), StoreError> {
    match visibility {
        "private" | "internal" | "public" => Ok(()),
        _ => Err(StoreError::InvalidValue("visibility".into())),
    }
}

#[derive(sqlx::FromRow)]
struct Manager {
    actor: String,
    visibility: String,
    project_access: bool,
    direct_role: Option<String>,
    revision: String,
}

async fn manager(
    tx: &mut Transaction<'_, Sqlite>,
    session: &str,
    repo: &str,
) -> Result<Manager, StoreError> {
    // Include organization changes (even remove/re-add) and visibility in the
    // precondition, since either can change the result of removing a grant.
    let manager = sqlx::query_as::<_, Manager>(
        "SELECT r.user_id AS actor,r.visibility,r.project_access,r.direct_role,
         json_array('teams-v1',r.id,r.owner,r.name,r.visibility,o.id,v.revision,d.revision) AS revision
         FROM repository_code_access r JOIN auth_sessions s ON s.user_id=r.user_id
         JOIN auth_accounts a ON a.user_id=r.user_id
         LEFT JOIN organizations o ON o.slug=r.owner
         LEFT JOIN organization_roster_versions v ON v.organization_id=o.id
         LEFT JOIN repository_roster_versions d ON d.repository_id=r.id
         WHERE r.id=? AND r.user_id=? AND s.token_hash=? AND s.expires_at>CURRENT_TIMESTAMP
         AND NOT a.must_change_password",
    )
    .bind(repo)
    .bind(audit_actor())
    .bind(hash_token(session))
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::Forbidden)?;
    if !manager.project_access && Access::direct(manager.direct_role.as_deref()) != Access::Admin {
        return Err(StoreError::Forbidden);
    }
    Ok(manager)
}

async fn roster(
    tx: &mut Transaction<'_, Sqlite>,
    session: &str,
    repo: &str,
) -> Result<RepositoryRoster, StoreError> {
    let manager = manager(tx, session, repo).await?;
    let mut items = sqlx::query_as::<_, Collaborator>(
        "SELECT u.username,r.direct_role AS role,r.git_role,r.visibility,r.team_role,r.direct_role FROM repository_team_access r
         JOIN users u ON u.id=r.user_id WHERE r.id=? AND r.direct_role IS NOT NULL ORDER BY u.username",
    ).bind(repo).fetch_all(&mut **tx).await?;
    for item in &mut items {
        item.inherited = item.roles.inherited();
    }
    Ok(RepositoryRoster {
        revision: hash_token(&manager.revision),
        visibility: manager.visibility,
        can_assign_admin: manager.project_access,
        items,
    })
}

impl Store {
    pub async fn change_repository_visibility(
        &self,
        session: &str,
        repo: &str,
        change: &VisibilityChange,
    ) -> Result<RepositoryRoster, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = manager(&mut tx, session, repo).await?;
        // Delegating ordinary grants does not authorize disclosure to the whole instance.
        if !current.project_access {
            return Err(StoreError::Forbidden);
        }
        validate_visibility(&change.visibility)?;
        if change.expected_revision != hash_token(&current.revision)
            || change.visibility == current.visibility
        {
            return Err(StoreError::Conflict);
        }
        sqlx::query("UPDATE repositories SET visibility=? WHERE id=?")
            .bind(&change.visibility)
            .bind(repo)
            .execute(&mut *tx)
            .await?;
        let result = roster(&mut tx, session, repo).await?;
        if result.revision == change.expected_revision || result.visibility != change.visibility {
            return Err(StoreError::Conflict);
        }
        schedules::audit(&mut tx, serde_json::json!({"event":"repository.visibility", "actor":current.actor,
            "repository_id":repo,"previous":current.visibility,"visibility":result.visibility,"revision":result.revision})).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub async fn repository_members(
        &self,
        session: &str,
        repo: &str,
    ) -> Result<RepositoryRoster, StoreError> {
        let mut tx = self.pool.begin().await?;
        roster(&mut tx, session, repo).await
    }

    pub async fn change_repository_role(
        &self,
        session: &str,
        repo: &str,
        change: &RepositoryRoleChange,
    ) -> Result<RepositoryRoster, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let manager = manager(&mut tx, session, repo).await?;
        let next = Access::direct(Some(&change.role));
        if next.as_str() != change.role {
            return Err(StoreError::InvalidValue("repository role".into()));
        }
        if hash_token(&manager.revision) != change.expected_revision {
            return Err(StoreError::Conflict);
        }
        let (user, previous): (String, Option<String>) = sqlx::query_as(
            "SELECT r.user_id,r.direct_role FROM repository_code_access r
             JOIN users u ON u.id=r.user_id JOIN auth_accounts a ON a.user_id=u.id
             WHERE r.id=? AND u.username=? AND NOT r.project_access",
        )
        .bind(repo)
        .bind(&change.username)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        let previous = Access::direct(previous.as_deref());
        if user == manager.actor
            || !Access::direct(manager.direct_role.as_deref()).can_change(
                manager.project_access,
                previous,
                next,
            )
        {
            return Err(StoreError::Forbidden);
        }
        if next == previous {
            return Err(StoreError::Conflict);
        }
        if next == Access::None {
            sqlx::query("DELETE FROM repository_grants WHERE repository_id=? AND user_id=?")
                .bind(repo)
                .bind(&user)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO repository_grants(repository_id,user_id,role) VALUES(?,?,?)
                ON CONFLICT(repository_id,user_id) DO UPDATE SET role=excluded.role",
            )
            .bind(repo)
            .bind(&user)
            .bind(next.as_str())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO repository_roster_versions VALUES(?,hex(randomblob(16)))
            ON CONFLICT(repository_id) DO UPDATE SET revision=excluded.revision",
        )
        .bind(repo)
        .execute(&mut *tx)
        .await?;
        let result = roster(&mut tx, session, repo).await?;
        schedules::audit(&mut tx, serde_json::json!({"event":"repository.role", "actor":manager.actor,
            "repository_id":repo,"user_id":user,"previous":previous,"role":next,"revision":result.revision})).await?;
        tx.commit().await?;
        Ok(result)
    }
}
