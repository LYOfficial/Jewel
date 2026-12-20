// SPDX-License-Identifier: GPL-3.0-or-later
use super::StoreError;
use sqlx::{Connection, SqliteConnection, SqlitePool};

const HOSTS: &str = "CREATE TABLE proxy_hosts (
    hostname TEXT PRIMARY KEY COLLATE NOCASE, deployment_id TEXT NOT NULL REFERENCES deployments(id),
    port INTEGER NOT NULL CHECK(port BETWEEN 1024 AND 65535),
    source TEXT NOT NULL CHECK(source IN ('none','acme-http01','acme-dns01','custom')),
    enabled INTEGER NOT NULL DEFAULT 1, expires INTEGER, certificate BLOB,
    retry_at INTEGER NOT NULL DEFAULT 0, failures INTEGER NOT NULL DEFAULT 0,
    last_error TEXT, generation TEXT NOT NULL UNIQUE)";

#[derive(PartialEq)]
enum Schema {
    Missing,
    Legacy,
    Current,
}

async fn schema(db: &mut SqliteConnection) -> Result<Schema, StoreError> {
    let sql: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type='table' AND name='proxy_hosts'",
    )
    .fetch_optional(db)
    .await?;
    let Some(sql) = sql else {
        return Ok(Schema::Missing);
    };
    // Only rebuild the shipped table. Never silently discard extra constraints
    // or columns from an unrecognized schema. SQLite strips IF NOT EXISTS.
    let compact = |sql: &str| sql.split_ascii_whitespace().collect::<String>();
    let actual = compact(&sql);
    let current = compact(HOSTS);
    if actual == current {
        Ok(Schema::Current)
    } else if actual == current.replace("'acme-dns01',", "") {
        Ok(Schema::Legacy)
    } else {
        Err(StoreError::InvalidValue("unexpected proxy schema".into()))
    }
}

async fn rebuild(db: &mut SqliteConnection) -> Result<(), StoreError> {
    // Preserve the order of table-owned objects. Views, foreign keys and
    // triggers owned by other tables keep referring to the original name.
    let objects: Vec<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE tbl_name='proxy_hosts' AND type IN ('index','trigger')
         AND sql IS NOT NULL ORDER BY rowid",
    )
    .fetch_all(&mut *db)
    .await?;
    sqlx::query("ALTER TABLE proxy_hosts RENAME TO proxy_hosts_before_dns01")
        .execute(&mut *db)
        .await?;
    sqlx::query(HOSTS).execute(&mut *db).await?;
    sqlx::raw_sql(
        "INSERT INTO proxy_hosts(rowid,hostname,deployment_id,port,source,enabled,expires,certificate,retry_at,failures,last_error,generation)
         SELECT rowid,* FROM proxy_hosts_before_dns01;
         DROP TABLE proxy_hosts_before_dns01;",
    ).execute(&mut *db).await?;
    for ddl in objects {
        // Replay only SQLite's own index/trigger definitions, verbatim.
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&mut *db)
            .await?;
    }
    if sqlx::query("PRAGMA foreign_key_check")
        .fetch_optional(db)
        .await?
        .is_some()
    {
        return Err(StoreError::InvalidValue(
            "proxy migration foreign keys".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    let mut db = pool.acquire().await?;
    let migrating = schema(&mut db).await? == Schema::Legacy;
    if migrating {
        // These settings must never leak back into the pool, even on cancellation.
        db.close_on_drop();
        sqlx::raw_sql("PRAGMA foreign_keys=OFF; PRAGMA legacy_alter_table=ON;")
            .execute(&mut *db)
            .await?;
    }
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    match schema(&mut tx).await? {
        Schema::Missing => {
            sqlx::query(HOSTS).execute(&mut *tx).await?;
        }
        Schema::Legacy if migrating => rebuild(&mut tx).await?,
        Schema::Legacy => return Err(StoreError::Conflict),
        Schema::Current => {}
    }
    // The cleanup record must survive revocation, deletion and reassignment.
    sqlx::raw_sql("CREATE VIEW IF NOT EXISTS current_proxy_targets AS SELECT d.* FROM deployments d
        JOIN run_releases b ON b.deployment_id=d.id AND b.phase='finished' AND b.server_id=d.server_id
        JOIN servers s ON s.id=d.server_id WHERE d.state='succeeded' AND d.health='healthy'
        AND s.status='ready' AND s.role='deploy' AND s.host_key_confirmed=1
        AND NOT EXISTS (SELECT 1 FROM deployments newer WHERE newer.server_id=d.server_id AND newer.rowid>d.rowid AND newer.state='succeeded');
        CREATE TABLE IF NOT EXISTS acme_accounts (directory TEXT PRIMARY KEY, credentials BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS acme_dns_challenge (
            slot INTEGER PRIMARY KEY CHECK(slot=1), hostname TEXT NOT NULL,
            zone_id TEXT NOT NULL CHECK(length(zone_id)=32),
            operation TEXT NOT NULL CHECK(length(operation)=36),
            value TEXT NOT NULL CHECK(length(value)=43),
            started INTEGER NOT NULL DEFAULT (unixepoch()));")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
