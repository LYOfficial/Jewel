// SPDX-License-Identifier: GPL-3.0-or-later
//! A committed intent precedes each SSH mutation. The active envelope stays
//! in server_keys, including during crash recovery and backup.
use super::{audit_actor, schedules::audit, ServerRecord, SqlitePool, Store, StoreError};
use serde_json::json;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS server_rotations(
        server_id TEXT PRIMARY KEY REFERENCES server_keys(server_id) ON DELETE CASCADE,
        other_key BLOB NOT NULL, promoted INTEGER NOT NULL CHECK(promoted IN (0,1)))",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct ServerRotation {
    pub current: Vec<u8>,
    pub other: Option<Vec<u8>>,
    pub promoted: bool,
}

impl Store {
    pub async fn server_rotation(&self, id: &str) -> Result<ServerRotation, StoreError> {
        sqlx::query_as("SELECT k.ciphertext AS current, r.other_key AS other, coalesce(r.promoted,0) AS promoted
            FROM server_keys k LEFT JOIN server_rotations r USING(server_id) WHERE k.server_id=?")
            .bind(id).fetch_optional(&self.pool).await?.ok_or(StoreError::NotFound)
    }

    // Revalidate the pinned target, the human manager and both envelopes at
    // every transition and again after SSH login, before editing the file.
    async fn rotation_transaction(
        &self,
        server: &ServerRecord,
        expected: &ServerRotation,
    ) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>, StoreError> {
        let actor = audit_actor();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let permitted: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM servers s JOIN users u ON u.id=? AND u.kind='human'
            JOIN auth_accounts a ON a.user_id=u.id AND a.must_change_password=0
            LEFT JOIN server_grants g ON g.server_id=s.id AND g.user_id=u.id
            WHERE s.id=? AND s.host=? AND s.port=? AND s.user=? AND s.role=? AND s.host_key_confirmed=1 AND s.status NOT IN ('revoking','revoked')
            AND s.host_key_fingerprint=? AND s.host_key_fingerprint<>'' AND (u.is_superadmin OR (s.role!='trusted' AND g.manage)))")
            .bind(&actor).bind(&server.id).bind(&server.host).bind(server.port).bind(&server.user)
            .bind(&server.role).bind(&server.host_key_fingerprint).fetch_one(&mut *tx).await?;
        if !permitted {
            return Err(StoreError::Forbidden);
        }
        let id = &server.id;
        let current = &expected.current;
        let matched: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM server_keys k LEFT JOIN server_rotations r USING(server_id)
            WHERE k.server_id=? AND k.ciphertext=? AND r.other_key IS ? AND coalesce(r.promoted,0)=?)")
            .bind(id).bind(current).bind(&expected.other).bind(expected.promoted).fetch_one(&mut *tx).await?;
        if !matched {
            return Err(StoreError::Conflict);
        }
        Ok(tx)
    }

    pub async fn authorize_key_edit(
        &self,
        server: &ServerRecord,
        expected: &ServerRotation,
    ) -> Result<(), StoreError> {
        if expected.other.is_none() {
            return Err(StoreError::Conflict);
        }
        let mut tx = self.rotation_transaction(server, expected).await?;
        audit(
            &mut tx,
            json!({"event":"server.key_edit","actor":audit_actor(),"server_id":server.id,
            "action":if expected.promoted {"retire"} else {"stage"}}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn advance_rotation(
        &self,
        server: &ServerRecord,
        expected: &ServerRotation,
        candidate: Option<&[u8]>,
        previous: &str,
        next: &str,
    ) -> Result<(), StoreError> {
        if previous == next {
            return Err(StoreError::Conflict);
        }
        let actor = audit_actor();
        let id = &server.id;
        let current = &expected.current;
        let mut tx = self.rotation_transaction(server, expected).await?;
        let phase = match (&expected.other, expected.promoted, candidate) {
            (None, false, Some(key)) if !key.is_empty() && key != current => {
                sqlx::query(
                    "INSERT INTO server_rotations(server_id,other_key,promoted) VALUES(?,?,0)",
                )
                .bind(id)
                .bind(key)
                .execute(&mut *tx)
                .await?;
                "staging"
            }
            (Some(key), false, None) => {
                sqlx::query("UPDATE server_keys SET ciphertext=? WHERE server_id=?")
                    .bind(key)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE server_rotations SET other_key=?,promoted=1 WHERE server_id=?")
                    .bind(current)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                "retiring"
            }
            (Some(_), true, None) => {
                sqlx::query("DELETE FROM server_rotations WHERE server_id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                "completed"
            }
            _ => return Err(StoreError::Conflict),
        };
        audit(
            &mut tx,
            json!({"event":"server.rotate_key","actor":actor,"server_id":id,
            "previous":previous,"next":next,"phase":phase}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::with_request_actor;

    #[tokio::test]
    async fn rotation_survives_restart_and_fences_replays_and_revocations() -> Result<(), StoreError>
    {
        let path = std::env::temp_dir().join(format!("jewel-rotation-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('a','admin','Admin',1),('m','manager','Manager',0);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0),('m','unused',0);
            INSERT INTO servers(id,name,host,port,user,role,region,host_key_confirmed,host_key_fingerprint)
            VALUES('s','s','worker',22,'runner','worker','east',1,'pin');
            INSERT INTO server_keys VALUES('s',x'01');
            INSERT INTO server_grants VALUES('s','m',1,0,0,0);")
            .execute(store.pool()).await?;
        let row = store.server("s").await?;
        let original = store.server_rotation("s").await?;
        let stage = || store.advance_rotation(&row, &original, Some(&[2]), "old", "new");
        assert!(matches!(stage().await, Err(StoreError::Forbidden)));
        with_request_actor("m".into(), stage()).await?;
        assert!(matches!(
            with_request_actor("a".into(), stage()).await,
            Err(StoreError::Conflict)
        ));
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let staged = store.server_rotation("s").await?;
        assert_eq!(staged.current, [1]);
        assert_eq!(staged.other, Some(vec![2]));
        assert!(!staged.promoted);
        assert_eq!(store.activity_counts().await?.pending_key_rotations, 1);
        with_request_actor("m".into(), store.authorize_key_edit(&row, &staged)).await?;
        sqlx::query("UPDATE auth_accounts SET must_change_password=1 WHERE user_id='m'")
            .execute(store.pool())
            .await?;
        assert!(matches!(
            with_request_actor("m".into(), store.authorize_key_edit(&row, &staged)).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("UPDATE auth_accounts SET must_change_password=0 WHERE user_id='m'")
            .execute(store.pool())
            .await?;
        sqlx::query("UPDATE server_grants SET manage=0")
            .execute(store.pool())
            .await?;
        let promote = || store.advance_rotation(&row, &staged, None, "old", "new");
        assert!(matches!(
            with_request_actor("m".into(), store.authorize_key_edit(&row, &staged)).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            with_request_actor("m".into(), promote()).await,
            Err(StoreError::Forbidden)
        ));
        sqlx::query("CREATE TRIGGER reject_promotion BEFORE UPDATE ON server_rotations BEGIN SELECT RAISE(ABORT,'interrupted'); END")
            .execute(store.pool()).await?;
        assert!(matches!(
            with_request_actor("a".into(), promote()).await,
            Err(StoreError::Database(_))
        ));
        assert_eq!(store.server_key("s").await?, Some(vec![1]));
        sqlx::query("DROP TRIGGER reject_promotion")
            .execute(store.pool())
            .await?;
        with_request_actor("a".into(), promote()).await?;
        assert!(matches!(
            with_request_actor("a".into(), promote()).await,
            Err(StoreError::Conflict)
        ));
        store.pool.close().await;
        let store = Store::connect(&path).await?;
        let promoted = store.server_rotation("s").await?;
        assert_eq!(promoted.current, [2]);
        assert_eq!(promoted.other, Some(vec![1]));
        assert!(promoted.promoted);
        assert!(matches!(
            with_request_actor("a".into(), store.authorize_key_edit(&row, &staged)).await,
            Err(StoreError::Conflict)
        ));
        let finish = || store.advance_rotation(&row, &promoted, None, "old", "new");
        with_request_actor("a".into(), finish()).await?;
        assert!(matches!(
            with_request_actor("a".into(), finish()).await,
            Err(StoreError::Conflict)
        ));
        assert!(store.server_rotation("s").await?.other.is_none());
        assert_eq!(store.activity_counts().await?.pending_key_rotations, 0);
        let phases: Vec<String> = sqlx::query_scalar("SELECT json_extract(event,'$.phase') FROM audit_log WHERE json_extract(event,'$.event')='server.rotate_key' ORDER BY id")
            .fetch_all(store.pool()).await?;
        assert_eq!(phases, ["staging", "retiring", "completed"]);
        // A legacy grant must not allow managing a trusted worker. Promotion
        // must update server_keys in place: replacing the row would cascade.
        sqlx::raw_sql(
            "UPDATE servers SET role='trusted'; UPDATE server_grants SET manage=1;
            INSERT INTO trusted_workers VALUES('s','pin','a');",
        )
        .execute(store.pool())
        .await?;
        let trusted = store.server("s").await?;
        let current = store.server_rotation("s").await?;
        let stage = || store.advance_rotation(&trusted, &current, Some(&[3]), "new", "third");
        assert!(matches!(
            with_request_actor("m".into(), stage()).await,
            Err(StoreError::Forbidden)
        ));
        with_request_actor("a".into(), stage()).await?;
        for _ in 0..2 {
            let state = store.server_rotation("s").await?;
            with_request_actor(
                "a".into(),
                store.advance_rotation(&trusted, &state, None, "new", "third"),
            )
            .await?;
        }
        let enrollment: (String, String) = sqlx::query_as(
            "SELECT fingerprint,enrolled_by FROM trusted_workers WHERE server_id='s'",
        )
        .fetch_one(store.pool())
        .await?;
        assert_eq!(enrollment, ("pin".into(), "a".into()));
        assert_eq!(store.server_key("s").await?, Some(vec![3]));
        let master = crate::MasterKey::generate();
        let active = master.seal(b"active", b"server-key:s")?;
        let retiring = master.seal(b"retiring", b"server-key:s")?;
        sqlx::query("UPDATE server_keys SET ciphertext=? WHERE server_id='s'")
            .bind(&active)
            .execute(store.pool())
            .await?;
        sqlx::query("INSERT INTO server_rotations VALUES('s',?,1)")
            .bind(&retiring)
            .execute(store.pool())
            .await?;
        store.pool.close().await;
        let backup = path.with_extension("snapshot");
        Store::offline_snapshot(&path, Some(&backup)).await?;
        assert!(Store::diagnose_database(&backup, Some(&master)).await?);
        let restored = Store::connect(&backup).await?;
        let state = restored.server_rotation("s").await?;
        assert!(state.promoted && state.current == active && state.other == Some(retiring));
        sqlx::query("UPDATE server_rotations SET other_key=x'01'")
            .execute(restored.pool())
            .await?;
        assert!(!Store::diagnose_database(&backup, Some(&master)).await?);
        restored.pool.close().await;
        std::fs::remove_file(backup).unwrap();
        // A read-only snapshot connection can leave its WAL sidecars behind.
        for suffix in ["db-wal", "db-shm"] {
            let sidecar = path.with_extension(suffix);
            if sidecar.try_exists().unwrap() {
                std::fs::remove_file(sidecar).unwrap();
            }
        }
        std::fs::remove_file(path).unwrap();
        Ok(())
    }
}
