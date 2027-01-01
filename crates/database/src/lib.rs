use jesinia_application::*;
use jesinia_domain::*;
use sqlx::{
    SqlitePool,
    migrate::Migrate,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::{path::Path, time::Duration};
mod capture_recovery;
mod library;
mod meeting_assistance;
mod meetings;
mod runs;
mod settings;
mod speakers;
mod transcript_cleanup;

#[derive(Clone)]
pub struct SqliteStore {
    pool: SqlitePool,
}
impl SqliteStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}
pub async fn create_empty(path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "database already exists",
        )
        .into());
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    drop(file);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(false)
                .pragma("application_id", APPLICATION_ID.to_string()),
        )
        .await?;
    pool.close().await;
    Ok(())
}
pub async fn open_existing(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    check_ownership(path).await?;
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
}
async fn raw_read_only(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(5));
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
}
const APPLICATION_ID: i64 = 0x504b5431;

/// Inspect ownership before opening a writable connection or enabling WAL.
/// A zero marker is accepted only for databases created by the exact initial migration.
async fn check_ownership(path: &Path) -> Result<(), sqlx::Error> {
    let pool = raw_read_only(path).await?;
    let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&pool)
        .await?;
    let mut owned = marker == APPLICATION_ID;
    if marker == 0 {
        let has_migrations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name='_sqlx_migrations'",
        )
        .fetch_one(&pool)
        .await?;
        if has_migrations == 1 {
            let checksum: Option<Vec<u8>> = sqlx::query_scalar(
                "SELECT checksum FROM _sqlx_migrations WHERE version=1 AND success=1",
            )
            .fetch_optional(&pool)
            .await?;
            let migrations = sqlx::migrate!("./migrations");
            owned = checksum.as_deref() == migrations.iter().next().map(|m| m.checksum.as_ref());
        }
    }
    pool.close().await;
    if !owned {
        return Err(sqlx::Error::Protocol("refusing foreign database: expected a Jesinia database; use meetings import-source-db for MacParakeet".into()));
    }
    Ok(())
}
pub async fn open_read_only(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    check_ownership(path).await?;
    raw_read_only(path).await
}

#[derive(Debug)]
pub enum LibrarySchema {
    Missing,
    NeedsMigration,
    Ready,
}

pub async fn library_schema(path: &Path) -> Result<LibrarySchema, sqlx::Error> {
    if !path.try_exists()? {
        return Ok(LibrarySchema::Missing);
    }
    let pool = open_read_only(path).await?;
    let mut connection = pool.acquire().await?;
    // Introspection only. A newly created library has no migrations table yet.
    let has_migrations: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='_sqlx_migrations')",
    )
    .fetch_one(&mut *connection)
    .await?;
    if !has_migrations {
        return Ok(LibrarySchema::NeedsMigration);
    }
    if let Some(version) = connection.dirty_version().await? {
        return Err(sqlx::Error::Protocol(format!(
            "The library has an incomplete migration at version {version}"
        )));
    }
    let applied = connection.list_applied_migrations().await?;
    let migrations = sqlx::migrate!("./migrations");
    if applied.len() > migrations.iter().len() {
        return Err(sqlx::Error::Protocol(
            "This library needs a newer version of Jesinia".into(),
        ));
    }
    for (migration, expected) in applied.iter().zip(migrations.iter()) {
        if migration.version != expected.version || migration.checksum != expected.checksum {
            return Err(sqlx::Error::Protocol(format!(
                "The installed app does not recognize library migration {}",
                migration.version
            )));
        }
    }
    if applied.len() < migrations.iter().len() {
        Ok(LibrarySchema::NeedsMigration)
    } else {
        Ok(LibrarySchema::Ready)
    }
}

#[cfg(test)]
mod startup_schema_tests {
    use super::*;

    #[tokio::test]
    async fn setup_check_leaves_missing_and_unmigrated_libraries_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("jesinia.db");
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::Missing
        ));
        assert!(!path.exists());
        create_empty(&path).await.unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::NeedsMigration
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        migrate(&path).await.unwrap();
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::Ready
        ));

        let pool = open_existing(&path).await.unwrap();
        sqlx::query(
            "INSERT INTO _sqlx_migrations VALUES (999, 'future', CURRENT_TIMESTAMP, 1, X'00', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        assert!(
            library_schema(&path)
                .await
                .unwrap_err()
                .to_string()
                .contains("newer version")
        );
    }
}
pub async fn migrate(path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let pool = open_existing(path).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    sqlx::query(&format!("PRAGMA application_id={APPLICATION_ID}"))
        .execute(&pool)
        .await?;
    pool.close().await;
    Ok(())
}
pub async fn verify(
    path: &Path,
) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
    let pool = open_read_only(path).await?;
    // Operational introspection exception: PRAGMA/schema information is not application SQL.
    let integrity: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(&pool)
        .await?;
    let version: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(version),0) FROM _sqlx_migrations WHERE success=1")
            .fetch_one(&pool)
            .await?;
    let sqlite_version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(&pool)
        .await?;
    pool.close().await;
    Ok(
        serde_json::json!({"integrity":integrity,"schema_version":version,"sqlite_version":sqlite_version,"read_only":true}),
    )
}
fn encode<T: serde::Serialize>(value: &T) -> Result<String, PersistenceError> {
    serde_json::to_string(value).map_err(PersistenceError::new)
}
fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, PersistenceError> {
    serde_json::from_str(value).map_err(PersistenceError::new)
}

mod source;
pub use source::MacParakeetCatalog;

mod storage;

pub mod cleanup;

mod analysis;
