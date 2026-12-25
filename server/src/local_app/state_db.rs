//! Single repository for reading, backing up, and atomically updating Cursor's
//! `state.vscdb` SQLite store.

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use sqlx::{sqlite::SqliteConnectOptions, Connection, Row, SqliteConnection};
use tokio::sync::{Mutex, MutexGuard};

use crate::Result;

pub(crate) const APP_USER_KEY: &str =
    "src.vs.platform.reactivestorage.browser.reactiveStorageServiceImpl.persistentStorage.applicationUser";
pub(crate) const ACCESS_TOKEN_KEY: &str = "cursorAuth/accessToken";
pub(crate) const STATSIG_BOOTSTRAP_KEY: &str = "workbench.experiments.statsigBootstrap";
pub(crate) const CURSOR_SERVER_CONFIG_KEY: &str = "cursorai/serverConfig";
pub(crate) const COMPOSER_PREFIX: &str = "composerData:";
pub(crate) const BACKUP_EXTENSION: &str = "vscdb.cursor-byok.bak";

const WRITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Process-wide async write lock serializing every mutation of Cursor's
/// `state.vscdb` (account injection, catalog sync, composer repairs, statsig,
/// and server-config patches).
static WRITE_LOCK: Mutex<()> = Mutex::const_new(());

/// Repository entry point for Cursor's `state.vscdb`.
pub(crate) struct CursorStateDb;

impl CursorStateDb {
    /// Opens `state.vscdb` strictly read-only without creating missing files.
    pub(crate) async fn open_read_only(path: &Path, timeout: Duration) -> Result<ReadOnlyStateDb> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(timeout)
            .pragma("query_only", "true");
        let connection = SqliteConnection::connect_with(&options).await?;
        Ok(ReadOnlyStateDb { connection })
    }

    /// Acquires the process-wide write lock and opens a single SQLite
    /// connection for reading and staging atomic updates.
    pub(crate) async fn write_session(
        path: &Path,
        create_if_missing: bool,
    ) -> Result<StateDbWriteSession> {
        let lock = WRITE_LOCK.lock().await;
        if create_if_missing {
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }
        let existed_before_open = tokio::fs::try_exists(path).await.unwrap_or(false);
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(create_if_missing)
            .busy_timeout(WRITE_BUSY_TIMEOUT);
        let connection = SqliteConnection::connect_with(&options).await?;
        Ok(StateDbWriteSession {
            _lock: lock,
            path: path.to_path_buf(),
            existed_before_open,
            connection,
            item_upserts: Vec::new(),
            cursor_disk_kv_updates: Vec::new(),
        })
    }

    /// Returns the age in milliseconds of the newest `state.vscdb.cursor-byok.bak*`
    /// sibling next to `path`, using async directory reads.
    pub(crate) async fn backup_age_ms(path: &Path) -> Option<i64> {
        let name = path.file_name()?.to_string_lossy();
        let parent = path.parent()?;
        let mut entries = tokio::fs::read_dir(parent).await.ok()?;
        let mut newest = None;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if !file_name.starts_with(name.as_ref()) || !file_name.contains(".cursor-byok.bak") {
                continue;
            }
            let Ok(modified) = entry
                .metadata()
                .await
                .and_then(|metadata| metadata.modified())
            else {
                continue;
            };
            let age = SystemTime::now()
                .duration_since(modified)
                .map(|elapsed| elapsed.as_millis() as i64)
                .unwrap_or(0);
            newest = Some(newest.map_or(age, |current: i64| current.min(age)));
        }
        newest
    }
}

/// Read-only handle to Cursor's `state.vscdb`.
pub(crate) struct ReadOnlyStateDb {
    connection: SqliteConnection,
}

impl ReadOnlyStateDb {
    pub(crate) async fn get_item(&mut self, key: &str) -> Result<Option<String>> {
        let value = sqlx::query_scalar::<_, Option<String>>(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?",
        )
        .bind(key)
        .fetch_optional(&mut self.connection)
        .await?;
        Ok(value.flatten())
    }

    pub(crate) async fn get_cursor_disk_kv(&mut self, key: &str) -> Result<Option<String>> {
        let value = sqlx::query_scalar::<_, Option<String>>(
            "SELECT CAST(value AS TEXT) FROM cursorDiskKV WHERE key = ?",
        )
        .bind(key)
        .fetch_optional(&mut self.connection)
        .await?;
        Ok(value.flatten())
    }
}

/// Exclusive single-connection write session over Cursor's `state.vscdb`.
///
/// Reads inspect the store without issuing any DDL or writes. When `commit()`
/// sees staged changes, it takes a single async backup (main database plus
/// `-wal`/`-shm` sidecars) before executing all `ItemTable` upserts and
/// `cursorDiskKV` updates inside one transaction. Empty change sets neither
/// write to SQLite nor create a backup.
pub(crate) struct StateDbWriteSession {
    _lock: MutexGuard<'static, ()>,
    path: PathBuf,
    existed_before_open: bool,
    connection: SqliteConnection,
    item_upserts: Vec<(String, String)>,
    cursor_disk_kv_updates: Vec<(String, String)>,
}

impl StateDbWriteSession {
    pub(crate) async fn table_exists(&mut self, table: &str) -> Result<bool> {
        let found: Option<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?")
                .bind(table)
                .fetch_optional(&mut self.connection)
                .await?;
        Ok(found.is_some())
    }

    pub(crate) async fn get_item(&mut self, key: &str) -> Result<Option<String>> {
        if !self.table_exists("ItemTable").await? {
            return Ok(None);
        }
        let value = sqlx::query_scalar::<_, Option<String>>(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?",
        )
        .bind(key)
        .fetch_optional(&mut self.connection)
        .await?;
        Ok(value.flatten())
    }

    pub(crate) async fn list_cursor_disk_kv_by_prefix(
        &mut self,
        prefix: &str,
    ) -> Result<Vec<(String, String)>> {
        if !self.table_exists("cursorDiskKV").await? {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT key, CAST(value AS TEXT) AS value FROM cursorDiskKV WHERE key LIKE ?",
        )
        .bind(format!("{prefix}%"))
        .fetch_all(&mut self.connection)
        .await?;
        let mut results = Vec::with_capacity(rows.len());
        for row in rows {
            let key: String = row.try_get("key")?;
            let value: Option<String> = row.try_get("value")?;
            if let Some(value) = value {
                results.push((key, value));
            }
        }
        Ok(results)
    }

    pub(crate) fn stage_item_upsert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.item_upserts.push((key.into(), value.into()));
    }

    pub(crate) fn stage_cursor_disk_kv_update(
        &mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) {
        self.cursor_disk_kv_updates.push((key.into(), value.into()));
    }

    pub(crate) fn has_changes(&self) -> bool {
        !self.item_upserts.is_empty() || !self.cursor_disk_kv_updates.is_empty()
    }

    /// Backs up the database once (when pre-existing) and commits all staged
    /// writes inside a single transaction. Returns `Ok(true)` if any row was
    /// written, or `Ok(false)` if the change set was empty.
    pub(crate) async fn commit(mut self) -> Result<bool> {
        if !self.has_changes() {
            return Ok(false);
        }
        if self.existed_before_open {
            backup_async(&self.path).await?;
        }
        let mut transaction = self.connection.begin().await?;
        if !self.item_upserts.is_empty() {
            sqlx::query(
                "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
            )
            .execute(&mut *transaction)
            .await?;
            for (key, value) in &self.item_upserts {
                sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
                    .bind(key)
                    .bind(value)
                    .execute(&mut *transaction)
                    .await?;
            }
        }
        for (key, value) in &self.cursor_disk_kv_updates {
            sqlx::query("UPDATE cursorDiskKV SET value = ? WHERE key = ?")
                .bind(value)
                .bind(key)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(true)
    }
}

pub(crate) fn backup_path(path: &Path) -> PathBuf {
    path.with_extension(BACKUP_EXTENSION)
}

pub(crate) fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

async fn backup_async(path: &Path) -> Result<PathBuf> {
    let backup = backup_path(path);
    tokio::fs::copy(path, &backup).await?;
    for suffix in ["-wal", "-shm"] {
        let source = sidecar_path(path, suffix);
        let target = sidecar_path(&backup, suffix);
        if tokio::fs::try_exists(&source).await? {
            tokio::fs::copy(&source, &target).await?;
        } else if tokio::fs::try_exists(&target).await? {
            let _ = tokio::fs::remove_file(&target).await;
        }
    }
    Ok(backup)
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;

    pub(crate) async fn create_empty_db(path: &Path) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        SqliteConnection::connect_with(&options).await.unwrap();
    }

    pub(crate) async fn seed_item(path: &Path, key: &str, value: &str) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
            .bind(key)
            .bind(value)
            .execute(&mut connection)
            .await
            .unwrap();
    }

    pub(crate) async fn delete_item(path: &Path, key: &str) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query("DELETE FROM ItemTable WHERE key = ?")
            .bind(key)
            .execute(&mut connection)
            .await
            .unwrap();
    }

    pub(crate) async fn read_item(path: &Path, key: &str) -> String {
        let mut db = CursorStateDb::open_read_only(path, Duration::from_secs(1))
            .await
            .unwrap();
        db.get_item(key).await.unwrap().expect("expected item row")
    }

    pub(crate) async fn seed_cursor_disk_kv(path: &Path, rows: &[(&str, &str)]) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        for (key, value) in rows {
            sqlx::query("INSERT OR REPLACE INTO cursorDiskKV(key, value) VALUES(?, ?)")
                .bind(key)
                .bind(value)
                .execute(&mut connection)
                .await
                .unwrap();
        }
    }

    pub(crate) async fn read_cursor_disk_kv(path: &Path, key: &str) -> String {
        let mut db = CursorStateDb::open_read_only(path, Duration::from_secs(1))
            .await
            .unwrap();
        db.get_cursor_disk_kv(key)
            .await
            .unwrap()
            .expect("expected cursorDiskKV row")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use tokio::sync::Notify;

    use super::{test_helpers::*, *};

    #[tokio::test]
    async fn single_transaction_commits_multiple_item_and_composer_keys_with_one_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        seed_item(&path, "k1", "old-1").await;
        seed_cursor_disk_kv(&path, &[("composerData:1", r#"{"status":"completed"}"#)]).await;

        let mut session = CursorStateDb::write_session(&path, false).await.unwrap();
        assert_eq!(
            session.get_item("k1").await.unwrap().as_deref(),
            Some("old-1")
        );
        session.stage_item_upsert("k1", "new-1");
        session.stage_item_upsert("k2", "new-2");
        session.stage_cursor_disk_kv_update("composerData:1", r#"{"status":"repaired"}"#);
        assert!(session.commit().await.unwrap());

        assert_eq!(read_item(&path, "k1").await, "new-1");
        assert_eq!(read_item(&path, "k2").await, "new-2");
        assert_eq!(
            read_cursor_disk_kv(&path, "composerData:1").await,
            r#"{"status":"repaired"}"#
        );

        let backup = backup_path(&path);
        assert!(backup.exists());
        assert_eq!(read_item(&backup, "k1").await, "old-1");
        assert_eq!(
            read_cursor_disk_kv(&backup, "composerData:1").await,
            r#"{"status":"completed"}"#
        );
        assert!(CursorStateDb::backup_age_ms(&path)
            .await
            .is_some_and(|age| age >= 0));
    }

    #[tokio::test]
    async fn empty_change_set_skips_write_and_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        seed_item(&path, "k1", "unchanged").await;

        let session = CursorStateDb::write_session(&path, false).await.unwrap();
        assert!(!session.has_changes());
        assert!(!session.commit().await.unwrap());

        assert!(!backup_path(&path).exists());
        assert_eq!(read_item(&path, "k1").await, "unchanged");
    }

    #[tokio::test]
    async fn failed_backup_aborts_before_mutating_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        seed_item(&path, "k1", "original").await;
        std::fs::create_dir(backup_path(&path)).unwrap();

        let mut session = CursorStateDb::write_session(&path, false).await.unwrap();
        session.stage_item_upsert("k1", "mutated");
        assert!(session.commit().await.is_err());

        assert_eq!(read_item(&path, "k1").await, "original");
    }

    #[tokio::test]
    async fn concurrent_write_sessions_are_serialized_by_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        seed_item(&path, "counter", "0").await;

        let events = Arc::new(StdMutex::new(Vec::<&'static str>::new()));
        let first_acquired = Arc::new(Notify::new());

        let first_path = path.clone();
        let first_events = events.clone();
        let first_notify = first_acquired.clone();
        let first = tokio::spawn(async move {
            let mut session = CursorStateDb::write_session(&first_path, false)
                .await
                .unwrap();
            first_events.lock().unwrap().push("first_enter");
            first_notify.notify_one();
            tokio::time::sleep(Duration::from_millis(50)).await;
            session.stage_item_upsert("counter", "1");
            first_events.lock().unwrap().push("first_commit");
            session.commit().await.unwrap();
        });

        let second_path = path.clone();
        let second_events = events.clone();
        let second = tokio::spawn(async move {
            first_acquired.notified().await;
            let mut session = CursorStateDb::write_session(&second_path, false)
                .await
                .unwrap();
            second_events.lock().unwrap().push("second_enter");
            assert_eq!(
                session.get_item("counter").await.unwrap().as_deref(),
                Some("1")
            );
            session.stage_item_upsert("counter", "2");
            session.commit().await.unwrap();
        });

        first.await.unwrap();
        second.await.unwrap();

        assert_eq!(
            *events.lock().unwrap(),
            vec!["first_enter", "first_commit", "second_enter"]
        );
        assert_eq!(read_item(&path, "counter").await, "2");
    }
}
