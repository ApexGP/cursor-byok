//! Instance-scoped cache for the last complete merged Cursor `AvailableModels` body.
//!
//! Cursor filters `aiSettings.modelOverrideDisabled` to the IDs present in each
//! successful catalog response. Answering an upstream failure with a local-only
//! catalog makes Cursor silently prune every hidden official model, so this
//! cache persists the last complete merged response across restarts and refuses
//! to serve a partial catalog when no complete response has been observed yet.
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use bytes::Bytes;
use parking_lot::RwLock;

use crate::{config, Error, Result};

const CATALOG_CACHE_DIR: &str = "cache";
const CATALOG_CACHE_FILE: &str = "cursor-available-models.pb";

#[derive(Clone)]
pub struct CatalogCache {
    inner: Arc<Inner>,
}

struct Inner {
    memory: RwLock<Option<Bytes>>,
    path: Option<PathBuf>,
    temp_seq: AtomicU64,
}

impl CatalogCache {
    /// Creates a cache backed by the managed application data directory.
    pub fn managed() -> Result<Self> {
        let path = config::managed_data_dir()?
            .join(CATALOG_CACHE_DIR)
            .join(CATALOG_CACHE_FILE);
        Ok(Self::at(path))
    }

    /// Creates a cache backed by a specific file path.
    pub fn at(path: PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner {
                memory: RwLock::new(None),
                path: Some(path),
                temp_seq: AtomicU64::new(0),
            }),
        }
    }

    /// Creates an in-memory-only cache without disk persistence.
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Inner {
                memory: RwLock::new(None),
                path: None,
                temp_seq: AtomicU64::new(0),
            }),
        }
    }

    /// Records the last complete merged catalog in memory and persists it
    /// atomically when a backing file path is configured.
    pub async fn remember_catalog(&self, body: &Bytes) {
        *self.inner.memory.write() = Some(body.clone());
        let Some(path) = self.inner.path.as_deref() else {
            return;
        };
        let temporary = self.temporary_catalog_path(path);
        if let Err(error) = write_catalog(path, body, &temporary).await {
            tracing::warn!(
                %error,
                path = %path.display(),
                "failed to persist the complete Cursor catalog"
            );
        }
    }

    /// Returns the last complete merged catalog from memory, lazily hydrating
    /// from disk when available.
    pub async fn cached_catalog(&self) -> Option<Bytes> {
        if let Some(body) = self.inner.memory.read().as_ref() {
            return Some(body.clone());
        }
        let path = self.inner.path.as_deref()?;
        match read_catalog(path).await {
            Ok(Some(body)) => {
                tracing::info!(
                    bytes = body.len(),
                    path = %path.display(),
                    "loaded the persisted complete Cursor catalog"
                );
                *self.inner.memory.write() = Some(body.clone());
                Some(body)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "failed to read the persisted Cursor catalog"
                );
                None
            }
        }
    }

    /// Returns the cached complete catalog body or refuses with an error when
    /// no complete catalog is cached.
    pub async fn fallback_catalog(&self) -> Result<Bytes> {
        fallback_catalog_body(self.cached_catalog().await)
    }

    /// Concurrent catalog refreshes each need their own temporary file; a
    /// shared `.tmp` name lets one writer publish another writer's half-written
    /// body.
    fn temporary_catalog_path(&self, path: &Path) -> PathBuf {
        let seq = self.inner.temp_seq.fetch_add(1, Ordering::Relaxed);
        let instance = Arc::as_ptr(&self.inner) as usize;
        path.with_extension(format!("tmp.{}.{instance:x}.{seq}", std::process::id()))
    }
}

pub fn fallback_catalog_body(cached: Option<Bytes>) -> Result<Bytes> {
    match cached {
        Some(body) => {
            tracing::warn!(
                bytes = body.len(),
                "serving the last complete Cursor catalog"
            );
            Ok(body)
        }
        None => Err(missing_catalog_error()),
    }
}

/// Refuses to answer with a partial catalog. Cursor prunes every hidden model
/// missing from a successful response, so the local-only fallback used to lose
/// the user's preferences whenever the first request after a restart failed.
pub fn missing_catalog_error() -> Error {
    tracing::error!(
        "no complete Cursor catalog is cached; refusing to serve a partial catalog that would reset model preferences"
    );
    Error::Protocol(
        "Cursor AvailableModels is unavailable and no complete catalog is cached".into(),
    )
}

async fn read_catalog(path: &Path) -> std::io::Result<Option<Bytes>> {
    match tokio::fs::read(path).await {
        Ok(bytes) if bytes.is_empty() => Ok(None),
        Ok(bytes) => Ok(Some(Bytes::from(bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

async fn write_catalog(path: &Path, body: &Bytes, temporary: &Path) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "catalog cache path has no parent directory",
        )
    })?;
    tokio::fs::create_dir_all(parent).await?;
    if let Err(error) = tokio::fs::write(temporary, body).await {
        let _ = tokio::fs::remove_file(temporary).await;
        return Err(error);
    }
    if let Err(error) = tokio::fs::rename(temporary, path).await {
        let _ = tokio::fs::remove_file(temporary).await;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_memory_cache_isolates_instances_and_refuses_partial_fallback_when_empty() {
        let first = CatalogCache::in_memory();
        let second = CatalogCache::in_memory();
        assert_eq!(first.cached_catalog().await, None);
        assert!(first.fallback_catalog().await.is_err());

        let body = Bytes::from_static(b"official+local");
        first.remember_catalog(&body).await;
        assert_eq!(first.cached_catalog().await, Some(body.clone()));
        assert_eq!(first.fallback_catalog().await.unwrap(), body);
        assert_eq!(second.cached_catalog().await, None);
        assert!(second.fallback_catalog().await.is_err());
    }

    #[tokio::test]
    async fn persisted_catalog_round_trips_across_instances() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join(CATALOG_CACHE_DIR)
            .join(CATALOG_CACHE_FILE);
        let body = Bytes::from_static(b"official+local-v1");

        let writer = CatalogCache::at(path.clone());
        writer.remember_catalog(&body).await;

        let reader = CatalogCache::at(path.clone());
        assert_eq!(reader.cached_catalog().await, Some(body.clone()));
        assert_eq!(reader.fallback_catalog().await.unwrap(), body);

        // Overwrite with newer body and verify atomic replacement across instances.
        let updated = Bytes::from_static(b"official+local-v2");
        writer.remember_catalog(&updated).await;
        let fresh_reader = CatalogCache::at(path);
        assert_eq!(fresh_reader.cached_catalog().await, Some(updated));
    }

    #[tokio::test]
    async fn missing_or_empty_persisted_catalog_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        let missing = CatalogCache::at(directory.path().join("missing.pb"));
        assert_eq!(missing.cached_catalog().await, None);
        assert!(missing.fallback_catalog().await.is_err());

        let empty_path = directory.path().join("empty.pb");
        tokio::fs::write(&empty_path, b"").await.unwrap();
        let empty = CatalogCache::at(empty_path);
        assert_eq!(empty.cached_catalog().await, None);
        assert!(empty.fallback_catalog().await.is_err());
    }

    #[test]
    fn temporary_paths_are_unique_and_include_pid() {
        let cache = CatalogCache::at(PathBuf::from("/tmp/catalog.pb"));
        let other = CatalogCache::at(PathBuf::from("/tmp/catalog.pb"));
        let first = cache.temporary_catalog_path(Path::new("/tmp/catalog.pb"));
        let second = cache.temporary_catalog_path(Path::new("/tmp/catalog.pb"));
        let from_other = other.temporary_catalog_path(Path::new("/tmp/catalog.pb"));

        assert_ne!(first, second);
        assert_ne!(first, from_other);
        let pid = std::process::id().to_string();
        for candidate in [&first, &second, &from_other] {
            assert!(candidate
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(&pid)));
        }
    }

    #[test]
    fn fallback_body_prefers_cached_and_errors_without_cache() {
        let cached = Bytes::from_static(b"official+local");
        assert_eq!(fallback_catalog_body(Some(cached.clone())).unwrap(), cached);
        assert!(fallback_catalog_body(None).is_err());
    }
}
