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
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .after_release(|connection, _metadata| {
                Box::pin(async move { Ok(connection_can_be_reused(connection).await) })
            })
            .connect_with(options)
            .await?;
        migrations::run(&pool, &database_path).await?;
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
}
