// SPDX-License-Identifier: GPL-3.0-or-later
//! SQLite decides which address owns the bare repository after an interrupted move.
use super::{
    default_branch, job_control::Operator, schedules::audit, validate_name, ReplayReader,
    RepositoryRecord, Store, StoreError,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(include_str!("repository_rename.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameRequest {
    pub repository_id: String,
    #[schema(min_length = 1, max_length = 100)]
    pub new_name: String,
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct Intent {
    pub repository_id: String,
    pub owner: String,
    pub previous: String,
    pub target: String,
    pub default_branch: String,
    pub nonce: String,
    pub committed: bool,
    actor: String,
    session_hash: String,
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

// Legacy repositories have a case-sensitive UNIQUE constraint. Require exactly
// one record across both paths, but match the pinned path and ID byte-for-byte.
async fn check_paths(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    owner: &str,
    current: &str,
    other: &str,
) -> Result<(), StoreError> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id,owner,name FROM repositories WHERE owner=?1 COLLATE NOCASE
         AND name COLLATE NOCASE IN (?2,?3) LIMIT 2",
    )
    .bind(owner)
    .bind(current)
    .bind(other)
    .fetch_all(&mut **tx)
    .await?;
    if !matches!(rows.as_slice(), [(key, o, n)] if key == id && o == owner && n == current) {
        return Err(StoreError::Conflict);
    }
    let occupied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM repository_creations WHERE owner=?1 COLLATE NOCASE
             AND name COLLATE NOCASE IN (?2,?3))
         OR EXISTS(SELECT 1 FROM import_installs p JOIN import_items i ON i.id=p.item_id
             WHERE i.target_owner=?1 COLLATE NOCASE AND i.target_name COLLATE NOCASE IN (?2,?3))",
    )
    .bind(owner)
    .bind(current)
    .bind(other)
    .fetch_one(&mut **tx)
    .await?;
    if occupied {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

async fn pending(tx: &mut Transaction<'_, Sqlite>, id: &str) -> Result<Option<Intent>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT i.*,r.default_branch FROM repository_rename_intents i
            JOIN repositories r ON r.id=i.repository_id WHERE i.repository_id=?",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

impl Store {
    pub async fn begin_repository_rename(
        &self,
        reader: &ReplayReader,
        owner: &str,
        name: &str,
        request: &RenameRequest,
    ) -> Result<Intent, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        authorize(&mut tx, reader).await?;
        let id = &request.repository_id;
        let target = &request.new_name;
        validate_name(owner, "owner")?;
        validate_name(name, "repository name")?;
        if name.eq_ignore_ascii_case(target)
            || jewel_core::validate_import_repository_name(target).is_err()
        {
            return Err(StoreError::InvalidValue("new repository name".into()));
        }
        check_paths(&mut tx, id, owner, name, target).await?;
        default_branch::available(&mut tx, id).await?;
        default_branch::idle(&mut tx, id).await?;
        sqlx::query(
            "INSERT INTO repository_rename_intents
             (repository_id,owner,previous,target,nonce,actor,session_hash)
             SELECT ?1,?2,?3,?4,lower(hex(randomblob(32))),?5,?6 WHERE NOT EXISTS(
                 SELECT 1 FROM reserved_repository_names WHERE owner=?2 COLLATE NOCASE
                 AND name COLLATE NOCASE IN (?3,?4))
             ON CONFLICT DO NOTHING RETURNING repository_id",
        )
        .bind(id)
        .bind(owner)
        .bind(name)
        .bind(target)
        .bind(reader.actor())
        .bind(reader.session_hash()?)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        let intent = pending(&mut tx, id).await?.ok_or(StoreError::Conflict)?;
        tx.commit().await?;
        Ok(intent)
    }

    pub async fn publish_repository_rename(
        &self,
        reader: &ReplayReader,
        intent: &Intent,
        install: impl FnOnce() -> Result<(), StoreError>,
    ) -> Result<RepositoryRecord, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        authorize(&mut tx, reader).await?;
        if reader.actor() != intent.actor || reader.session_hash()? != intent.session_hash {
            return Err(StoreError::Forbidden);
        }
        let id = &intent.repository_id;
        if intent.committed || pending(&mut tx, id).await?.as_ref() != Some(intent) {
            return Err(StoreError::Conflict);
        }
        check_paths(&mut tx, id, &intent.owner, &intent.previous, &intent.target).await?;
        default_branch::idle(&mut tx, id).await?;
        // Model eligibility uses a literal path rather than the immutable ID.
        // An administrator may have preconfigured the destination separately.
        let scope = |name: &str| format!("repository:{}/{name}", intent.owner);
        let target = scope(&intent.target);
        if sqlx::query("SELECT 1 FROM model_profiles WHERE scope=? LIMIT 1")
            .bind(&target)
            .fetch_optional(&mut *tx)
            .await?
            .is_some()
        {
            return Err(StoreError::Conflict);
        }
        sqlx::query("UPDATE model_profiles SET scope=? WHERE scope=?")
            .bind(&target)
            .bind(scope(&intent.previous))
            .execute(&mut *tx)
            .await?;
        let row = sqlx::query_as("UPDATE repositories SET name=? WHERE id=? RETURNING *")
            .bind(&intent.target)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::Conflict)?;
        sqlx::query("INSERT INTO retired_repository_names(owner,name) VALUES(?,?)")
            .bind(&intent.owner)
            .bind(&intent.previous)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE repository_rename_intents SET committed=1 WHERE repository_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        audit(
            &mut tx,
            json!({"event":"repository.renamed", "actor":intent.actor, "repository_id":id,
                "owner":intent.owner, "previous":intent.previous, "target":intent.target}),
        )
        .await?;
        install()?;
        tx.commit().await?;
        Ok(row)
    }

    pub async fn pending_repository_renames(&self) -> Result<Vec<String>, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT repository_id FROM repository_rename_intents")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// Wait for any outstanding COMMIT before choosing the direction of recovery.
    pub async fn resolve_repository_rename(
        &self,
        id: &str,
        resolve: impl FnOnce(&Intent) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(intent) = pending(&mut tx, id).await? else {
            return Ok(());
        };
        let (current, other) = if intent.committed {
            (&intent.target, &intent.previous)
        } else {
            (&intent.previous, &intent.target)
        };
        check_paths(&mut tx, id, &intent.owner, current, other).await?;
        resolve(&intent)?;
        sqlx::query("DELETE FROM repository_rename_intents WHERE repository_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{remove_fixture_files, with_request_actor};

    async fn login(store: &Store) -> Result<ReplayReader, StoreError> {
        let token = store.issue_password_session("u", "unused").await?;
        with_request_actor("u".into(), async { ReplayReader::capture(Some(&token)) }).await
    }

    async fn fixture(path: &std::path::Path) -> Result<(Store, ReplayReader), StoreError> {
        let store = Store::connect(path).await?;
        sqlx::raw_sql(
            "INSERT INTO users(id,username,display_name,is_superadmin) VALUES('u','admin','Admin',1);
             INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('u','unused',0);
             INSERT INTO repositories(id,owner,name,default_branch,visibility)
                 VALUES('r','team','old','trunk','private'),('s','team','other','main','private');
             INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                 VALUES('task','r','history','','single','human_required',0);",
        )
        .execute(store.pool())
        .await?;
        let reader = login(&store).await?;
        Ok((store, reader))
    }

    fn request(id: &str, target: &str) -> RenameRequest {
        RenameRequest {
            repository_id: id.into(),
            new_name: target.into(),
        }
    }

    #[tokio::test]
    async fn restart_keeps_commit_decision_and_rejects_stale_intents() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("rename-{}.db", uuid::Uuid::now_v7()));
        let (store, reader) = fixture(&path).await?;
        let change = request("r", "new");
        let first = store
            .begin_repository_rename(&reader, "team", "old", &change)
            .await?;
        // Fail only at COMMIT, after the filesystem callback has succeeded.
        sqlx::raw_sql(
            "CREATE TABLE fail_commit(id TEXT REFERENCES repositories(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER interrupt_rename AFTER UPDATE OF name ON repositories BEGIN
             INSERT INTO fail_commit VALUES('missing'); END;",
        )
        .execute(store.pool())
        .await?;
        let mut moved = false;
        assert!(matches!(
            store
                .publish_repository_rename(&reader, &first, || {
                    moved = true;
                    Ok(())
                })
                .await,
            Err(StoreError::Database(_))
        ));
        assert!(moved);
        store.pool.close().await;

        let store = Store::connect(&path).await?;
        assert_eq!(store.repository("r").await?.name, "old");
        sqlx::raw_sql(
            "DROP TRIGGER interrupt_rename; DROP TABLE fail_commit;
             UPDATE repository_rename_intents SET committed=1;",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            store
                .resolve_repository_rename("r", |_| unreachable!())
                .await,
            Err(StoreError::Conflict)
        ));
        sqlx::query("UPDATE repository_rename_intents SET committed=0")
            .execute(store.pool())
            .await?;
        assert!(store
            .resolve_repository_rename("r", |_| Err(StoreError::Conflict))
            .await
            .is_err());
        assert_eq!(store.pending_repository_renames().await?, ["r"]);
        store
            .resolve_repository_rename("r", |i| {
                assert!(!i.committed && i.nonce == first.nonce);
                moved = false;
                Ok(())
            })
            .await?;
        assert!(!moved);
        let next = store
            .begin_repository_rename(&reader, "team", "old", &change)
            .await?;
        assert!(matches!(
            store
                .publish_repository_rename(&reader, &first, || unreachable!())
                .await,
            Err(StoreError::Conflict)
        ));
        let mut expected = store.repository("r").await?;
        expected.name = "new".into();
        assert_eq!(
            store
                .publish_repository_rename(&reader, &next, || Ok(()))
                .await?,
            expected
        );
        store.pool.close().await;

        let store = Store::connect(&path).await?;
        assert_eq!(store.task("task").await?.repository_name, "new");
        store
            .resolve_repository_rename("r", |i| {
                assert!(i.committed && i.nonce == next.nonce);
                Ok(())
            })
            .await?;
        store
            .resolve_repository_rename("r", |_| unreachable!())
            .await?;
        assert!(store.pending_repository_renames().await?.is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE event->>'$.event'='repository.renamed'
                 AND event->>'$.actor'='u' AND event->>'$.repository_id'='r'
                 AND event->>'$.previous'='old' AND event->>'$.target'='new'",
            )
            .fetch_one(store.pool())
            .await?,
            1
        );
        assert!(matches!(
            store
                .begin_repository_rename(&reader, "team", "new", &request("r", "OLD"))
                .await,
            Err(StoreError::Conflict)
        ));
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn preserves_scoped_models_without_adopting_destination_grants() -> Result<(), StoreError>
    {
        let path = std::env::temp_dir().join(format!("rename-{}.db", uuid::Uuid::now_v7()));
        let (store, reader) = fixture(&path).await?;
        sqlx::raw_sql("INSERT INTO model_profiles(id,name,base_url,model,protocol,scope,harness,adaptation_status)
            VALUES('own','own','url','m','openai_compatible','repository:team/old','h','ok');
            INSERT INTO repository_models VALUES('r','coder','own');").execute(store.pool()).await?;
        let change = request("r", "new");
        let intent = store
            .begin_repository_rename(&reader, "team", "old", &change)
            .await?;
        sqlx::query("INSERT INTO model_profiles(id,name,base_url,model,protocol,scope,harness,adaptation_status)
            VALUES('other','other','url','m','openai_compatible','repository:team/new','h','ok')").execute(store.pool()).await?;
        assert!(matches!(
            store
                .publish_repository_rename(&reader, &intent, || unreachable!())
                .await,
            Err(StoreError::Conflict)
        ));
        store.resolve_repository_rename("r", |_| Ok(())).await?;
        let intent = store
            .begin_repository_rename(&reader, "team", "old", &request("r", "free"))
            .await?;
        store
            .publish_repository_rename(&reader, &intent, || Ok(()))
            .await?;
        store.resolve_repository_rename("r", |_| Ok(())).await?;
        let ids: Vec<String> = sqlx::query_scalar("SELECT model_id FROM eligible_models JOIN repository_models USING(repository_id,model_id) WHERE repository_id='r' AND scope='repository:team/free'")
            .fetch_all(store.pool()).await?;
        assert_eq!(ids, ["own"]);
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn both_addresses_fence_creation_import_and_rename() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("rename-{}.db", uuid::Uuid::now_v7()));
        let (store, reader) = fixture(&path).await?;
        sqlx::raw_sql(
            "INSERT INTO import_jobs(id,user_id,provider,state) VALUES('j','u','github','running');
             INSERT INTO import_queue VALUES('j',X'01',unixepoch()+600,'user');
             INSERT INTO import_items(id,job_id,source_url,target_owner,target_name,state)
                 VALUES('i','j','source','TEAM','NEW','running'),('k','j','second','TEAM','OLD','running');",
        )
        .execute(store.pool())
        .await?;
        let change = request("r", "new");
        let begin = || store.begin_repository_rename(&reader, "team", "old", &change);
        store.begin_import_install("i", "token").await?;
        assert!(matches!(begin().await, Err(StoreError::Conflict)));
        store.finish_import_install("i", "token").await?;
        let create = |name| store.begin_repository_creation(None, "TEAM", name, "main", "private");
        let creation = create("NEW").await?;
        assert!(matches!(begin().await, Err(StoreError::Conflict)));
        store.finish_repository_creation(&creation).await?;
        let intent = begin().await?;
        assert!(matches!(create("NEW").await, Err(StoreError::Conflict)));
        assert!(matches!(
            store.begin_import_install("i", "token").await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store
                .begin_repository_rename(&reader, "team", "other", &request("s", "NEW"))
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.create_run("run", "task").await,
            Err(StoreError::Conflict)
        ));
        store
            .publish_repository_rename(&reader, &intent, || Ok(()))
            .await?;
        store.resolve_repository_rename("r", |_| Ok(())).await?;
        assert!(matches!(create("OLD").await, Err(StoreError::Conflict)));
        assert!(matches!(
            store.begin_import_install("k", "token").await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store
                .create_repository("x", "TEAM", "Old", "main", "private")
                .await,
            Err(StoreError::Conflict)
        ));
        store
            .create_repository("x", "elsewhere", "old", "main", "private")
            .await?;
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }

    #[tokio::test]
    async fn publication_rechecks_original_session_and_inflight_work() -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("rename-{}.db", uuid::Uuid::now_v7()));
        let (store, reader) = fixture(&path).await?;
        let change = request("r", "new");
        assert!(matches!(
            store
                .begin_repository_rename(&ReplayReader::capture(None)?, "team", "old", &change)
                .await,
            Err(StoreError::Forbidden)
        ));
        for target in ["OLD", "new.Git", "../new"] {
            assert!(matches!(
                store
                    .begin_repository_rename(&reader, "team", "old", &request("r", target))
                    .await,
                Err(StoreError::InvalidValue(_))
            ));
        }
        for stale in [request("s", "new"), request("r", "OTHER")] {
            assert!(matches!(
                store
                    .begin_repository_rename(&reader, "team", "old", &stale)
                    .await,
                Err(StoreError::Conflict)
            ));
        }
        let intent = store
            .begin_repository_rename(&reader, "team", "old", &change)
            .await?;
        let second = login(&store).await?;
        let publish = |actor| store.publish_repository_rename(actor, &intent, || unreachable!());
        assert!(matches!(publish(&second).await, Err(StoreError::Forbidden)));
        sqlx::query("UPDATE users SET is_superadmin=0")
            .execute(store.pool())
            .await?;
        assert!(matches!(publish(&reader).await, Err(StoreError::Forbidden)));
        sqlx::raw_sql(
            "UPDATE users SET is_superadmin=1;
            INSERT INTO runs(id,task_id,state) VALUES('run','task','Created');",
        )
        .execute(store.pool())
        .await?;
        assert!(matches!(
            publish(&reader).await,
            Err(StoreError::InvalidTransition(_))
        ));
        sqlx::query("DELETE FROM auth_sessions")
            .execute(store.pool())
            .await?;
        assert!(matches!(publish(&reader).await, Err(StoreError::Forbidden)));
        store.resolve_repository_rename("r", |_| Ok(())).await?;
        assert_eq!(store.repository("r").await?.name, "old");
        store.pool.close().await;
        remove_fixture_files(path);
        Ok(())
    }
}
