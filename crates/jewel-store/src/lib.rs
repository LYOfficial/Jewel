// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent storage foundations used by Jewel.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use rand::RngCore;
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqlitePool,
};
use std::{path::Path, str::FromStr};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("invalid master key: expected 32 raw bytes encoded as base64")]
    InvalidMasterKey,
    #[error("encryption failed")]
    Encryption,
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}
impl Store {
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref().to_string_lossy();
        let options =
            SqliteConnectOptions::from_str(&format!("sqlite://{path}"))?.create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&pool)
            .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS audit_log (id INTEGER PRIMARY KEY AUTOINCREMENT, event TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&pool).await?;
        Ok(Self { pool })
    }
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
    pub async fn append_audit(&self, event: &str) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO audit_log (event) VALUES (?)")
            .bind(event)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Flush the WAL before an operator copies the database for a backup.
    pub async fn checkpoint(&self) -> Result<(), StoreError> {
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct MasterKey([u8; 32]);
impl MasterKey {
    pub fn from_base64(value: &str) -> Result<Self, StoreError> {
        BASE64
            .decode(value)
            .map_err(|_| StoreError::InvalidMasterKey)?
            .try_into()
            .map(Self)
            .map_err(|_| StoreError::InvalidMasterKey)
    }
    pub fn generate() -> Self {
        let mut key = [0; 32];
        rand::thread_rng().fill_bytes(&mut key);
        Self(key)
    }
    pub fn to_base64(&self) -> String {
        BASE64.encode(self.0)
    }
    pub fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, StoreError> {
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        let mut nonce = [0; 24];
        rand::thread_rng().fill_bytes(&mut nonce);
        let encrypted = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                chacha20poly1305::aead::Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| StoreError::Encryption)?;
        Ok([nonce.as_slice(), encrypted.as_slice()].concat())
    }
    pub fn open(&self, ciphertext: &[u8], aad: &[u8]) -> Result<Vec<u8>, StoreError> {
        if ciphertext.len() < 24 {
            return Err(StoreError::Encryption);
        }
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        cipher
            .decrypt(
                XNonce::from_slice(&ciphertext[..24]),
                chacha20poly1305::aead::Payload {
                    msg: &ciphertext[24..],
                    aad,
                },
            )
            .map_err(|_| StoreError::Encryption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn sqlite_is_repeatable() {
        let path = std::env::temp_dir().join(format!("jewel-store-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await.unwrap();
        store.append_audit("test").await.unwrap();
        drop(store);
        let store = Store::connect(&path).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 1);
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn encryption_round_trip_and_tamper_detection() {
        let key = MasterKey::generate();
        let sealed = key.seal(b"payload", b"repo").unwrap();
        assert_eq!(key.open(&sealed, b"repo").unwrap(), b"payload");
        assert!(key.open(&sealed, b"other").is_err());
        let mut tampered = sealed;
        tampered[24] ^= 1;
        assert!(key.open(&tampered, b"repo").is_err());
    }
}
