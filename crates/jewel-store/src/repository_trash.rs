// SPDX-License-Identifier: GPL-3.0-or-later
//! Reversible removal of code-only repositories. The bare repository stays in place.
use super::{hash_token, job_control::Operator, schedules::audit, ReplayReader, Store, StoreError};
use serde::Serialize;
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

// Use the same set of roots for admission and for fencing late writers. All
// runs, deployments, reviews, etc. already depend on a task or a pull request.
const ASSOCIATIONS: &[&str] = &[
    "tasks",
    "pull_requests",
    "issues",
    "webhooks",
    "team_grants",
    "repository_models",
    "path_policies",
    "import_origins",
    "workflow_schedules",
    "workflow_grants",
    "push_grants",
    "merge_intents",
    "checkpoint_intents",
    "default_branch_intents",
];

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(include_str!("repository_trash.sql"))
        .execute(&mut *tx)
        .await?;
    // Identifiers come exclusively from these compile-time lists. Personal
    // grants and credentials are allowed on entry, but cannot be added in trash.
    let roots = ASSOCIATIONS
        .iter()
        .map(|table| format!("SELECT repository_id FROM {table}"))
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let mut guards = format!("CREATE VIEW IF NOT EXISTS repository_trash_blockers AS {roots};");
    for table in
        ASSOCIATIONS
            .iter()
            .copied()
            .chain(["repository_grants", "git_tokens", "agent_git_tokens"])
    {
        guards.push_str(&format!(
            "CREATE TRIGGER IF NOT EXISTS trash_insert_{table} BEFORE INSERT ON {table}
             WHEN EXISTS (SELECT 1 FROM repository_trash WHERE repository_id=NEW.repository_id)
             BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
             CREATE TRIGGER IF NOT EXISTS trash_update_{table} BEFORE UPDATE ON {table}
             WHEN EXISTS (SELECT 1 FROM repository_trash WHERE repository_id IN (OLD.repository_id,NEW.repository_id))
             BEGIN SELECT RAISE(ABORT,'repository trashed'); END;"
        ));
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(guards))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct TrashEntry {
    pub repository_id: String,
    pub owner: String,
    pub name: String,
    pub revision: String,
    #[schema(required = true)]
    pub deleted_at: Option<String>,
}

async fn authorize(
    tx: &mut Transaction<'_, Sqlite>,
    reader: &ReplayReader,
) -> Result<(), StoreError> {
    if !matches!(reader.operator(tx).await?, Operator::Admin) {
        return Err(StoreError::Forbidden);
    }
    Ok(())
}

impl TrashEntry {
    // Never return the raw generation or the session digest. A second login,
    // even by the same administrator, needs its own confirmation.
    fn pin(mut self, reader: &ReplayReader) -> Result<Self, StoreError> {
        self.revision = hash_token(&format!("{}:{}", reader.session_hash()?, self.revision));
        Ok(self)
    }
}

async fn state(
    tx: &mut Transaction<'_, Sqlite>,
    reader: &ReplayReader,
    id: &str,
) -> Result<TrashEntry, StoreError> {
    sqlx::query_as::<_, TrashEntry>("SELECT * FROM repository_trash_states WHERE repository_id=?")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)?
        .pin(reader)
}

pub(super) async fn check_idle(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    owner: &str,
    name: &str,
) -> Result<(), StoreError> {
    // Check both names and immutable IDs: a successful import retains the item
    // ID after rename; a pending install may only be visible by destination.
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM repositories WHERE owner=?2 COLLATE NOCASE
             AND name=?3 COLLATE NOCASE AND id IS NOT ?1)
         OR EXISTS(SELECT 1 FROM repository_rename_intents WHERE repository_id=?1)
         OR EXISTS(SELECT 1 FROM reserved_repository_names
             WHERE owner=?2 COLLATE NOCASE AND name=?3 COLLATE NOCASE)
         OR EXISTS(SELECT 1 FROM repository_creations WHERE id=?1 OR
             (owner=?2 COLLATE NOCASE AND name=?3 COLLATE NOCASE))
         OR EXISTS(SELECT 1 FROM import_items i WHERE (i.id=?1 OR
             (i.target_owner=?2 COLLATE NOCASE AND i.target_name=?3 COLLATE NOCASE))
             AND (i.state IN ('queued','running','succeeded') OR EXISTS(
                 SELECT 1 FROM import_installs WHERE item_id=i.id)))
         OR EXISTS(SELECT 1 FROM workflow_values WHERE scope='repository:'||?1)
         OR EXISTS(SELECT 1 FROM model_profiles WHERE scope='repository:'||?2||'/'||?3)
         OR EXISTS(SELECT 1 FROM repository_trash_blockers WHERE repository_id=?1)",
    )
    .bind(id)
    .bind(owner)
    .bind(name)
    .fetch_one(&mut **tx)
    .await?;
    if blocked {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

impl Store {
    pub async fn repository_trash(
        &self,
        reader: &ReplayReader,
    ) -> Result<Vec<TrashEntry>, StoreError> {
        let mut tx = self.pool.begin().await?;
        authorize(&mut tx, reader).await?;
        sqlx::query_as::<_, TrashEntry>(
            "SELECT * FROM repository_trash_states WHERE deleted_at IS NOT NULL
             ORDER BY deleted_at DESC,owner,name,repository_id",
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|entry| entry.pin(reader))
        .collect()
    }

    pub async fn repository_trash_state(
        &self,
        reader: &ReplayReader,
        id: &str,
    ) -> Result<TrashEntry, StoreError> {
        let mut tx = self.pool.begin().await?;
        authorize(&mut tx, reader).await?;
        state(&mut tx, reader, id).await
    }

    /// The caller holds the exclusive repository path lock and has checked HEAD.
    pub async fn change_repository_trash(
        &self,
        reader: &ReplayReader,
        pin: &TrashEntry,
        delete: bool,
        seal: impl FnOnce() -> Result<(), StoreError>,
    ) -> Result<TrashEntry, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        authorize(&mut tx, reader).await?;
        let id = &pin.repository_id;
        if pin.deleted_at.is_some() == delete || state(&mut tx, reader, id).await? != *pin {
            return Err(StoreError::Conflict);
        }
        check_idle(&mut tx, id, &pin.owner, &pin.name).await?;
        let event = if delete {
            sqlx::query("INSERT INTO repository_trash(repository_id,revision) VALUES(?,hex(randomblob(32)))")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            "repository.trashed"
        } else {
            sqlx::query("DELETE FROM repository_trash WHERE repository_id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            "repository.restored"
        };
        sqlx::query(
            "INSERT INTO repository_trash_versions VALUES(?,hex(randomblob(16)))
             ON CONFLICT(repository_id) DO UPDATE SET generation=excluded.generation",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        // Neither catalog uses a physical repository insert/delete here. Fence
        // forms issued before removal as well as those reviewed while hidden.
        sqlx::query(
            "INSERT INTO team_repository_versions SELECT id,hex(randomblob(16)) FROM organizations WHERE slug=?
             ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision",
        )
        .bind(&pin.owner)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO repository_roster_versions VALUES(?,hex(randomblob(16)))
             ON CONFLICT(repository_id) DO UPDATE SET revision=excluded.revision",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO default_branch_versions VALUES(?,hex(randomblob(16)))
             ON CONFLICT(repository_id) DO UPDATE SET version=excluded.version",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let after = state(&mut tx, reader, id).await?;
        if after.deleted_at.is_some() != delete || after.revision == pin.revision {
            return Err(StoreError::Conflict);
        }
        audit(
            &mut tx,
            json!({"event":event,"actor":reader.actor(),"repository_id":id,
                "owner":pin.owner,"name":pin.name}),
        )
        .await?;
        seal()?;
        tx.commit().await?;
        Ok(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{remove_fixture_files, with_request_actor};
    use std::path::PathBuf;

    async fn login(store: &Store) -> Result<ReplayReader, StoreError> {
        let token = store.issue_password_session("u", "unused").await?;
        with_request_actor("u".into(), async { ReplayReader::capture(Some(&token)) }).await
    }

    async fn fixture() -> Result<(PathBuf, Store, ReplayReader), StoreError> {
        let path = std::env::temp_dir().join(format!("trash-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql(
            "INSERT INTO users(id,username,display_name,is_superadmin) VALUES('u','admin','Admin',1),('m','member','Member',0);
             INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('u','unused',0);
             INSERT INTO organizations(id,name,slug) VALUES('o','Team','team');
             INSERT INTO repositories(id,owner,name,default_branch,visibility)
                 VALUES('r','team','code','trunk','private'),('s','team','other','main','private');
             INSERT INTO repository_grants VALUES('r','m','write');
             INSERT INTO repository_roster_versions VALUES('r','initial');
             INSERT INTO default_branch_versions VALUES('r','initial');
             INSERT INTO git_tokens(id,user_id,repository_id,title,token_hash,writable,expires_at)
                 VALUES('g','u','r','personal','hash',1,'2099-01-01'),('k','u','s','control','other',1,'2099-01-01');
             INSERT INTO agent_git_tokens VALUES('b','m','r','u','prefix','agent','2099-01-01');",
        )
        .execute(store.pool())
        .await?;
        let reader = login(&store).await?;
        Ok((path, store, reader))
    }

    async fn versions(store: &Store) -> Result<(String, String, String), StoreError> {
        Ok(sqlx::query_as(
            "SELECT t.revision,r.revision,b.version FROM team_repository_versions t,repository_roster_versions r
             JOIN default_branch_versions b USING(repository_id) WHERE t.organization_id='o' AND r.repository_id='r'",
        )
        .fetch_one(store.pool())
        .await?)
    }

    #[tokio::test]
    async fn atomic_revocation_restart_and_restore_fence_both_catalogs() -> Result<(), StoreError> {
        let (path, store, reader) = fixture().await?;
        let original = store.repository_trash_state(&reader, "r").await?;
        assert!(original.deleted_at.is_none());
        let before = versions(&store).await?;
        sqlx::query(
            "CREATE TRIGGER reject_audit BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event'='repository.trashed'
             BEGIN SELECT RAISE(ABORT,'audit unavailable'); END",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            store
                .change_repository_trash(&reader, &original, true, || unreachable!())
                .await,
            Err(StoreError::Database(_))
        ));
        sqlx::query("DROP TRIGGER reject_audit")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store
                .change_repository_trash(&reader, &original, true, || Err(StoreError::Forbidden))
                .await,
            Err(StoreError::Forbidden)
        ));
        assert_eq!(versions(&store).await?, before);
        assert_eq!(store.repository_trash_state(&reader, "r").await?, original);
        assert!(sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM git_tokens WHERE id='g') AND EXISTS(SELECT 1 FROM agent_git_tokens WHERE id='b')",
        ).fetch_one(store.pool()).await?);
        let removed = store
            .change_repository_trash(&reader, &original, true, || Ok(()))
            .await?;
        let hidden = versions(&store).await?;
        assert!(hidden.0 != before.0 && hidden.1 != before.1 && hidden.2 != before.2);
        store.pool.close().await;

        let store = Store::connect(&path).await?;
        assert_eq!(
            store.repository_trash(&reader).await?,
            std::slice::from_ref(&removed)
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT id FROM active_repositories")
                .fetch_all(store.pool())
                .await?,
            ["s"]
        );
        let restored = store
            .change_repository_trash(&reader, &removed, false, || Ok(()))
            .await?;
        let after = versions(&store).await?;
        assert!(after.0 != hidden.0 && after.1 != hidden.1 && after.2 != hidden.2);
        assert!(restored.deleted_at.is_none() && store.repository_trash(&reader).await?.is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT id FROM git_tokens UNION ALL SELECT id FROM agent_git_tokens",
            )
            .fetch_all(store.pool())
            .await?,
            ["k"]
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT role FROM repository_grants WHERE user_id='m' AND repository_id='r'",
            )
            .fetch_one(store.pool())
            .await?,
            "write"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT event->>'$.event' FROM audit_log WHERE event->>'$.actor'='u'
             AND event->>'$.repository_id'='r' ORDER BY id",
            )
            .fetch_all(store.pool())
            .await?,
            ["repository.trashed", "repository.restored"]
        );
        assert!(matches!(
            store
                .change_repository_trash(&reader, &original, true, || Ok(()))
                .await,
            Err(StoreError::Conflict)
        ));
        store
            .change_repository_trash(&reader, &restored, true, || Ok(()))
            .await?;
        assert!(matches!(
            store
                .change_repository_trash(&reader, &removed, false, || Ok(()))
                .await,
            Err(StoreError::Conflict)
        ));
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn checks_original_session_exact_address_and_default_branch_aba() -> Result<(), StoreError>
    {
        let (path, store, reader) = fixture().await?;
        let original = store.repository_trash_state(&reader, "r").await?;
        let second = login(&store).await?;
        assert!(matches!(
            store
                .change_repository_trash(&second, &original, true, || Ok(()))
                .await,
            Err(StoreError::Conflict)
        ));
        let mut wrong = original.clone();
        wrong.name = "CODE".into();
        assert!(matches!(
            store
                .change_repository_trash(&reader, &wrong, true, || Ok(()))
                .await,
            Err(StoreError::Conflict)
        ));
        sqlx::raw_sql(
            "UPDATE repositories SET default_branch='main' WHERE id='r';
                       UPDATE repositories SET default_branch='trunk' WHERE id='r';",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            store
                .change_repository_trash(&reader, &original, true, || Ok(()))
                .await,
            Err(StoreError::Conflict)
        ));
        let current = store.repository_trash_state(&reader, "r").await?;
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(reader.session_hash()?)
            .execute(store.pool())
            .await?;
        for denied in [&reader, &ReplayReader::capture(None)?] {
            assert!(matches!(
                store.repository_trash(denied).await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store.repository_trash_state(denied, "r").await,
                Err(StoreError::Forbidden)
            ));
            assert!(matches!(
                store
                    .change_repository_trash(denied, &current, true, || Ok(()))
                    .await,
                Err(StoreError::Forbidden)
            ));
        }
        assert!(store.repository_trash(&second).await?.is_empty());
        sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='u'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            store.repository_trash(&second).await,
            Err(StoreError::Forbidden)
        ));
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn blocks_legacy_collisions_inflight_work_and_late_writes() -> Result<(), StoreError> {
        let (path, store, reader) = fixture().await?;
        let pin = store.repository_trash_state(&reader, "r").await?;
        sqlx::query(
            "INSERT INTO import_jobs(id,user_id,provider,state) VALUES('j','u','github','running')",
        )
        .execute(store.pool())
        .await?;
        for (insert, remove) in [
            ("INSERT INTO repositories(id,owner,name,default_branch,visibility) VALUES('x','TEAM','Code','main','private')", "DELETE FROM repositories WHERE id='x'"),
            ("INSERT INTO repository_creations VALUES('x','TEAM','CODE','main','private','nonce')", "DELETE FROM repository_creations"),
            ("INSERT INTO import_items VALUES('r','j','src','team','old','succeeded',NULL)", "DELETE FROM import_items"),
            ("INSERT INTO import_items VALUES('i','j','src','TEAM','CODE','running',NULL)", "DELETE FROM import_items"),
            ("INSERT INTO repository_rename_intents VALUES('r','team','code','new','n','u','hash',0)", "DELETE FROM repository_rename_intents"),
            ("INSERT INTO default_branch_intents VALUES('r','n','team','code','trunk','main','a','b','v','u',0)", "DELETE FROM default_branch_intents"),
            ("INSERT INTO workflow_values VALUES('repository:r','variable','VAR','v',CURRENT_TIMESTAMP,X'00',X'00')", "DELETE FROM workflow_values"),
            ("INSERT INTO webhooks(id,repository_id,host,sealed,events,paused) VALUES('h','r','host',X'00','[]',1)", "DELETE FROM webhooks"),
        ] {
            sqlx::query(insert).execute(store.pool()).await?;
            assert!(matches!(store.change_repository_trash(&reader, &pin, true, || Ok(())).await, Err(StoreError::Conflict)), "{insert}");
            sqlx::query(remove).execute(store.pool()).await?;
        }
        store
            .change_repository_trash(&reader, &pin, true, || Ok(()))
            .await?;
        for sql in [
            "UPDATE repositories SET name='renamed' WHERE id='r'",
            "UPDATE repositories SET default_branch='main' WHERE id='r'",
            "UPDATE repository_grants SET role='admin' WHERE repository_id='r'",
            "UPDATE git_tokens SET repository_id='r' WHERE id='k'",
            "INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework) VALUES('t','r','late','','single','human_required',0)",
            "INSERT INTO workflow_values VALUES('repository:r','variable','VAR','v',CURRENT_TIMESTAMP,X'00',X'00')",
            "INSERT INTO model_profiles(id,name,base_url,model,protocol,scope,harness,adaptation_status) VALUES('m','own','url','m','openai_compatible','repository:team/code','h','ok')",
        ] {
            assert!(matches!(sqlx::query(sql).execute(store.pool()).await, Err(sqlx::Error::Database(e)) if e.message()=="repository trashed"), "{sql}");
        }
        assert!(matches!(
            store
                .create_repository("x", "TEAM", "CODE", "main", "private")
                .await,
            Err(StoreError::Conflict)
        ));
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }
}
