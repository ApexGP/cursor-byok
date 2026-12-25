//! Verified, atomic download and reuse of the tokenizer and embedding matrix.

use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use crate::{Error, Result};

const MODEL_URL: &str =
    "https://huggingface.co/minishlab/potion-code-16M-v2/resolve/main/model.safetensors";
const TOKENIZER_URL: &str =
    "https://huggingface.co/minishlab/potion-code-16M-v2/resolve/main/tokenizer.json";
const MODEL_SHA256: &str = "75cf7a6c2171b230ad19b1e7d8e0b1aee86da5a02af8e7cacedd9921d227623c";
const TOKENIZER_SHA256: &str = "107bbdcbad4bff1d299b7a4c3a2fb17c52890688b7dd0e4c9deab79d3c4f3d45";

static ASSET_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Debug)]
pub struct ModelAssets {
    pub model: PathBuf,
    pub tokenizer: PathBuf,
}

impl ModelAssets {
    pub fn model_path(cache_root: &Path) -> PathBuf {
        cache_root.join("models/potion-code-16M-v2/model.safetensors")
    }

    pub fn ensure(cache_root: &Path) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .build()
            .map_err(|error| Error::ModelAsset(error.to_string()))?;
        Self::ensure_with_client(cache_root, &client)
    }

    pub fn ensure_with_client(
        cache_root: &Path,
        client: &reqwest::blocking::Client,
    ) -> Result<Self> {
        let directory = cache_root.join("models/potion-code-16M-v2");
        fs::create_dir_all(&directory).map_err(|error| Error::io(&directory, error))?;
        let model = Self::model_path(cache_root);
        let tokenizer = directory.join("tokenizer.json");
        ensure_asset(client, &model, MODEL_URL, MODEL_SHA256)?;
        ensure_asset(client, &tokenizer, TOKENIZER_URL, TOKENIZER_SHA256)?;
        Ok(Self { model, tokenizer })
    }
}

fn ensure_asset(
    client: &reqwest::blocking::Client,
    path: &Path,
    url: &str,
    expected: &str,
) -> Result<()> {
    ensure_asset_with(path, url, expected, || {
        let response = client
            .get(url)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|error| Error::ModelAsset(format!("download {url}: {error}")))?;
        response
            .bytes()
            .map(|bytes| bytes.to_vec())
            .map_err(|error| Error::ModelAsset(error.to_string()))
    })
}

fn ensure_asset_with<F>(path: &Path, source_label: &str, expected: &str, fetch: F) -> Result<()>
where
    F: FnOnce() -> Result<Vec<u8>>,
{
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        Some(_) => Path::new("."),
        None => return Err(Error::InvalidRequest("asset path has no parent".into())),
    };
    fs::create_dir_all(parent).map_err(|error| Error::io(parent, error))?;
    let lock = asset_lock(parent, path);
    let _guard = lock.lock();

    if path.is_file() && digest(path)? == expected {
        return Ok(());
    }
    let bytes = fetch()?;
    let actual = hex::encode(Sha256::digest(&bytes));
    if actual != expected {
        return Err(Error::ModelAsset(format!(
            "checksum mismatch for {source_label}: expected {expected}, got {actual}"
        )));
    }
    let mut temporary = tempfile::Builder::new()
        .prefix(".asset-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|error| Error::io(parent, error))?;
    temporary
        .as_file_mut()
        .write_all(&bytes)
        .and_then(|_| temporary.as_file().sync_all())
        .map_err(|error| Error::io(temporary.path(), error))?;
    temporary
        .persist(path)
        .map_err(|error| Error::io(path, error.error))?;
    Ok(())
}

fn asset_lock(parent: &Path, path: &Path) -> Arc<Mutex<()>> {
    let key = parent
        .canonicalize()
        .ok()
        .and_then(|resolved| path.file_name().map(|name| resolved.join(name)))
        .unwrap_or_else(|| path.to_path_buf());
    ASSET_LOCKS
        .lock()
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|error| Error::io(path, error))?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| Error::io(path, error))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex::encode(hash.finalize()))
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Barrier,
        },
        time::Duration,
    };

    use super::*;

    fn sha256_hex(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn concurrent_asset_downloads_are_serialized_single_flight() {
        let dir = tempfile::tempdir().unwrap();
        let target = Arc::new(dir.path().join("model.safetensors"));
        let payload = Arc::new(b"verified-model-payload-bytes".to_vec());
        let expected = Arc::new(sha256_hex(&payload));
        let fetches = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(8));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let target = target.clone();
            let payload = payload.clone();
            let expected = expected.clone();
            let fetches = fetches.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                ensure_asset_with(&target, "test://model", &expected, || {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(25));
                    Ok((*payload).clone())
                })
                .unwrap();
            }));
        }

        for handle in handles {
            handle.join().unwrap();
        }

        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        assert_eq!(fs::read(&*target).unwrap(), *payload);
        let remaining = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(remaining, vec!["model.safetensors"]);
    }

    #[test]
    fn corrupted_target_is_atomically_replaced_and_bad_checksum_leaves_existing_file_intact() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("tokenizer.json");
        let valid = b"{\"version\":\"1.0\"}".to_vec();
        let expected = sha256_hex(&valid);

        fs::write(&target, b"corrupt-stale-bytes").unwrap();
        ensure_asset_with(&target, "test://tokenizer", &expected, || Ok(valid.clone())).unwrap();
        assert_eq!(fs::read(&target).unwrap(), valid);

        let newer_expected = sha256_hex(b"next-version");
        let err = ensure_asset_with(&target, "test://tokenizer", &newer_expected, || {
            Ok(b"tampered-bytes".to_vec())
        })
        .unwrap_err();
        assert!(matches!(err, Error::ModelAsset(_)));
        assert_eq!(fs::read(&target).unwrap(), valid);

        let remaining = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(remaining, vec!["tokenizer.json"]);
    }

    #[test]
    fn failed_download_releases_lock_so_next_caller_can_recover() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("model.safetensors");
        let payload = b"recovered-payload".to_vec();
        let expected = sha256_hex(&payload);

        let first = ensure_asset_with(&target, "test://model", &expected, || {
            Err(Error::ModelAsset("transient network error".into()))
        });
        assert!(matches!(first, Err(Error::ModelAsset(_))));
        assert!(!target.exists());

        ensure_asset_with(&target, "test://model", &expected, || Ok(payload.clone())).unwrap();
        assert_eq!(fs::read(&target).unwrap(), payload);
    }
}
