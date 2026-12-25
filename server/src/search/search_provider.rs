//! Implements the configured external search provider adapter.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use semble_core::{
    source::canonical_source_root_within, ContentType, FindRelatedRequest, SearchEngine,
    SearchRequest, SembleConfig,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::OnceCell;

use crate::{store::Store, Error, Result};

static ENGINE: OnceCell<Arc<SearchEngine>> = OnceCell::const_new();

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ContentSelection {
    #[default]
    Code,
    Docs,
    Config,
    All,
}

#[derive(Debug, Deserialize)]
struct SearchArguments {
    query: String,
    repo: String,
    #[serde(default = "default_top_k")]
    top_k: usize,
    #[serde(default = "default_snippet_lines")]
    max_snippet_lines: Option<usize>,
    #[serde(default)]
    content: ContentSelection,
}

#[derive(Debug, Deserialize)]
struct FindRelatedArguments {
    repo: String,
    file_path: String,
    line: usize,
    #[serde(default = "default_top_k")]
    top_k: usize,
    #[serde(default = "default_snippet_lines")]
    max_snippet_lines: Option<usize>,
    #[serde(default)]
    content: ContentSelection,
}

enum Operation {
    Search(SearchArguments),
    FindRelated(FindRelatedArguments),
}

impl Operation {
    fn repo(&self) -> &str {
        match self {
            Self::Search(arguments) => &arguments.repo,
            Self::FindRelated(arguments) => &arguments.repo,
        }
    }
}

pub(crate) async fn execute(
    tool_name: &str,
    arguments: Value,
    store: Option<Store>,
    allowed_roots: &[PathBuf],
) -> std::result::Result<Value, String> {
    let operation = parse_operation(tool_name, arguments)?;
    canonical_source_root_within(Path::new(operation.repo()), allowed_roots)
        .map_err(|error| error.to_string())?;
    validate_operation(&operation)?;
    let engine = engine(store).await.map_err(|error| error.to_string())?;
    let allowed_roots = allowed_roots.to_vec();
    tokio::task::spawn_blocking(move || run_operation(&engine, operation, &allowed_roots))
        .await
        .map_err(|error| format!("Semble search worker failed: {error}"))?
}

fn validate_operation(operation: &Operation) -> std::result::Result<(), String> {
    match operation {
        Operation::Search(arguments) => {
            if arguments.query.trim().is_empty() {
                return Err("invalid request: query must not be empty".into());
            }
            if arguments.top_k == 0 || arguments.top_k > 100 {
                return Err("invalid request: top_k must be between 1 and 100".into());
            }
        }
        Operation::FindRelated(arguments) => {
            if arguments.line == 0 || arguments.top_k == 0 {
                return Err("invalid request: line and top_k must be greater than zero".into());
            }
        }
    }
    Ok(())
}

fn parse_operation(tool_name: &str, arguments: Value) -> std::result::Result<Operation, String> {
    match tool_name {
        "semblesearch" => Ok(Operation::Search(
            serde_json::from_value(arguments).map_err(|error| error.to_string())?,
        )),
        "semblefindrelated" => Ok(Operation::FindRelated(
            serde_json::from_value(arguments).map_err(|error| error.to_string())?,
        )),
        _ => Err(format!("unsupported Semble tool: {tool_name}")),
    }
}

fn run_operation(
    engine: &SearchEngine,
    operation: Operation,
    allowed_roots: &[PathBuf],
) -> std::result::Result<Value, String> {
    match operation {
        Operation::Search(arguments) => engine
            .search_within(
                SearchRequest {
                    query: arguments.query,
                    repo: arguments.repo.into(),
                    top_k: arguments.top_k,
                    max_snippet_lines: arguments.max_snippet_lines,
                    content: content(arguments.content),
                },
                allowed_roots,
            )
            .and_then(json_value),
        Operation::FindRelated(arguments) => engine
            .find_related_within(
                FindRelatedRequest {
                    repo: arguments.repo.into(),
                    file_path: arguments.file_path,
                    line: arguments.line,
                    top_k: arguments.top_k,
                    max_snippet_lines: arguments.max_snippet_lines,
                    content: content(arguments.content),
                },
                allowed_roots,
            )
            .and_then(json_value),
    }
    .map_err(|error| error.to_string())
}

async fn engine(store: Option<Store>) -> Result<Arc<SearchEngine>> {
    ENGINE
        .get_or_try_init(|| async move {
            let builder = match store {
                Some(store) => crate::network::blocking_client_builder(&store).await?,
                None => reqwest::blocking::Client::builder().use_native_tls(),
            };
            tokio::task::spawn_blocking(move || {
                let client = builder.build()?;
                SearchEngine::load_default_with_client(SembleConfig::default(), &client)
                    .map(Arc::new)
                    .map_err(|error| Error::Config(format!("load Semble search engine: {error}")))
            })
            .await
            .map_err(|error| Error::Config(format!("load Semble search engine: {error}")))?
        })
        .await
        .cloned()
}

fn json_value(response: semble_core::SearchResponse) -> semble_core::Result<Value> {
    serde_json::to_value(response)
        .map_err(|error| semble_core::Error::Serialization(error.to_string()))
}

fn content(selection: ContentSelection) -> Vec<ContentType> {
    match selection {
        ContentSelection::Code => vec![ContentType::Code],
        ContentSelection::Docs => vec![ContentType::Docs],
        ContentSelection::Config => vec![ContentType::Config],
        ContentSelection::All => vec![ContentType::Code, ContentType::Docs, ContentType::Config],
    }
}

fn default_top_k() -> usize {
    5
}

fn default_snippet_lines() -> Option<usize> {
    Some(10)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use semble_core::Embedder;
    use serde_json::json;

    use super::*;

    struct TestEmbedder;

    impl Embedder for TestEmbedder {
        fn id(&self) -> &str {
            "test-embedder-v1"
        }

        fn dimensions(&self) -> usize {
            2
        }

        fn encode(&self, texts: &[String]) -> semble_core::Result<Vec<Vec<f32>>> {
            Ok(texts
                .iter()
                .map(|text| {
                    let hit = usize::from(text.to_ascii_lowercase().contains("auth")) as f32;
                    vec![hit, 1.0 - hit]
                })
                .collect())
        }
    }

    #[test]
    fn search_provider_allows_workspace_repos_and_rejects_out_of_bounds_paths() {
        let parent = tempfile::tempdir().unwrap();
        let workspace = parent.path().join("workspace");
        let outside = parent.path().join("outside");
        let cache = tempfile::tempdir().unwrap();
        let nested = workspace.join("packages/core");
        fs::create_dir_all(nested.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            nested.join("src/auth.rs"),
            "pub fn verify_session() {\n    check_auth();\n}\n",
        )
        .unwrap();
        fs::write(outside.join("secret.rs"), "pub fn secret_key() {}\n").unwrap();

        let engine =
            SearchEngine::with_embedder(SembleConfig::new(cache.path()), Arc::new(TestEmbedder));
        let allowed = vec![workspace.clone()];

        let ok = run_operation(
            &engine,
            parse_operation(
                "semblesearch",
                json!({
                    "query": "verify_session",
                    "repo": nested.to_string_lossy(),
                    "top_k": 1,
                    "max_snippet_lines": 1,
                }),
            )
            .unwrap(),
            &allowed,
        )
        .unwrap();
        assert_eq!(ok["results"][0]["file_path"], "src/auth.rs");

        let outside_err = run_operation(
            &engine,
            parse_operation(
                "semblesearch",
                json!({
                    "query": "secret_key",
                    "repo": outside.to_string_lossy(),
                }),
            )
            .unwrap(),
            &allowed,
        )
        .unwrap_err();
        assert!(outside_err.contains("escapes the allowed root"));

        let traversal = workspace.join("packages/core/../../../outside");
        let traversal_err = run_operation(
            &engine,
            parse_operation(
                "semblefindrelated",
                json!({
                    "repo": traversal.to_string_lossy(),
                    "file_path": "secret.rs",
                    "line": 1,
                }),
            )
            .unwrap(),
            &allowed,
        )
        .unwrap_err();
        assert!(
            traversal_err.contains("escapes the allowed root"),
            "unexpected error: {traversal_err}"
        );
    }

    #[tokio::test]
    async fn execute_rejects_outside_paths_and_remote_urls_before_loading_engine() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let allowed = vec![workspace.path().to_path_buf()];

        let err = execute(
            "semblesearch",
            json!({
                "query": "passwd",
                "repo": outside.path().to_string_lossy(),
            }),
            None,
            &allowed,
        )
        .await
        .unwrap_err();
        assert!(err.contains("escapes the allowed root"));

        let url_err = execute(
            "semblesearch",
            json!({
                "query": "main",
                "repo": "https://github.com/example/repo.git",
            }),
            None,
            &allowed,
        )
        .await
        .unwrap_err();
        assert!(url_err.contains("source does not exist"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn execute_rejects_symlink_escaping_workspace() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let escape = workspace.path().join("escape-link");
        symlink(outside.path(), &escape).unwrap();

        let err = execute(
            "semblesearch",
            json!({
                "query": "secret",
                "repo": escape.to_string_lossy(),
            }),
            None,
            &[workspace.path().to_path_buf()],
        )
        .await
        .unwrap_err();
        assert!(err.contains("escapes the allowed root"));
    }
}
