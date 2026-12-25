//! Corruption-resistant bincode snapshot loading and atomic replacement.

use std::{fs, io::Write, path::Path};

use crate::{
    index::{IndexSnapshot, LoadedIndex},
    Error, Result,
};

pub fn load_snapshot(path: &Path) -> Result<Option<IndexSnapshot>> {
    let Some(snapshot) = load::<IndexSnapshot>(path)? else {
        return Ok(None);
    };
    snapshot.validate()?;
    Ok(Some(snapshot))
}

pub fn save_snapshot(path: &Path, snapshot: &IndexSnapshot) -> Result<()> {
    snapshot.validate()?;
    save(path, snapshot)
}

pub fn load_runtime(path: &Path) -> Result<Option<LoadedIndex>> {
    let Some(runtime) = load::<LoadedIndex>(path)? else {
        return Ok(None);
    };
    runtime.validate()?;
    Ok(Some(runtime))
}

pub fn save_runtime(path: &Path, runtime: &LoadedIndex) -> Result<()> {
    runtime.validate()?;
    save(path, runtime)
}

fn load<T>(path: &Path) -> Result<Option<T>>
where
    T: serde::de::DeserializeOwned,
{
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|error| Error::io(path, error))?;
    let (value, consumed): (T, usize) =
        bincode::serde::decode_from_slice(&bytes, bincode::config::standard())
            .map_err(|error| Error::CorruptIndex(error.to_string()))?;
    if consumed != bytes.len() {
        return Err(Error::CorruptIndex("cache has trailing bytes".into()));
    }
    Ok(Some(value))
}

fn save<T>(path: &Path, value: &T) -> Result<()>
where
    T: serde::Serialize,
{
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        Some(_) => Path::new("."),
        None => return Err(Error::InvalidRequest("snapshot path has no parent".into())),
    };
    fs::create_dir_all(parent).map_err(|error| Error::io(parent, error))?;
    let bytes = bincode::serde::encode_to_vec(value, bincode::config::standard())
        .map_err(|error| Error::Serialization(error.to_string()))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".cache-")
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

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Barrier,
    };

    use crate::{
        config::INDEX_FORMAT_VERSION, index::IndexedFile, source::FileStamp, Chunk, ContentType,
    };

    use super::*;

    fn snapshot_with_identity(identity: &str) -> IndexSnapshot {
        IndexSnapshot {
            format_version: INDEX_FORMAT_VERSION,
            source_identity: identity.into(),
            model_id: "test-model".into(),
            dimensions: 2,
            desired_chunk_bytes: 128,
            content: vec![ContentType::Code],
            files: vec![IndexedFile {
                path: "src/lib.rs".into(),
                stamp: FileStamp {
                    modified_ns: 1,
                    size: 4,
                },
                content_type: ContentType::Code,
                chunks: vec![Chunk {
                    file_path: "src/lib.rs".into(),
                    start_line: 1,
                    end_line: 1,
                    language: Some("rust".into()),
                    content: "code".into(),
                }],
                definitions: Vec::new(),
                lexical_documents: vec![crate::index::lexical_document("code")],
                vectors: vec![127, 0],
            }],
        }
    }

    fn snapshot() -> IndexSnapshot {
        snapshot_with_identity("source")
    }

    #[test]
    fn snapshots_round_trip_and_reject_trailing_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/index.bin");
        save_snapshot(&path, &snapshot()).unwrap();
        let loaded = load_snapshot(&path).unwrap().unwrap();
        assert!(loaded.files[0].chunks[0].content.is_empty());
        let mut bytes = fs::read(&path).unwrap();
        bytes.push(0xff);
        fs::write(&path, bytes).unwrap();
        assert!(matches!(load_snapshot(&path), Err(Error::CorruptIndex(_))));
    }

    #[test]
    fn runtime_indexes_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/runtime.bin");
        let runtime = LoadedIndex::from_snapshot(snapshot()).unwrap();
        save_runtime(&path, &runtime).unwrap();
        let loaded = load_runtime(&path).unwrap().unwrap();
        assert_eq!(loaded.chunks.len(), 1);
        assert_eq!(loaded.vectors, vec![127, 0]);
        assert!(loaded
            .lexical
            .exact_symbol("missing", &loaded.chunks, 1)
            .is_empty());
    }

    #[test]
    fn save_snapshot_atomically_replaces_existing_file_without_leaving_temp_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("index.bin");
        let first = snapshot_with_identity("first");
        let second = snapshot_with_identity("second");

        save_snapshot(&path, &first).unwrap();
        save_snapshot(&path, &second).unwrap();

        let loaded = load_snapshot(&path).unwrap().unwrap();
        assert_eq!(loaded.source_identity, "second");

        let remaining = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(remaining, vec!["index.bin"]);
    }

    #[test]
    fn concurrent_snapshot_writes_and_reads_never_observe_missing_or_corrupt_state() {
        let directory = tempfile::tempdir().unwrap();
        let path = Arc::new(directory.path().join("index.bin"));
        let first = Arc::new(snapshot_with_identity("first"));
        let second = Arc::new(snapshot_with_identity("second"));
        save_snapshot(&path, &first).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(Barrier::new(5));

        let mut writers = Vec::new();
        for worker in 0..3 {
            let path = path.clone();
            let first = first.clone();
            let second = second.clone();
            let barrier = barrier.clone();
            writers.push(std::thread::spawn(move || {
                barrier.wait();
                for round in 0..25 {
                    let value = if (worker + round) % 2 == 0 {
                        &first
                    } else {
                        &second
                    };
                    save_snapshot(&path, value).unwrap();
                }
            }));
        }

        let mut readers = Vec::new();
        for _ in 0..2 {
            let path = path.clone();
            let done = done.clone();
            let barrier = barrier.clone();
            readers.push(std::thread::spawn(move || {
                barrier.wait();
                let mut reads = 0usize;
                while !done.load(Ordering::Relaxed) || reads < 10 {
                    let loaded = load_snapshot(&path)
                        .expect("atomic replace must never produce corrupt bytes")
                        .expect("atomic replace must never leave target missing");
                    assert!(matches!(
                        loaded.source_identity.as_str(),
                        "first" | "second"
                    ));
                    reads += 1;
                }
            }));
        }

        for writer in writers {
            writer.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        for reader in readers {
            reader.join().unwrap();
        }

        let remaining = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(remaining, vec!["index.bin"]);
    }
}
