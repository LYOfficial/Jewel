// SPDX-License-Identifier: GPL-3.0-or-later
use super::{human_session, RepositoryRecord, SqlitePool, Store, StoreError};
use jewel_core::policy::RepositoryAccess;
use serde::Serialize;

pub(super) async fn migrate_keys(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS git_keys (
        id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id),
        title TEXT NOT NULL, fingerprint TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn migrate_access(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // Filter on user_id in both callers. A repository role grants code access
    // independently of personal Run ownership.
    sqlx::raw_sql(
        "DROP VIEW IF EXISTS repository_git_access;
        CREATE VIEW repository_git_access AS
        SELECT u.id AS user_id, r.*, CASE
        WHEN u.is_superadmin OR (o.id IS NULL AND u.username=r.owner) THEN 'owner'
        WHEN m.role IS NOT NULL THEN m.role WHEN r.visibility IN ('public','internal') THEN 'guest'
        ELSE 'none' END AS git_role,
        (u.is_superadmin OR (o.id IS NULL AND u.username=r.owner)) AS project_access
        FROM active_repositories r JOIN users u ON u.kind='human'
        LEFT JOIN organizations o ON o.slug=r.owner
        LEFT JOIN organization_memberships m ON m.organization_id=o.id AND m.user_id=u.id",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct GitKey {
    id: String,
    title: String,
    fingerprint: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
pub(super) struct CodeRoles {
    git_role: String,
    visibility: String,
    team_role: Option<String>,
    direct_role: Option<String>,
}

impl CodeRoles {
    pub(super) fn inherited(&self) -> RepositoryAccess {
        // A team-only membership must not mask baseline signed-in visibility.
        let org = match (self.git_role.as_str(), self.visibility.as_str()) {
            ("team_only", "public" | "internal") => RepositoryAccess::Read,
            _ => RepositoryAccess::inherited(&self.git_role),
        };
        org.max(RepositoryAccess::direct(self.team_role.as_deref()))
    }

    fn effective(&self) -> RepositoryAccess {
        self.inherited()
            .max(RepositoryAccess::direct(self.direct_role.as_deref()))
    }
}

#[derive(sqlx::FromRow)]
struct AccessRow {
    #[sqlx(flatten)]
    repository: RepositoryRecord,
    #[sqlx(flatten)]
    roles: CodeRoles,
    project_access: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct VisibleRepository {
    #[serde(flatten)]
    repository: RepositoryRecord,
    can_push: bool,
    can_manage_members: bool,
    project_access: bool,
}

impl Store {
    pub async fn personal_namespace(&self, user: &str, owner: &str) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users u WHERE u.id=? AND u.username=?
            AND u.kind='human' AND NOT EXISTS(SELECT 1 FROM organizations o WHERE o.slug=u.username))")
            .bind(user).bind(owner).fetch_one(&self.pool).await?)
    }

    pub async fn project_access(
        &self,
        user: &str,
        owner: &str,
        name: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM repository_git_access
            WHERE user_id=? AND owner=? AND name=? AND project_access)",
        )
        .bind(user)
        .bind(owner)
        .bind(name)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn git_keys(&self, session: &str) -> Result<Vec<GitKey>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let user = human_session(&mut tx, session, false).await?;
        Ok(sqlx::query_as("SELECT id,title,fingerprint,created_at FROM git_keys WHERE user_id=? ORDER BY rowid DESC")
            .bind(user).fetch_all(&mut *tx).await?)
    }

    pub async fn add_git_key(
        &self,
        session: &str,
        title: &str,
        fingerprint: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user = human_session(&mut tx, session, false).await?;
        let result = sqlx::query(
            "INSERT OR IGNORE INTO git_keys(id,user_id,title,fingerprint)
            SELECT ?,?,?,? WHERE (SELECT count(*) FROM git_keys WHERE user_id=?) < 32",
        )
        .bind(uuid::Uuid::now_v7().to_string())
        .bind(&user)
        .bind(title)
        .bind(fingerprint)
        .bind(&user)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','git.key.add','actor',?,'fingerprint',?))")
            .bind(user).bind(fingerprint).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn remove_git_key(&self, session: &str, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user = human_session(&mut tx, session, false).await?;
        let fp: String = sqlx::query_scalar(
            "DELETE FROM git_keys WHERE user_id=? AND id=? RETURNING fingerprint",
        )
        .bind(&user)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        sqlx::query("INSERT INTO audit_log(event) VALUES(json_object('kind','git.key.remove','actor',?,'fingerprint',?))")
            .bind(user).bind(fp).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn git_key_registration(
        &self,
        fp: &str,
    ) -> Result<Option<(String, String)>, StoreError> {
        Ok(sqlx::query_as("SELECT k.user_id,k.id FROM git_keys k JOIN auth_accounts a ON a.user_id=k.user_id JOIN users u ON u.id=k.user_id
            WHERE k.fingerprint=? AND a.must_change_password=0 AND u.kind='human'").bind(fp).fetch_optional(&self.pool).await?)
    }

    pub(super) async fn repositories_for(
        db: &mut sqlx::SqliteConnection,
        user: Option<&str>,
    ) -> Result<Vec<VisibleRepository>, StoreError> {
        let Some(user) = user else {
            // Static API automation has no user row.
            return Ok(Self::repositories_in(db)
                .await?
                .into_iter()
                .map(|repository| VisibleRepository {
                    repository,
                    can_push: true,
                    can_manage_members: false,
                    project_access: true,
                })
                .collect());
        };
        let rows = sqlx::query_as::<_, AccessRow>(
            "SELECT * FROM repository_team_access WHERE user_id=? AND (git_role <> 'none' OR direct_role IS NOT NULL) ORDER BY created_at DESC, id DESC"
        )
        .bind(user)
        .fetch_all(db)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let access = row.roles.effective();
                (access >= RepositoryAccess::Read).then_some(VisibleRepository {
                    repository: row.repository,
                    can_push: access >= RepositoryAccess::Write,
                    can_manage_members: row.project_access || access == RepositoryAccess::Admin,
                    project_access: row.project_access,
                })
            })
            .collect())
    }

    pub async fn git_access(
        &self,
        user: &str,
        owner: &str,
        name: &str,
        write: bool,
    ) -> Result<bool, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::git_access_in(&mut conn, user, owner, name, write).await
    }

    pub(super) async fn git_access_in(
        conn: &mut sqlx::SqliteConnection,
        user: &str,
        owner: &str,
        name: &str,
        write: bool,
    ) -> Result<bool, StoreError> {
        let resolved = sqlx::query_as::<_, CodeRoles>(
            "SELECT git_role,visibility,team_role,direct_role FROM repository_team_access WHERE user_id=? AND owner=? AND name=?",
        )
        .bind(user)
        .bind(owner)
        .bind(name)
        .fetch_optional(conn)
        .await?;
        let required = if write {
            RepositoryAccess::Write
        } else {
            RepositoryAccess::Read
        };
        Ok(resolved.is_some_and(|roles| roles.effective() >= required))
    }
}

impl super::DashboardRead {
    pub async fn repositories(&mut self) -> Result<Vec<VisibleRepository>, StoreError> {
        Store::repositories_for(&mut self.tx, self.user.as_deref()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn team_access_unions_grants_without_crossing_namespaces() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-teams-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name) VALUES('u','alice','Alice');
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('u','unused',0);
            INSERT INTO organizations(id,slug,name) VALUES('o','acme','Acme'),('b','beta','Beta');
            INSERT INTO organization_memberships VALUES('o','u','team_only'),('b','u','team_only');
            INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES
                ('1','acme','site','main','private'),('2','acme','docs','main','internal'),
                ('3','acme','api','main','public'),('4','acme','db','main','private');
            INSERT INTO organization_teams(id,organization_id,name) VALUES ('r','o','readers'),('w','o','writers');
            INSERT INTO team_members(team_id,user_id) VALUES ('r','u'),('w','u');
            INSERT INTO team_grants(team_id,repository_id,role) VALUES ('r','1','read'),('w','1','write');
            INSERT INTO repository_grants VALUES('1','u','read');")
            .execute(&store.pool).await?;
        let repos = Store::repositories_for(&mut *store.pool.acquire().await?, Some("u")).await?;
        assert_eq!(repos.len(), 3);
        for repo in repos {
            assert!(!repo.can_manage_members && !repo.project_access);
            assert_eq!(repo.can_push, repo.repository.id == "1");
        }
        assert!(store.git_access("u", "acme", "site", true).await?);
        assert!(!store.git_access("u", "acme", "db", false).await?);
        sqlx::raw_sql("DELETE FROM repository_grants; DELETE FROM team_members WHERE team_id='w';")
            .execute(&store.pool)
            .await?;
        assert!(store.git_access("u", "acme", "site", false).await?);
        assert!(!store.git_access("u", "acme", "site", true).await?);
        // A restored or reassigned repository must not inherit its old owner's teams.
        sqlx::query("UPDATE repositories SET owner='beta' WHERE id='1'")
            .execute(&store.pool)
            .await?;
        assert!(!store.git_access("u", "beta", "site", false).await?);
        store.pool.close().await;
        crate::remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn git_access_respects_org_roles_visibility_and_account_kind() {
        let path = std::env::temp_dir().join(format!("jewel-git-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        sqlx::query("INSERT INTO users(id,username,display_name,kind) VALUES ('a','alice','Alice','human'),('b','bot','Bot','agent')").execute(&store.pool).await.unwrap();
        store
            .create_repository("1", "alice", "site", "main", "private")
            .await
            .unwrap();
        store
            .create_repository("2", "team", "site", "main", "private")
            .await
            .unwrap();
        store
            .create_repository("3", "team", "docs", "main", "public")
            .await
            .unwrap();
        sqlx::query("INSERT INTO organizations(id,slug,name) VALUES ('org','team','Team')")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.git_access("a", "alice", "site", true).await.unwrap());
        assert!(!store.git_access("a", "team", "site", false).await.unwrap());
        assert!(store.git_access("a", "team", "docs", false).await.unwrap());
        assert!(!store.git_access("a", "team", "docs", true).await.unwrap());
        sqlx::query("INSERT INTO organization_memberships VALUES ('org','a','reporter'),('org','b','owner')").execute(&store.pool).await.unwrap();
        assert!(store.git_access("a", "team", "site", false).await.unwrap());
        assert!(!store.git_access("a", "team", "site", true).await.unwrap());
        assert!(!store.git_access("b", "team", "site", true).await.unwrap());
        sqlx::query("UPDATE organization_memberships SET role='developer' WHERE user_id='a'")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.git_access("a", "team", "site", true).await.unwrap());
        assert!(
            Store::repositories_for(&mut store.pool.acquire().await.unwrap(), Some("b"))
                .await
                .unwrap()
                .is_empty()
        );
        for (name, read, write) in [
            ("team_only", false, false),
            ("guest", true, false),
            ("read", true, false),
            ("reporter", true, false),
            ("developer", true, true),
            ("write", true, true),
            ("maintainer", true, true),
            ("admin", true, true),
            ("owner", true, true),
            ("invalid", false, false),
        ] {
            sqlx::query("UPDATE organization_memberships SET role=? WHERE user_id='a'")
                .bind(name)
                .execute(&store.pool)
                .await
                .unwrap();
            let repos =
                Store::repositories_for(&mut store.pool.acquire().await.unwrap(), Some("a"))
                    .await
                    .unwrap();
            let team = repos.iter().find(|r| r.repository.id == "2");
            assert_eq!(team.is_some(), read);
            assert_eq!(team.is_some_and(|r| r.can_push), write);
            assert!(!team.is_some_and(|r| r.project_access));
            assert_eq!(
                store.git_access("a", "team", "site", false).await.unwrap(),
                read
            );
            assert_eq!(
                store.git_access("a", "team", "site", true).await.unwrap(),
                write
            );
        }
        store.pool.close().await;
        crate::remove_fixture_files(path);
    }
}
