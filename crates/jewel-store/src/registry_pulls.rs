// SPDX-License-Identifier: GPL-3.0-or-later
//! One credential handoff per operation. Recovery checks only the node's receipt.
use super::{
    admin_session, audit_actor, hash_token, registries, server_access, MasterKey, ServerRecord,
    Store, StoreError,
};
use jewel_core::registry::{pull_repository, valid_digest, valid_operation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // Keep receipts even after removing the credential or retiring the SSH key.
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS registry_pulls (
            sequence INTEGER PRIMARY KEY, operation_id TEXT NOT NULL UNIQUE,
            server_id TEXT NOT NULL, target_pin TEXT NOT NULL, repository TEXT NOT NULL,
            digest TEXT NOT NULL, version TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'pending',
            image_id TEXT, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            CHECK ((state IN ('pending','failed') AND image_id IS NULL) OR
                   (state='verified' AND image_id IS NOT NULL AND length(image_id)=71
                    AND substr(image_id,1,7)='sha256:' AND substr(image_id,8) NOT GLOB '*[^0-9a-f]*')));
         CREATE UNIQUE INDEX IF NOT EXISTS registry_pull_pending
            ON registry_pulls(server_id) WHERE state='pending';
         CREATE INDEX IF NOT EXISTS registry_pull_pending_history
            ON registry_pulls(sequence DESC) WHERE state='pending';
         CREATE TRIGGER IF NOT EXISTS registry_operation_no_pull_reuse BEFORE INSERT ON registry_operations
            WHEN EXISTS(SELECT 1 FROM registry_pulls WHERE operation_id=NEW.operation_id)
            BEGIN SELECT RAISE(IGNORE); END;",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct PullRequest {
    #[schema(pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")]
    pub operation_id: String,
    #[schema(min_length = 1)]
    pub server_id: String,
    #[schema(max_length = 255)]
    pub repository: String,
    #[schema(pattern = "^sha256:[0-9a-f]{64}$")]
    pub digest: String,
    #[schema(pattern = "^[0-9a-f]{64}$")]
    pub version: String,
    #[schema(pattern = "^[0-9a-f]{64}$")]
    pub revision: String,
    pub confirm: bool,
}

// Serde's derived struct visitor also accepts positional arrays. Pass only maps
// through to it, preserving duplicate keys for the derived checks.
impl<'de> Deserialize<'de> for PullRequest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = PullRequest;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("registry pull object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<PullRequest, A::Error> {
                PullRequest::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(Object)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct PullReceipt {
    #[schema(pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")]
    pub operation_id: String,
    pub server_id: String,
    #[schema(max_length = 255)]
    pub repository: String,
    #[schema(pattern = "^sha256:[0-9a-f]{64}$")]
    pub digest: String,
    #[schema(pattern = "^[0-9a-f]{64}$")]
    pub version: String,
    #[schema(pattern = "^(pending|verified|failed)$")]
    pub state: String,
    pub created_at: String,
    #[schema(required = true, pattern = "^sha256:[0-9a-f]{64}$")]
    pub image_id: Option<String>,
}

pub struct PullAdmission {
    pub username: String,
    pub secret: String,
    pub receipt: PullReceipt,
}

// Pin the endpoint, not the SSH client key: a completed key rotation must not
// prevent recovery. Never persist a second copy of host or login details.
fn target_pin(server: &ServerRecord) -> String {
    hash_token(
        &json!([
            "registry-target-v1",
            server.id,
            server.host,
            server.port,
            server.user,
            server.host_key_fingerprint,
            server.role
        ])
        .to_string(),
    )
}

async fn check_target(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    server: &ServerRecord,
    server_key: &[u8],
) -> Result<(), StoreError> {
    if id != server.id
        || server.role != "deploy"
        || server.status != "ready"
        || server.host_key_confirmed != 1
        || server.host_key_fingerprint.trim().is_empty()
        || server_key.is_empty()
    {
        return Err(StoreError::Forbidden);
    }
    server_access::pinned_host(tx, server).await?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM servers s JOIN server_keys k ON s.id=k.server_id
         WHERE s.id=? AND s.status='ready' AND k.ciphertext=?
         AND NOT EXISTS(SELECT 1 FROM server_rotations WHERE server_id=s.id))",
    )
    .bind(id)
    .bind(server_key)
    .fetch_one(&mut **tx)
    .await?;
    if !current {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

async fn receipt_in(tx: &mut Transaction<'_, Sqlite>, id: &str) -> Result<PullReceipt, StoreError> {
    if !valid_operation(id) {
        return Err(StoreError::InvalidValue("registry operation".into()));
    }
    sqlx::query_as("SELECT * FROM registry_pulls WHERE operation_id=?")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)
}

async fn audit(tx: &mut Transaction<'_, Sqlite>, receipt: &PullReceipt) -> Result<(), StoreError> {
    let event = match receipt.state.as_str() {
        "pending" => "registry.pull_admitted",
        "verified" => "registry.pull_verified",
        "failed" => "registry.pull_failed",
        _ => return Err(StoreError::Conflict),
    };
    // Keep server_id inside the receipt so audit search selects the operation ID.
    let entry =
        json!({"event":event, "actor":audit_actor(), "id":receipt.operation_id, "receipt":receipt});
    sqlx::query("INSERT INTO audit_log(event) VALUES(?) RETURNING id")
        .bind(entry.to_string())
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

impl Store {
    pub async fn registry_pull_history(
        &self,
        session: &str,
    ) -> Result<Vec<PullReceipt>, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        let mut history: Vec<PullReceipt> = sqlx::query_as(
            "SELECT * FROM registry_pulls WHERE state='pending' ORDER BY sequence DESC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let recent: Vec<PullReceipt> = sqlx::query_as(
            "SELECT * FROM registry_pulls WHERE state<>'pending' ORDER BY sequence DESC LIMIT 20",
        )
        .fetch_all(&mut *tx)
        .await?;
        history.extend(recent);
        tx.commit().await?;
        Ok(history)
    }

    pub async fn registry_pull(&self, session: &str, id: &str) -> Result<PullReceipt, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        let receipt = receipt_in(&mut tx, id).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    pub async fn admit_registry_pull(
        &self,
        session: &str,
        request: &PullRequest,
        server: &ServerRecord,
        server_key: &[u8],
        key: &MasterKey,
    ) -> Result<PullAdmission, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        admin_session(&mut tx, session).await?;
        if !request.confirm
            || request.server_id.is_empty()
            || !valid_operation(&request.operation_id)
            || !pull_repository(&request.repository)
            || !valid_digest(&request.digest)
            || !registries::valid_revision(&request.revision)
            || !registries::valid_revision(&request.version)
        {
            return Err(StoreError::InvalidValue("registry pull".into()));
        }
        check_target(&mut tx, &request.server_id, server, server_key).await?;
        if registries::catalog(&mut tx, session).await?.revision != request.revision {
            return Err(StoreError::Conflict);
        }
        let (id, ciphertext): (String, Vec<u8>) = sqlx::query_as(
            "SELECT id,ciphertext FROM registry_credentials WHERE repository=? AND version=?",
        )
        .bind(&request.repository)
        .bind(&request.version)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        // Reserve the operation and the server before opening the envelope. Pulls
        // must not advance the G1 catalog or overwrite its last change receipt.
        let receipt: PullReceipt = sqlx::query_as(
            "INSERT INTO registry_pulls(operation_id,server_id,target_pin,repository,digest,version)
             SELECT ?1,?2,?3,?4,?5,?6 WHERE NOT EXISTS(SELECT 1 FROM registry_operations WHERE operation_id=?1)
             ON CONFLICT DO NOTHING RETURNING *",
        )
        .bind(&request.operation_id)
        .bind(&request.server_id)
        .bind(target_pin(server))
        .bind(&request.repository)
        .bind(&request.digest)
        .bind(&request.version)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        let context = registries::context(&request.repository, &id, &request.version);
        let bytes = key
            .open(&ciphertext, &context)
            .map_err(|_| StoreError::InvalidMasterKey)?;
        let (username, secret) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|value| value.split_once(':'))
            .filter(|(u, s)| registries::valid_credentials(u, s))
            .ok_or(StoreError::Encryption)?;
        audit(&mut tx, &receipt).await?;
        tx.commit().await?;
        Ok(PullAdmission {
            username: username.into(),
            secret: secret.into(),
            receipt,
        })
    }

    /// Authorize a status RPC without reopening a possibly retired credential.
    pub async fn check_registry_target(
        &self,
        session: &str,
        receipt: &PullReceipt,
        server: &ServerRecord,
        server_key: &[u8],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        admin_session(&mut tx, session).await?;
        check_target(&mut tx, &receipt.server_id, server, server_key).await?;
        let pending: Option<PullReceipt> = sqlx::query_as(
            "SELECT * FROM registry_pulls WHERE operation_id=? AND state='pending' AND target_pin=?",
        )
        .bind(&receipt.operation_id)
        .bind(target_pin(server))
        .fetch_optional(&mut *tx)
        .await?;
        if pending.as_ref() != Some(receipt) {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record only definitive node evidence. An interrupted RPC leaves the
    /// operation pending; a sealed negative receipt can finish it as failed.
    pub async fn finish_registry_pull(
        &self,
        receipt: &PullReceipt,
        state: &str,
        image_id: Option<&str>,
    ) -> Result<PullReceipt, StoreError> {
        match (state, image_id) {
            ("failed", None) => (),
            ("verified", Some(id)) if valid_digest(id) => (),
            _ => return Err(StoreError::InvalidValue("registry pull result".into())),
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = receipt_in(&mut tx, &receipt.operation_id).await?;
        // A retry can carry the original pending snapshot or the exact final
        // receipt. Neither a changed binding nor conflicting evidence is valid.
        if current.state == state && current.image_id.as_deref() == image_id {
            let pending = PullReceipt {
                state: "pending".into(),
                image_id: None,
                ..current.clone()
            };
            if receipt != &current && receipt != &pending {
                return Err(StoreError::Conflict);
            }
            tx.commit().await?;
            return Ok(current);
        }
        if &current != receipt || current.state != "pending" {
            return Err(StoreError::Conflict);
        }
        let updated = sqlx::query_as(
            "UPDATE registry_pulls SET state=?,image_id=? WHERE operation_id=? AND state='pending' RETURNING *",
        )
        .bind(state)
        .bind(image_id)
        .bind(&receipt.operation_id)
        .fetch_one(&mut *tx)
        .await?;
        audit(&mut tx, &updated).await?;
        tx.commit().await?;
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{registries::RegistryChange, with_request_actor};

    const SITE: &str = "ghcr.io/acme/site";

    fn operation() -> String {
        uuid::Builder::from_random_bytes(rand::random())
            .into_uuid()
            .to_string()
    }

    fn image() -> String {
        format!("sha256:{}", "ab".repeat(32))
    }

    struct Fixture {
        path: std::path::PathBuf,
        store: Store,
        server: ServerRecord,
        key: MasterKey,
        ssh: Vec<u8>,
        session: String,
    }

    impl Fixture {
        async fn save(&self) -> Result<(), StoreError> {
            let change = RegistryChange::Save {
                repository: SITE.into(),
                expected_revision: self.store.registries(&self.session).await?.revision,
                operation_id: operation(),
                username: "g2-pull-bot".into(),
                secret: "test:credential".into(),
            };
            self.store
                .change_registry(&self.session, &change, &self.key)
                .await?;
            Ok(())
        }

        async fn request(&self) -> Result<PullRequest, StoreError> {
            let catalog = self.store.registries(&self.session).await?;
            Ok(PullRequest {
                operation_id: operation(),
                server_id: self.server.id.clone(),
                repository: SITE.into(),
                digest: format!("sha256:{}", "de".repeat(32)),
                version: catalog.items[0].version.clone(),
                revision: catalog.revision,
                confirm: true,
            })
        }

        async fn admit(&self, request: &PullRequest) -> Result<PullAdmission, StoreError> {
            self.store
                .admit_registry_pull(&self.session, request, &self.server, &self.ssh, &self.key)
                .await
        }
    }

    async fn fixture(
        test: impl std::ops::AsyncFnOnce(&Fixture) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("registry-pulls-{}.db", operation()));
        let store = Store::connect(&path).await?;
        sqlx::raw_sql("INSERT INTO users(id,username,display_name,is_superadmin) VALUES('a','admin','Admin',1),('m','manager','Manager',0);
            INSERT INTO auth_accounts(user_id,password_hash,must_change_password) VALUES('a','unused',0),('m','unused',0);
            INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
            VALUES('s','target','host',22,'runner','deploy','east','ready',1,'pin');
            INSERT INTO server_grants VALUES('s','m',1,1,1,1);")
            .execute(store.pool()).await?;
        let session = store.issue_password_session("a", "unused").await?;
        let key = MasterKey::generate();
        let ssh = key.seal(b"test key", b"server-key:s")?;
        sqlx::query("INSERT INTO server_keys VALUES('s',?)")
            .bind(&ssh)
            .execute(store.pool())
            .await?;
        let server = store.server("s").await?;
        let f = Fixture {
            path,
            store,
            server,
            key,
            ssh,
            session,
        };
        let result = with_request_actor("a".into(), async {
            f.save().await?;
            test(&f).await
        })
        .await;
        f.store.pool.close().await;
        crate::remove_fixture_files(f.path);
        result
    }

    #[test]
    fn strict_object_only() {
        let object = r#"{"operation_id":"id","server_id":"s","repository":"repo","digest":"d","version":"v","revision":"r","confirm":true}"#;
        assert!(serde_json::from_str::<PullRequest>(object).is_ok());
        for bad in [
            object.replace("true", "1"),
            object.replace("true", "true,\"username\":\"bot\""),
            object.replace("true", "true,\"confirm\":true"),
            object.replace(",\"confirm\":true", ""),
            r#"["id","s","repo","d","v","r",true]"#.into(),
        ] {
            assert!(serde_json::from_str::<PullRequest>(&bad).is_err());
        }
    }

    #[tokio::test]
    async fn only_original_human_admin_can_admit_read_and_check() -> Result<(), StoreError> {
        fixture(async |f| {
            let store = &f.store;
            let request = f.request().await?;
            let member = store.issue_password_session("m", "unused").await?;
            let other = store.issue_password_session("a", "unused").await?;
            assert!(matches!(
                store
                    .admit_registry_pull(&other, &request, &f.server, &f.ssh, &f.key)
                    .await,
                Err(StoreError::Conflict)
            ));
            for token in [&member, &f.session] {
                let result = with_request_actor(
                    "m".into(),
                    store.admit_registry_pull(token, &request, &f.server, &f.ssh, &f.key),
                )
                .await;
                assert!(matches!(result, Err(StoreError::Forbidden)));
            }
            let pending = f.admit(&request).await?.receipt;
            with_request_actor("m".into(), async {
                assert!(matches!(
                    store.registry_pull_history(&member).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store.registry_pull(&member, &pending.operation_id).await,
                    Err(StoreError::Forbidden)
                ));
                assert!(matches!(
                    store
                        .check_registry_target(&member, &pending, &f.server, &f.ssh)
                        .await,
                    Err(StoreError::Forbidden)
                ));
            })
            .await;
            store.revoke_session(&f.session).await?;
            assert!(matches!(
                store
                    .check_registry_target(&f.session, &pending, &f.server, &f.ssh)
                    .await,
                Err(StoreError::Forbidden)
            ));
            store
                .check_registry_target(&other, &pending, &f.server, &f.ssh)
                .await?;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn revocation_while_waiting_for_write_lock_denies_admission() -> Result<(), StoreError> {
        fixture(async |f| {
            let request = f.request().await?;
            let mut tx = f.store.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("UPDATE users SET is_superadmin=0 WHERE id='a'")
                .execute(&mut *tx)
                .await?;
            let pending = f.admit(&request);
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                    .await
                    .is_err()
            );
            tx.commit().await?;
            assert!(matches!(pending.await, Err(StoreError::Forbidden)));
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM registry_pulls")
                    .fetch_one(f.store.pool())
                    .await?,
                0
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn exact_repository_confirmation_catalog_and_authenticated_version(
    ) -> Result<(), StoreError> {
        fixture(async |f| {
            let mut request = f.request().await?;
            request.confirm = false;
            assert!(matches!(
                f.admit(&request).await,
                Err(StoreError::InvalidValue(_))
            ));
            request.confirm = true;
            request.digest = "sha256:abc".into();
            assert!(matches!(
                f.admit(&request).await,
                Err(StoreError::InvalidValue(_))
            ));
            request.digest = image();
            request.repository = "docker.io/acme/site".into();
            assert!(matches!(
                f.admit(&request).await,
                Err(StoreError::InvalidValue(_))
            ));
            request.repository = format!("{SITE}/nested");
            assert!(matches!(f.admit(&request).await, Err(StoreError::Conflict)));
            request.repository = SITE.into();
            let old: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM registry_credentials")
                .fetch_one(f.store.pool())
                .await?;
            f.save().await?;
            assert!(matches!(f.admit(&request).await, Err(StoreError::Conflict)));
            let current = f.request().await?;
            request.revision.clone_from(&current.revision);
            assert!(matches!(f.admit(&request).await, Err(StoreError::Conflict)));
            assert!(matches!(
                f.store
                    .admit_registry_pull(
                        &f.session,
                        &current,
                        &f.server,
                        &f.ssh,
                        &MasterKey::generate()
                    )
                    .await,
                Err(StoreError::InvalidMasterKey)
            ));
            sqlx::query("UPDATE registry_credentials SET ciphertext=?")
                .bind(old)
                .execute(f.store.pool())
                .await?;
            assert!(matches!(
                f.admit(&current).await,
                Err(StoreError::InvalidMasterKey)
            ));
            assert!(f.store.registry_pull_history(&f.session).await?.is_empty());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn status_binds_original_host_but_survives_key_rotation_and_credential_removal(
    ) -> Result<(), StoreError> {
        fixture(async |f| {
            let store = &f.store;
            let request = f.request().await?;
            for (change, restore) in [
                (
                    "UPDATE servers SET status='offline'",
                    "UPDATE servers SET status='ready'",
                ),
                (
                    "UPDATE servers SET role='worker'",
                    "UPDATE servers SET role='deploy'",
                ),
                (
                    "UPDATE servers SET host_key_confirmed=0",
                    "UPDATE servers SET host_key_confirmed=1",
                ),
                (
                    "INSERT INTO server_rotations VALUES('s',x'02',0)",
                    "DELETE FROM server_rotations",
                ),
            ] {
                sqlx::query(change).execute(store.pool()).await?;
                assert!(f.admit(&request).await.is_err());
                sqlx::query(restore).execute(store.pool()).await?;
            }
            let rotated = f.key.seal(b"rotated", b"server-key:s")?;
            assert!(matches!(
                store
                    .admit_registry_pull(&f.session, &request, &f.server, &rotated, &f.key)
                    .await,
                Err(StoreError::Conflict)
            ));
            let pending = f.admit(&request).await?.receipt;
            let remove = RegistryChange::Remove {
                repository: SITE.into(),
                expected_revision: request.revision,
                operation_id: operation(),
            };
            store.change_registry(&f.session, &remove, &f.key).await?;
            sqlx::query("INSERT INTO server_rotations VALUES('s',?,0)")
                .bind(&rotated)
                .execute(store.pool())
                .await?;
            let check = async |server: &ServerRecord, ssh: &[u8]| {
                store
                    .check_registry_target(&f.session, &pending, server, ssh)
                    .await
            };
            assert!(matches!(
                check(&f.server, &f.ssh).await,
                Err(StoreError::Conflict)
            ));
            sqlx::query("UPDATE server_keys SET ciphertext=?")
                .bind(&rotated)
                .execute(store.pool())
                .await?;
            sqlx::query("DELETE FROM server_rotations")
                .execute(store.pool())
                .await?;
            assert!(matches!(
                check(&f.server, &f.ssh).await,
                Err(StoreError::Conflict)
            ));
            check(&f.server, &rotated).await?;
            for (change, restore) in [
                (
                    "UPDATE servers SET host='new'",
                    "UPDATE servers SET host='host'",
                ),
                ("UPDATE servers SET port=23", "UPDATE servers SET port=22"),
                (
                    "UPDATE servers SET user='new'",
                    "UPDATE servers SET user='runner'",
                ),
                (
                    "UPDATE servers SET host_key_fingerprint='other'",
                    "UPDATE servers SET host_key_fingerprint='pin'",
                ),
            ] {
                sqlx::query(change).execute(store.pool()).await?;
                assert!(check(&f.server, &rotated).await.is_err());
                assert!(matches!(
                    check(&store.server("s").await?, &rotated).await,
                    Err(StoreError::Conflict)
                ));
                sqlx::query(restore).execute(store.pool()).await?;
            }
            check(&f.server, &rotated).await?;
            let failed = store.finish_registry_pull(&pending, "failed", None).await?;
            assert!(failed.image_id.is_none());
            assert!(matches!(
                check(&f.server, &rotated).await,
                Err(StoreError::Conflict)
            ));
            assert!(store.finish_registry_pull(&pending, "failed", None).await? == failed);
            assert!(matches!(
                store
                    .finish_registry_pull(&pending, "verified", Some(&image()))
                    .await,
                Err(StoreError::Conflict)
            ));
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn admission_and_result_each_require_their_own_audit() -> Result<(), StoreError> {
        fixture(async |f| {
            let store = &f.store;
            let request = f.request().await?;
            let fail = "CREATE TRIGGER reject_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(IGNORE); END";
            sqlx::query(fail).execute(store.pool()).await?;
            assert!(matches!(f.admit(&request).await, Err(StoreError::Database(_))));
            assert!(matches!(store.registry_pull(&f.session, &request.operation_id).await, Err(StoreError::NotFound)));
            sqlx::query("DROP TRIGGER reject_audit").execute(store.pool()).await?;
            let admission = f.admit(&request).await?;
            assert!(admission.username == "g2-pull-bot" && admission.secret == "test:credential");
            let pending = admission.receipt;
            assert_eq!(json!(pending), json!({"operation_id":request.operation_id,"server_id":"s","repository":SITE,
                "digest":request.digest,"version":request.version,"state":"pending","created_at":pending.created_at,"image_id":null}));
            sqlx::query(fail).execute(store.pool()).await?;
            assert!(matches!(store.finish_registry_pull(&pending, "failed", None).await, Err(StoreError::Database(_))));
            assert!(store.registry_pull(&f.session, &request.operation_id).await? == pending);
            sqlx::query("DROP TRIGGER reject_audit").execute(store.pool()).await?;
            let failed = store.finish_registry_pull(&pending, "failed", None).await?;
            store.finish_registry_pull(&failed, "failed", None).await?;
            let events: Vec<String> = sqlx::query_scalar("SELECT event FROM audit_log WHERE event->>'$.id'=? ORDER BY id")
                .bind(&request.operation_id).fetch_all(store.pool()).await?;
            assert_eq!(events.len(), 2);
            for (entry, (event, receipt)) in events.iter().zip([("registry.pull_admitted",pending), ("registry.pull_failed",failed)]) {
                assert_eq!(serde_json::from_str::<serde_json::Value>(entry).unwrap(), json!({"event":event,"actor":"a","id":request.operation_id,"receipt":receipt}));
            }
            Ok(())
        }).await
    }

    #[tokio::test]
    async fn concurrent_admission_restart_and_conflicting_or_repeated_evidence(
    ) -> Result<(), StoreError> {
        fixture(async |f| {
            let mut first = f.request().await?;
            let second = f.request().await?;
            first.operation_id = f
                .store
                .registries(&f.session)
                .await?
                .last_operation
                .unwrap();
            assert!(matches!(f.admit(&first).await, Err(StoreError::Conflict)));
            first.operation_id = operation();
            let (admitted, request) = match tokio::join!(f.admit(&first), f.admit(&second)) {
                (Ok(a), Err(StoreError::Conflict)) => (a, first),
                (Err(StoreError::Conflict), Ok(a)) => (a, second),
                _ => panic!("expected exactly one handoff"),
            };
            let pending = admitted.receipt;
            f.store.pool.close().await;
            let store = Store::connect(&f.path).await?;
            let receipt = store
                .registry_pull(&f.session, &request.operation_id)
                .await?;
            assert!(receipt == pending);
            store
                .check_registry_target(&f.session, &pending, &f.server, &f.ssh)
                .await?;
            let id = image();
            for (state, value) in [
                ("pending", None),
                ("failed", Some(id.as_str())),
                ("verified", None),
                ("verified", Some("not-an-id")),
            ] {
                assert!(matches!(
                    store.finish_registry_pull(&pending, state, value).await,
                    Err(StoreError::InvalidValue(_))
                ));
            }
            let mut forged = pending.clone();
            forged.version = "f".repeat(64);
            assert!(matches!(
                store
                    .check_registry_target(&f.session, &forged, &f.server, &f.ssh)
                    .await,
                Err(StoreError::Conflict)
            ));
            assert!(matches!(
                store
                    .finish_registry_pull(&forged, "verified", Some(&id))
                    .await,
                Err(StoreError::Conflict)
            ));
            let verified = store
                .finish_registry_pull(&pending, "verified", Some(&id))
                .await?;
            assert_eq!(verified.state, "verified");
            assert_eq!(verified.image_id.as_ref(), Some(&id));
            for original in [&pending, &verified] {
                assert!(
                    store
                        .finish_registry_pull(original, "verified", Some(&id))
                        .await?
                        == verified
                );
                assert!(matches!(
                    store
                        .finish_registry_pull(original, "verified", Some(&request.digest))
                        .await,
                    Err(StoreError::Conflict)
                ));
                assert!(matches!(
                    store.finish_registry_pull(original, "failed", None).await,
                    Err(StoreError::Conflict)
                ));
            }
            assert!(matches!(
                store
                    .admit_registry_pull(&f.session, &request, &f.server, &f.ssh, &f.key)
                    .await,
                Err(StoreError::Conflict)
            ));
            let reuse = RegistryChange::Remove {
                repository: SITE.into(),
                expected_revision: request.revision,
                operation_id: request.operation_id,
            };
            assert!(matches!(
                store.change_registry(&f.session, &reuse, &f.key).await,
                Err(StoreError::Conflict)
            ));
            store.pool.close().await;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn old_pending_survives_history_limit_and_terminal_rows_stay_addressable(
    ) -> Result<(), StoreError> {
        fixture(async |f| {
            let mut request = f.request().await?;
            let pending = f.admit(&request).await?.receipt;
            let store = &f.store;
            sqlx::query("INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                VALUES('t','other','other',22,'runner','deploy','east','ready',1,'other-pin')").execute(store.pool()).await?;
            let ssh = f.key.seal(b"other key", b"server-key:t")?;
            sqlx::query("INSERT INTO server_keys VALUES('t',?)").bind(&ssh).execute(store.pool()).await?;
            let server = store.server("t").await?;
            request.server_id = server.id.clone();
            let mut terminal = Vec::new();
            for _ in 0..21 {
                request.operation_id = operation();
                let next = store.admit_registry_pull(&f.session, &request, &server, &ssh, &f.key).await?.receipt;
                terminal.push(store.finish_registry_pull(&next, "failed", None).await?);
            }
            let history = store.registry_pull_history(&f.session).await?;
            assert_eq!(history.len(), 21);
            assert!(history[0] == pending);
            assert!(history[1..].iter().eq(terminal[1..].iter().rev()));
            assert!(store.registry_pull(&f.session, &terminal[0].operation_id).await? == terminal[0]);
            Ok(())
        }).await
    }
}
