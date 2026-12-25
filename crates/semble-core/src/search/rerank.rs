//! Definition boosts, path priors, file coherence, and result saturation.

use std::collections::HashMap;

use crate::{index::SymbolIndex, Chunk};

pub fn is_symbol_query(query: &str) -> bool {
    let value = query.trim();
    !value.contains(char::is_whitespace)
        && (value.contains("::")
            || value.contains("->")
            || value.contains('.')
            || value.starts_with('_')
            || value
                .chars()
                .any(|character| character == '_' || character.is_ascii_uppercase()))
}

pub fn rerank(
    scores: HashMap<usize, f32>,
    chunks: &[Chunk],
    symbols: &SymbolIndex,
    query: &str,
    top_k: usize,
) -> Vec<(usize, f32)> {
    if scores.is_empty() {
        return Vec::new();
    }
    let mut scores = scores;
    let max = scores.values().copied().fold(0.0_f32, f32::max);
    let mut file_sum = HashMap::<&str, f32>::new();
    let mut best = HashMap::<&str, usize>::new();
    for (&index, &score) in &scores {
        *file_sum.entry(&chunks[index].file_path).or_default() += score;
        best.entry(&chunks[index].file_path)
            .and_modify(|current| {
                if score > scores[current] {
                    *current = index;
                }
            })
            .or_insert(index);
    }
    let max_sum = file_sum
        .values()
        .copied()
        .fold(0.0_f32, f32::max)
        .max(f32::EPSILON);
    for (path, index) in best {
        *scores.entry(index).or_default() += max * 0.2 * file_sum[path] / max_sum;
    }

    if is_symbol_query(query) {
        let definition_chunks = symbols.definition_chunks(query);
        if !definition_chunks.is_empty() {
            for (&index, score) in &mut scores {
                if definition_chunks.contains(&index) {
                    *score += max * 3.0;
                }
            }
        }
    }

    let mut ranked = scores
        .into_iter()
        .map(|(index, score)| (index, score * path_penalty(&chunks[index].file_path)))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| chunks[left.0].file_path.cmp(&chunks[right.0].file_path))
            .then_with(|| chunks[left.0].start_line.cmp(&chunks[right.0].start_line))
            .then_with(|| left.0.cmp(&right.0))
    });
    let mut selected = Vec::new();
    let mut per_file = HashMap::<&str, usize>::new();
    for (index, mut score) in ranked {
        let count = per_file.entry(&chunks[index].file_path).or_default();
        if *count > 0 {
            score *= 0.5_f32.powi(*count as i32);
        }
        *count += 1;
        selected.push((index, score));
    }
    selected.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| chunks[left.0].file_path.cmp(&chunks[right.0].file_path))
            .then_with(|| chunks[left.0].start_line.cmp(&chunks[right.0].start_line))
            .then_with(|| left.0.cmp(&right.0))
    });
    selected.truncate(top_k);
    selected
}

pub(super) fn path_penalty(path: &str) -> f32 {
    let value = path.replace('\\', "/").to_ascii_lowercase();
    let mut penalty = 1.0;
    if value
        .split('/')
        .any(|part| matches!(part, "test" | "tests" | "__tests__" | "spec" | "testing"))
        || value.contains(".test.")
        || value.contains(".spec.")
        || value.ends_with("_test.rs")
        || value.ends_with("_test.go")
    {
        penalty *= 0.3;
    }
    if value.split('/').any(|part| {
        matches!(
            part,
            "compat" | "_compat" | "legacy" | "example" | "examples"
        )
    }) {
        penalty *= 0.3;
    }
    if value.ends_with(".d.ts") {
        penalty *= 0.7;
    }
    if value.ends_with("/__init__.py") || value.ends_with("/package-info.java") {
        penalty *= 0.5;
    }
    penalty
}

#[cfg(test)]
mod tests {
    use crate::{
        cache::{load_runtime, load_snapshot, save_runtime, save_snapshot},
        config::INDEX_FORMAT_VERSION,
        index::{extract_definitions, lexical_document, IndexSnapshot, IndexedFile, LoadedIndex},
        source::FileStamp,
        ContentType,
    };

    use super::*;

    fn persisted_fixture() -> IndexSnapshot {
        let caller_chunk = Chunk {
            file_path: "src/caller.rs".into(),
            start_line: 1,
            end_line: 3,
            language: Some("rust".into()),
            content: "pub fn run() {\n    TokenVerifier::verify();\n}\n".into(),
        };
        let definition_chunk = Chunk {
            file_path: "src/verifier.rs".into(),
            start_line: 1,
            end_line: 3,
            language: Some("rust".into()),
            content: "pub struct TokenVerifier {\n    key: String,\n}\n".into(),
        };
        IndexSnapshot {
            format_version: INDEX_FORMAT_VERSION,
            source_identity: "fixture".into(),
            model_id: "test-model".into(),
            dimensions: 2,
            desired_chunk_bytes: 256,
            content: vec![ContentType::Code],
            files: vec![
                IndexedFile {
                    path: "src/caller.rs".into(),
                    stamp: FileStamp {
                        modified_ns: 1,
                        size: 40,
                    },
                    content_type: ContentType::Code,
                    definitions: extract_definitions(std::slice::from_ref(&caller_chunk)),
                    lexical_documents: vec![lexical_document(&caller_chunk.content)],
                    chunks: vec![caller_chunk],
                    vectors: vec![127, 0],
                },
                IndexedFile {
                    path: "src/verifier.rs".into(),
                    stamp: FileStamp {
                        modified_ns: 1,
                        size: 40,
                    },
                    content_type: ContentType::Code,
                    definitions: extract_definitions(std::slice::from_ref(&definition_chunk)),
                    lexical_documents: vec![lexical_document(&definition_chunk.content)],
                    chunks: vec![definition_chunk],
                    vectors: vec![127, 0],
                },
            ],
        }
    }

    #[test]
    fn recognizes_symbols_and_penalizes_tests() {
        assert!(is_symbol_query("SearchEngine"));
        assert!(!is_symbol_query("find the search engine"));
        assert!(path_penalty("tests/search_test.rs") < path_penalty("src/search.rs"));
    }

    #[test]
    fn disk_loaded_runtime_index_preserves_symbol_definition_boost() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_path = dir.path().join("runtime.bin");
        let snapshot_path = dir.path().join("snapshot.bin");
        let snapshot = persisted_fixture();
        save_snapshot(&snapshot_path, &snapshot).unwrap();
        let runtime = LoadedIndex::from_snapshot(snapshot).unwrap();
        save_runtime(&runtime_path, &runtime).unwrap();

        for loaded in [
            load_runtime(&runtime_path).unwrap().unwrap(),
            LoadedIndex::from_snapshot(load_snapshot(&snapshot_path).unwrap().unwrap()).unwrap(),
        ] {
            // Confirm chunk source text is empty after disk reload (#[serde(skip, default)]).
            assert!(loaded.chunks.iter().all(|chunk| chunk.content.is_empty()));

            // Give the non-definition caller chunk a higher base score than the definition chunk.
            let scores = HashMap::from([(0, 1.0_f32), (1, 0.8_f32)]);
            let ranked = rerank(scores, &loaded.chunks, &loaded.lexical, "TokenVerifier", 2);

            assert_eq!(ranked.len(), 2);
            assert_eq!(
                loaded.chunks[ranked[0].0].file_path, "src/verifier.rs",
                "definition chunk must outrank reference chunk after disk reload"
            );
            assert_eq!(loaded.chunks[ranked[1].0].file_path, "src/caller.rs");
            assert!(
                ranked[0].1 > ranked[1].1 + 2.5,
                "definition boost must be applied (got def={}, ref={})",
                ranked[0].1,
                ranked[1].1
            );
        }
    }
}
