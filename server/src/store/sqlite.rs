//! Initializes and configures SQLite storage.
use std::{path::PathBuf, str::FromStr, time::Duration};

use sqlx::{
    sqlite::{
        SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePoolOptions,
        SqliteSynchronous,
    },
    Connection, SqlitePool,
};

use crate::Result;

use super::{migrations, writer::WriteCoordinator};

#[derive(Clone)]
pub struct Store {
    pub(crate) pool: SqlitePool,
    pub(crate) writes: WriteCoordinator,
    /// On-disk path used by diagnostics to open a dedicated read-only connection.
    pub(crate) database_path: PathBuf,
}

impl Store {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        let database_path = options.get_filename().to_owned();
        let pool = if is_in_memory_database(database_url, &database_path) {
            // An unshared `:memory:` database is bound to one connection;
            // opening a second pooled connection creates an empty database.
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .after_release(|connection, _metadata| {
                    Box::pin(async move { Ok(connection_can_be_reused(connection).await) })
                })
                .connect_with(options)
                .await?;
            migrations::run(&pool, &database_path).await?;
            pool
        } else {
            // Run migrations on a dedicated single connection before opening
            // the runtime pool. With async `after_release` on a shared pool,
            // `log_sqlite_state` can open a second connection mid-migration
            // that caches a pre-migration SQLite schema (for example missing
            // newly created indexes during `EXPLAIN QUERY PLAN`).
            let migration_pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options.clone())
                .await?;
            migrations::run(&migration_pool, &database_path).await?;
            migration_pool.close().await;
            SqlitePoolOptions::new()
                .max_connections(8)
                .after_release(|connection, _metadata| {
                    Box::pin(async move { Ok(connection_can_be_reused(connection).await) })
                })
                .connect_with(options)
                .await?
        };
        Ok(Self {
            pool,
            writes: WriteCoordinator::default(),
            database_path,
        })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn is_in_memory_database(database_url: &str, database_path: &std::path::Path) -> bool {
    database_path == std::path::Path::new(":memory:")
        || database_url.contains(":memory:")
        || database_url.contains("mode=memory")
}

/// A cancelled turn can return a pooled connection while sqlx still tracks an
/// open transaction. Reusing it makes the next `begin_with` fail with
/// "non-zero transaction depth" and leaves the write lock held. Roll back if
/// possible; if the tracked depth does not clear, close the connection instead
/// of returning it to the pool.
async fn connection_can_be_reused(connection: &mut SqliteConnection) -> bool {
    if !connection.is_in_transaction() {
        return true;
    }
    if sqlx::query("ROLLBACK")
        .execute(&mut *connection)
        .await
        .is_ok()
        && !connection.is_in_transaction()
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_clean_connection_is_reused() {
        let mut connection = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        assert!(connection_can_be_reused(&mut connection).await);
    }

    #[tokio::test]
    async fn a_leaked_transaction_is_not_reused() {
        let mut connection = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        let mut transaction = connection.begin().await.unwrap();
        assert!(!connection_can_be_reused(&mut transaction).await);
        let _ = transaction.rollback().await;
    }

    #[tokio::test]
    async fn file_store_opens_runtime_pool_after_migrations_finish() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("fresh.db").display());
        let store = Store::connect(&url).await.unwrap();
        // Every connection acquired from the runtime pool must observe the
        // post-migration schema immediately, including index metadata used by
        // `EXPLAIN QUERY PLAN`.
        let mut connections = Vec::new();
        for _ in 0..4 {
            connections.push(store.pool().acquire().await.unwrap());
        }
        for connection in &mut connections {
            let plan: Vec<String> = sqlx::query(
                "EXPLAIN QUERY PLAN
                 SELECT usage_json, message_count FROM llm_calls
                 WHERE conversation_id = ?
                   AND json_extract(usage_json, '$.context_input_tokens') IS NOT NULL
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT 1",
            )
            .bind("conversation")
            .fetch_all(&mut **connection)
            .await
            .unwrap()
            .into_iter()
            .map(|row| sqlx::Row::get::<String, _>(&row, "detail"))
            .collect();
            let plan = plan.join("\n");
            assert!(
                plan.contains("USING INDEX llm_calls_conversation"),
                "expected post-migration index on every pooled connection, got:\n{plan}"
            );
            assert!(
                !plan.contains("TEMP B-TREE"),
                "unexpected temporary B-tree sort:\n{plan}"
            );
        }
    }
}
