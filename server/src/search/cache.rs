//! Persists fetched web content and serves it from the existing server.
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use axum::Router;
use parking_lot::RwLock;
use tower_http::services::ServeDir;
use uuid::Uuid;

use crate::{config::managed_data_dir, Error, Result};

const CACHE_ROUTE: &str = "/web-cache";
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebCacheEntry {
    pub url: String,
    pub file_path: String,
    pub size_bytes: i64,
    pub line_count: i64,
}

#[derive(Clone, Default)]
pub struct WebCache {
    inner: Option<Arc<WebCacheInner>>,
}

struct WebCacheInner {
    directory: PathBuf,
    service_addr: RwLock<Option<SocketAddr>>,
}

impl WebCache {
    pub fn managed() -> Result<Self> {
        Self::at(managed_data_dir()?.join("cache").join("web"))
    }

    pub fn at(directory: PathBuf) -> Result<Self> {
        fs::create_dir_all(&directory)?;
        prune_directory(
            &directory,
            SystemTime::now(),
            MAX_FILES,
            MAX_BYTES,
            TTL,
            None,
        );
        Ok(Self {
            inner: Some(Arc::new(WebCacheInner {
                directory,
                service_addr: RwLock::new(None),
            })),
        })
    }

    pub fn set_service_addr(&self, address: SocketAddr) {
        if let Some(inner) = &self.inner {
            *inner.service_addr.write() = Some(local_address(address));
        }
    }

    pub fn service_addr(&self) -> Option<SocketAddr> {
        self.inner
            .as_ref()
            .and_then(|inner| *inner.service_addr.read())
    }

    pub async fn store(&self, content: &str) -> Result<Option<WebCacheEntry>> {
        let Some(inner) = &self.inner else {
            return Ok(None);
        };
        let address = inner.service_addr.read().ok_or_else(|| {
            Error::Config("web cache is unavailable before the server starts listening".into())
        })?;
        let directory = inner.directory.clone();
        let file_name = format!("{}.txt", Uuid::new_v4());
        let path = directory.join(&file_name);
        let file_path = path.to_string_lossy().into_owned();
        let size_bytes = content.len() as i64;
        let line_count = content.lines().count() as i64;
        let bytes = content.as_bytes().to_vec();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            fs::write(&path, bytes)?;
            prune_directory(
                &directory,
                SystemTime::now(),
                MAX_FILES,
                MAX_BYTES,
                TTL,
                Some(&path),
            );
            Ok(())
        })
        .await
        .map_err(|error| Error::Store(format!("web cache write task failed: {error}")))??;
        Ok(Some(WebCacheEntry {
            url: format!("http://{address}{CACHE_ROUTE}/{file_name}"),
            file_path,
            size_bytes,
            line_count,
        }))
    }

    pub fn router(&self) -> Router {
        let Some(inner) = &self.inner else {
            return Router::new();
        };
        Router::new().nest_service(CACHE_ROUTE, ServeDir::new(inner.directory.clone()))
    }

    #[cfg(test)]
    fn directory(&self) -> &std::path::Path {
        &self.inner.as_ref().expect("enabled web cache").directory
    }
}

struct CachedFile {
    path: PathBuf,
    modified: SystemTime,
    size: u64,
}

fn prune_directory(
    directory: &Path,
    now: SystemTime,
    max_files: usize,
    max_bytes: u64,
    ttl: Duration,
    protected: Option<&Path>,
) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(
                directory = %directory.display(),
                %error,
                "failed to read web cache directory for cleanup"
            );
            return;
        }
    };
    let mut retained = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("txt") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let size = metadata.len();
        let is_protected = protected.is_some_and(|keep| keep == path.as_path());
        let expired = now.duration_since(modified).is_ok_and(|age| age >= ttl);
        if expired && !is_protected {
            remove_cached_file(&path);
            continue;
        }
        total_bytes = total_bytes.saturating_add(size);
        retained.push(CachedFile {
            path,
            modified,
            size,
        });
    }
    if retained.len() <= max_files && total_bytes <= max_bytes {
        return;
    }
    retained.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    let mut remaining_files = retained.len();
    for entry in retained {
        if remaining_files <= max_files && total_bytes <= max_bytes {
            break;
        }
        if protected.is_some_and(|keep| keep == entry.path.as_path()) {
            continue;
        }
        if remove_cached_file(&entry.path) {
            remaining_files -= 1;
            total_bytes = total_bytes.saturating_sub(entry.size);
        }
    }
}

fn remove_cached_file(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "failed to evict cached web file");
            false
        }
    }
}

fn local_address(address: SocketAddr) -> SocketAddr {
    match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), address.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), address.port())
        }
        _ => address,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        io::Write,
        path::Path,
        time::{Duration, SystemTime},
    };

    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tempfile::tempdir;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::{prune_directory, WebCache, MAX_FILES, TTL};

    fn write_file_with_mtime(path: &Path, content: &[u8], modified: SystemTime) {
        let mut file = File::create(path).unwrap();
        file.write_all(content).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[tokio::test]
    async fn stores_uuid_named_content_and_serves_it_from_existing_router() {
        let directory = tempdir().unwrap();
        let cache = WebCache::at(directory.path().join("cache").join("web")).unwrap();
        cache.set_service_addr("0.0.0.0:4312".parse().unwrap());

        let entry = cache
            .store("complete fetched content")
            .await
            .unwrap()
            .unwrap();
        let name = entry.url.rsplit('/').next().unwrap();
        let id = name.strip_suffix(".txt").unwrap();
        assert!(Uuid::parse_str(id).is_ok());
        assert_eq!(
            std::fs::read_to_string(cache.directory().join(name)).unwrap(),
            "complete fetched content"
        );
        assert_eq!(entry.url, format!("http://127.0.0.1:4312/web-cache/{name}"));
        assert_eq!(entry.size_bytes, 24);
        assert_eq!(entry.line_count, 1);

        let response = cache
            .router()
            .oneshot(
                Request::get(format!("/web-cache/{name}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX).await.unwrap(),
            "complete fetched content"
        );
    }

    #[test]
    fn evicts_expired_txt_files_on_init_and_preserves_fresh_and_non_txt() {
        let directory = tempdir().unwrap();
        let cache_dir = directory.path().join("cache").join("web");
        fs::create_dir_all(&cache_dir).unwrap();
        let now = SystemTime::now();
        let expired_txt = cache_dir.join("expired.txt");
        let fresh_txt = cache_dir.join("fresh.txt");
        let expired_other = cache_dir.join("notes.json");
        write_file_with_mtime(&expired_txt, b"old", now - TTL - Duration::from_secs(60));
        write_file_with_mtime(&fresh_txt, b"fresh", now - Duration::from_secs(60));
        write_file_with_mtime(&expired_other, b"{}", now - TTL - Duration::from_secs(60));

        let _cache = WebCache::at(cache_dir).unwrap();

        assert!(!expired_txt.exists());
        assert!(fresh_txt.exists());
        assert!(expired_other.exists());
    }

    #[tokio::test]
    async fn evicts_oldest_txt_files_when_store_exceeds_max_files() {
        let directory = tempdir().unwrap();
        let cache_dir = directory.path().join("cache").join("web");
        fs::create_dir_all(&cache_dir).unwrap();
        let now = SystemTime::now();
        for index in 0..MAX_FILES {
            let path = cache_dir.join(format!("seed-{index:03}.txt"));
            let age = Duration::from_secs((MAX_FILES - index + 10) as u64);
            write_file_with_mtime(&path, b"payload", now - age);
        }

        let cache = WebCache::at(cache_dir.clone()).unwrap();
        cache.set_service_addr("127.0.0.1:4312".parse().unwrap());
        let entry = cache.store("newest payload").await.unwrap().unwrap();

        let txt_count = fs::read_dir(&cache_dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("txt"))
            .count();
        assert_eq!(txt_count, MAX_FILES);
        assert!(!cache_dir.join("seed-000.txt").exists());
        assert!(cache_dir.join("seed-001.txt").exists());
        assert!(Path::new(&entry.file_path).exists());
    }

    #[test]
    fn evicts_oldest_txt_files_when_exceeding_max_bytes() {
        let directory = tempdir().unwrap();
        let now = SystemTime::now();
        let oldest = directory.path().join("oldest.txt");
        let middle = directory.path().join("middle.txt");
        let newest = directory.path().join("newest.txt");
        write_file_with_mtime(&oldest, &[b'a'; 50], now - Duration::from_secs(30));
        write_file_with_mtime(&middle, &[b'b'; 50], now - Duration::from_secs(20));
        write_file_with_mtime(&newest, &[b'c'; 50], now - Duration::from_secs(10));

        prune_directory(directory.path(), now, 10, 100, TTL, None);

        assert!(!oldest.exists());
        assert!(middle.exists());
        assert!(newest.exists());
    }
}
