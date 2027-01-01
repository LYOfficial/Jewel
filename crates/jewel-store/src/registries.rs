// SPDX-License-Identifier: GPL-3.0-or-later
//! Instance-wide, write-only pull credentials for exact registry repositories.
use super::{admin_session, hash_token, registry_path, MasterKey, Store, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

const MAX_ENTRIES: usize = 32;

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS registry_credentials (
            repository TEXT PRIMARY KEY NOT NULL, id TEXT NOT NULL UNIQUE,
            version TEXT NOT NULL UNIQUE, ciphertext BLOB NOT NULL,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
         CREATE TABLE IF NOT EXISTS registry_operations (
            sequence INTEGER PRIMARY KEY, operation_id TEXT NOT NULL UNIQUE);",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum RegistryChange {
    Save {
        #[schema(max_length = 255)]
        repository: String,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        expected_revision: String,
        #[schema(
            pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"
        )]
        operation_id: String,
        #[schema(write_only, min_length = 1, max_length = 128, pattern = "^[!-9;-~]+$")]
        username: String,
        #[schema(write_only, min_length = 1, max_length = 4096, pattern = "^[!-~]+$")]
        secret: String,
    },
    Remove {
        #[schema(max_length = 255)]
        repository: String,
        #[schema(pattern = "^[0-9a-f]{64}$")]
        expected_revision: String,
        #[schema(
            pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"
        )]
        operation_id: String,
    },
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RegistryCatalog {
    #[schema(pattern = "^[0-9a-f]{64}$")]
    pub revision: String,
    #[schema(
        required = true,
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"
    )]
    pub last_operation: Option<String>,
    #[schema(max_items = 32)]
    pub items: Vec<RegistryEntry>,
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct RegistryEntry {
    #[schema(max_length = 255)]
    pub repository: String,
    pub updated_at: String,
    #[schema(pattern = "^[0-9a-f]{64}$")]
    pub version: String,
}

fn random_id() -> String {
    uuid::Builder::from_random_bytes(rand::random())
        .into_uuid()
        .to_string()
}

fn valid_id(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|id| {
        id.get_version() == Some(uuid::Version::Random)
            && id.get_variant() == uuid::Variant::RFC4122
            && id.to_string() == value
    })
}

pub(super) fn valid_revision(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn valid_credentials(username: &str, secret: &str) -> bool {
    (1..=128).contains(&username.len())
        && username.bytes().all(|b| b.is_ascii_graphic() && b != b':')
        && (1..=4096).contains(&secret.len())
        && secret.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn context(repository: &str, id: &str, version: &str) -> Vec<u8> {
    json!(["registry-credential-v1", repository, id, version])
        .to_string()
        .into_bytes()
}

pub(super) async fn diagnose(
    tx: &mut Transaction<'_, Sqlite>,
    key: &MasterKey,
) -> Result<Option<usize>, StoreError> {
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='registry_credentials')",
    )
    .fetch_one(&mut **tx)
    .await?
    {
        return Ok(Some(0));
    }
    let rows = sqlx::query_as::<_, (String, String, String, Vec<u8>)>(
        "SELECT repository,id,version,ciphertext FROM registry_credentials ORDER BY repository LIMIT ?",
    )
    .bind((MAX_ENTRIES + 1) as i64)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() > MAX_ENTRIES {
        return Ok(None);
    }
    let samples = rows.len();
    for (repository, id, version, ciphertext) in rows {
        if registry_path::validate(&repository).is_err()
            || !valid_id(&id)
            || !valid_revision(&version)
        {
            return Ok(None);
        }
        let Ok(bytes) = key.open(&ciphertext, &context(&repository, &id, &version)) else {
            return Ok(None);
        };
        if !std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.split_once(':'))
            .is_some_and(|(username, secret)| valid_credentials(username, secret))
        {
            return Ok(None);
        }
    }
    Ok(Some(samples))
}

pub(super) async fn catalog(
    tx: &mut Transaction<'_, Sqlite>,
    session: &str,
) -> Result<RegistryCatalog, StoreError> {
    let items: Vec<RegistryEntry> = sqlx::query_as(
        "SELECT repository,updated_at,version FROM registry_credentials ORDER BY repository",
    )
    .fetch_all(&mut **tx)
    .await?;
    // Every successful operation advances the catalog, even back to an empty list.
    let last_operation: Option<String> = sqlx::query_scalar(
        "SELECT operation_id FROM registry_operations ORDER BY sequence DESC LIMIT 1",
    )
    .fetch_optional(&mut **tx)
    .await?;
    let revision = hash_token(
        &json!([
            "registry-catalog-v1",
            hash_token(session),
            last_operation,
            items
        ])
        .to_string(),
    );
    Ok(RegistryCatalog {
        revision,
        last_operation,
        items,
    })
}

impl Store {
    pub async fn registries(&self, session: &str) -> Result<RegistryCatalog, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        let current = catalog(&mut tx, session).await?;
        tx.commit().await?;
        Ok(current)
    }

    pub async fn change_registry(
        &self,
        session: &str,
        change: &RegistryChange,
        key: &MasterKey,
    ) -> Result<RegistryCatalog, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let (repository, expected_revision, operation_id, credentials) = match change {
            RegistryChange::Save {
                repository,
                expected_revision,
                operation_id,
                username,
                secret,
            } => {
                if !valid_credentials(username, secret) {
                    return Err(StoreError::InvalidValue("registry credentials".into()));
                }
                (
                    repository,
                    expected_revision,
                    operation_id,
                    Some((username, secret)),
                )
            }
            RegistryChange::Remove {
                repository,
                expected_revision,
                operation_id,
            } => (repository, expected_revision, operation_id, None),
        };
        registry_path::validate(repository)?;
        if !valid_revision(expected_revision) || !valid_id(operation_id) {
            return Err(StoreError::InvalidValue("registry operation".into()));
        }
        let current = catalog(&mut tx, session).await?;
        if *expected_revision != current.revision {
            return Err(StoreError::Conflict);
        }
        // Also authenticate other credential families before the first registry save.
        super::check_volume_key(&mut tx, key).await?;
        if sqlx::query(
            "INSERT INTO registry_operations(operation_id) VALUES(?) ON CONFLICT DO NOTHING",
        )
        .bind(operation_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            != 1
        {
            return Err(StoreError::Conflict);
        }
        let (event, id) = if let Some((username, secret)) = credentials {
            let existing: Option<String> =
                sqlx::query_scalar("SELECT id FROM registry_credentials WHERE repository=?")
                    .bind(repository)
                    .fetch_optional(&mut *tx)
                    .await?;
            let (event, id) = match existing {
                Some(id) => ("registry.rotated", id),
                None if current.items.len() >= MAX_ENTRIES => return Err(StoreError::Conflict),
                None => ("registry.created", random_id()),
            };
            let version = hex::encode(rand::random::<[u8; 32]>());
            // Only the username excludes ':', so the first separator is unambiguous.
            let ciphertext = key.seal(
                format!("{username}:{secret}").as_bytes(),
                &context(repository, &id, &version),
            )?;
            sqlx::query("INSERT INTO registry_credentials(repository,id,version,ciphertext) VALUES(?,?,?,?)
                ON CONFLICT(repository) DO UPDATE SET version=excluded.version,ciphertext=excluded.ciphertext,
                updated_at=CURRENT_TIMESTAMP")
                .bind(repository).bind(&id).bind(version).bind(ciphertext).execute(&mut *tx).await?;
            (event, id)
        } else {
            let id: String = sqlx::query_scalar(
                "DELETE FROM registry_credentials WHERE repository=? RETURNING id",
            )
            .bind(repository)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
            ("registry.removed", id)
        };
        let audit = json!({"event":event, "actor":actor, "registry_id":id,
            "operation_id":operation_id, "repository":repository});
        sqlx::query("INSERT INTO audit_log(event) VALUES(?) RETURNING id")
            .bind(audit.to_string())
            .fetch_one(&mut *tx)
            .await?;
        let next = catalog(&mut tx, session).await?;
        tx.commit().await?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    const SITE: &str = "ghcr.io/acme/site";
    const API: &str = "ghcr.io/acme/api";

    async fn fixture(
        test: impl std::ops::AsyncFnOnce(&Store, &str, &MasterKey) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("registries-{}.db", random_id()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('admin','admin','Admin',1);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('admin','unused',0);")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("admin", "unused").await?;
        let key = MasterKey::generate();
        let result = crate::with_request_actor("admin".into(), test(&store, &session, &key)).await;
        store.pool.close().await;
        crate::remove_fixture_files(path);
        result
    }

    fn save(catalog: &RegistryCatalog, repository: &str) -> RegistryChange {
        RegistryChange::Save {
            repository: repository.into(),
            expected_revision: catalog.revision.clone(),
            operation_id: random_id(),
            username: "pull-bot".into(),
            secret: "test:credential".into(),
        }
    }

    fn remove(catalog: &RegistryCatalog, repository: &str) -> RegistryChange {
        RegistryChange::Remove {
            repository: repository.into(),
            expected_revision: catalog.revision.clone(),
            operation_id: random_id(),
        }
    }

    #[test]
    fn strict_credentials_and_canonical_pins() {
        assert!(valid_credentials(&"!".repeat(128), &"~".repeat(4096)));
        assert!(valid_credentials(";", ":"));
        for bad in ["", "a b", " 值", "é", "\t", "a\r\n", "b\0", "\x7f"] {
            assert!(!valid_credentials(bad, "s"));
            assert!(!valid_credentials("u", bad));
        }
        assert!(!valid_credentials("a:b", "s"));
        assert!(!valid_credentials(&"a".repeat(129), "s"));
        assert!(!valid_credentials("u", &"a".repeat(4097)));
        assert!(!valid_revision(&"A".repeat(64)));
        assert!(!valid_revision(&"a".repeat(63)));
        for bad in [
            "aaaaaaaA-aaaa-4000-8000-000000000000",
            "aaaaaaaa-aaaa-7000-8000-000000000000",
            "aaaaaaaa-aaaa-4000-f000-000000000000",
            "aaaaaaaaaaaa40008000000000000000",
        ] {
            assert!(!valid_id(bad));
        }
        assert!(serde_json::from_value::<RegistryChange>(json!({
            "action":"remove", "repository":SITE, "expected_revision":"a".repeat(64),
            "operation_id":random_id(), "secret":"unexpected"
        }))
        .is_err());
    }

    #[tokio::test]
    async fn session_bound_catalog_and_committed_operations_survive_removal(
    ) -> Result<(), StoreError> {
        fixture(async |store, session, key| {
            let initial = store.registries(session).await?;
            assert!(valid_revision(&initial.revision));
            assert_eq!(json!(initial), json!({"revision":initial.revision,"last_operation":null,"items":[]}));
            let other = store.issue_password_session("admin", "unused").await?;
            let create = save(&initial, SITE);
            assert!(matches!(store.change_registry(&other, &create, key).await, Err(StoreError::Conflict)));
            assert!(matches!(store.change_registry(session, &remove(&initial, SITE), key).await, Err(StoreError::NotFound)));
            let first = store.change_registry(session, &create, key).await?;
            let entry = &first.items[0];
            assert!(valid_revision(&entry.version));
            assert_eq!(json!(entry), json!({"repository":SITE,"updated_at":entry.updated_at,"version":entry.version}));
            let second = store.change_registry(session, &save(&first, SITE), key).await?;
            assert_ne!(entry.version, second.items[0].version);
            assert_eq!(second.items.len(), 1);
            let empty = store.change_registry(session, &remove(&second, SITE), key).await?;
            assert!(empty.items.is_empty());
            assert_ne!(initial.revision, empty.revision);
            migrate(store.pool()).await?;
            assert_eq!(json!(store.registries(session).await?), json!(empty));
            assert!(matches!(store.change_registry(session, &create, key).await, Err(StoreError::Conflict)));
            let reused = RegistryChange::Save {
                repository: API.into(), expected_revision: empty.revision.clone(),
                operation_id: first.last_operation.clone().unwrap(), username: "u".into(), secret: "s".into(),
            };
            assert!(matches!(store.change_registry(session, &reused, key).await, Err(StoreError::Conflict)));
            let events: Vec<String> = sqlx::query_scalar("SELECT event FROM audit_log ORDER BY id")
                .fetch_all(store.pool()).await?;
            assert_eq!(events.len(), 3);
            let id = serde_json::from_str::<serde_json::Value>(&events[0]).unwrap()["registry_id"].clone();
            assert!(valid_id(id.as_str().unwrap()));
            for (raw, (event, operation)) in events.iter().zip([
                ("registry.created", first.last_operation), ("registry.rotated", second.last_operation),
                ("registry.removed", empty.last_operation),
            ]) {
                assert_eq!(serde_json::from_str::<serde_json::Value>(raw).unwrap(), json!({
                    "event":event, "actor":"admin", "registry_id":id, "operation_id":operation.unwrap(), "repository":SITE
                }));
            }
            Ok(())
        }).await
    }

    #[tokio::test]
    async fn doctor_checks_every_envelope_and_blocks_mixed_keys_and_swaps() -> Result<(), StoreError>
    {
        fixture(async |store, session, key| {
            let mut tx = store.pool.begin().await?;
            sqlx::query("DROP TABLE registry_credentials").execute(&mut *tx).await?;
            assert_eq!(diagnose(&mut tx, key).await?, Some(0));
            tx.rollback().await?;
            sqlx::query("INSERT INTO model_profiles(id,name,base_url,model,protocol,scope,harness,adaptation_status,api_key_ciphertext)
                VALUES('m','model','url','m','openai_compatible','instance','h','ok',?)")
                .bind(crate::URL_SAFE_NO_PAD.encode(key.seal(b"model-key", b"model-profile-api-key")?))
                .execute(store.pool()).await?;
            let wrong = MasterKey::generate();
            let create = save(&store.registries(session).await?, SITE);
            assert!(matches!(store.change_registry(session, &create, &wrong).await, Err(StoreError::InvalidMasterKey)));
            let first = store.change_registry(session, &create, key).await?;
            let (id, old): (String, Vec<u8>) = sqlx::query_as("SELECT id,ciphertext FROM registry_credentials")
                .fetch_one(store.pool()).await?;
            let v = &first.items[0].version;
            assert_eq!(key.open(&old, &context(SITE, &id, v))?, b"pull-bot:test:credential");
            assert!(key.open(&old, &context(API, &id, v)).is_err());
            let rotate = save(&first, SITE);
            assert!(matches!(store.change_registry(session, &rotate, &wrong).await, Err(StoreError::InvalidMasterKey)));
            let rotated = store.change_registry(session, &rotate, key).await?;
            let both = store.change_registry(session, &save(&rotated, API), key).await?;
            assert_eq!(both.items[0].repository, API);
            assert_eq!(both.items[1].repository, SITE);
            let mut tx = store.pool.begin().await?;
            assert_eq!(diagnose(&mut tx, key).await?, Some(2));
            assert_eq!(diagnose(&mut tx, &wrong).await?, None);
            tx.commit().await?;
            let foreign: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM registry_credentials WHERE repository=?")
                .bind(API).fetch_one(store.pool()).await?;
            for swapped in [old, foreign] {
                // Corrupt only the second row: checking a single sample would miss it.
                sqlx::query("UPDATE registry_credentials SET ciphertext=? WHERE repository=?")
                    .bind(&swapped).bind(SITE).execute(store.pool()).await?;
                let mut tx = store.pool.begin().await?;
                assert_eq!(diagnose(&mut tx, key).await?, None);
                tx.commit().await?;
                for change in [save(&both, SITE), remove(&both, SITE), save(&both, API)] {
                    assert!(matches!(store.change_registry(session, &change, key).await, Err(StoreError::InvalidMasterKey)));
                }
                assert_eq!(store.registries(session).await?.revision, both.revision);
            }
            Ok(())
        }).await
    }

    #[tokio::test]
    async fn simultaneous_forms_have_one_winner_and_rotation_works_at_capacity(
    ) -> Result<(), StoreError> {
        fixture(async |store, session, key| {
            let initial = store.registries(session).await?;
            let a = save(&initial, API);
            let b = save(&initial, SITE);
            let result = tokio::join!(
                store.change_registry(session, &a, key),
                store.change_registry(session, &b, key)
            );
            let mut current = match result {
                (Ok(c), Err(StoreError::Conflict)) | (Err(StoreError::Conflict), Ok(c)) => c,
                _ => panic!("expected one committed operation and one conflict"),
            };
            assert_eq!(current.items.len(), 1);
            for n in 1..32 {
                let change = save(&current, &format!("ghcr.io/acme/app{n}"));
                current = store.change_registry(session, &change, key).await?;
            }
            let extra = save(&current, "ghcr.io/acme/extra");
            assert!(matches!(
                store.change_registry(session, &extra, key).await,
                Err(StoreError::Conflict)
            ));
            let rotate = save(&current, &current.items[0].repository);
            let next = store.change_registry(session, &rotate, key).await?;
            assert_eq!(next.items.len(), 32);
            assert_ne!(next.items[0].version, current.items[0].version);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn audit_failure_rolls_back_credentials_and_operation_reservation(
    ) -> Result<(), StoreError> {
        fixture(async |store, session, key| {
            let first = save(&store.registries(session).await?, SITE);
            let current = store.change_registry(session, &first, key).await?;
            sqlx::query("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'no audit'); END")
                .execute(store.pool()).await?;
            let rotate = save(&current, SITE);
            for change in [&rotate, &remove(&current, SITE), &save(&current, API)] {
                assert!(matches!(store.change_registry(session, change, key).await, Err(StoreError::Database(_))));
                assert_eq!(json!(store.registries(session).await?), json!(current));
            }
            sqlx::query("DROP TRIGGER fail_audit").execute(store.pool()).await?;
            store.change_registry(session, &rotate, key).await?;
            assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM registry_operations").fetch_one(store.pool()).await?, 2);
            Ok(())
        }).await
    }

    #[tokio::test]
    async fn revocation_while_waiting_for_writer_blocks_access() -> Result<(), StoreError> {
        fixture(async |store, session, key| {
            let change = save(&store.registries(session).await?, SITE);
            let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='admin'")
                .execute(&mut *tx)
                .await?;
            let pending = store.change_registry(session, &change, key);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            assert!(matches!(
                store.registries(session).await,
                Err(StoreError::Forbidden)
            ));
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log")
                    .fetch_one(store.pool())
                    .await?,
                0
            );
            Ok(())
        })
        .await
    }
}
