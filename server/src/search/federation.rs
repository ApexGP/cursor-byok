//! Aggregates and ranks results from search sources.
use std::{cmp::Ordering, collections::HashMap};

use futures_util::{stream, StreamExt};

use crate::network::NetworkClients;

use super::{catalog, SearchEngine, SearchHit};

const RRF_K: f64 = 60.0;
const MAX_RESULTS: usize = 15;
const MAX_CONCURRENT_ENGINES: usize = 8;

#[derive(Clone)]
pub struct WebSearch {
    client: SearchClient,
    engines: Vec<SearchEngine>,
}

#[derive(Clone)]
enum SearchClient {
    Managed(NetworkClients),
    Direct(reqwest::Client),
}

#[derive(Debug, thiserror::Error)]
#[error("web search failed: {0}")]
pub struct SearchError(String);

impl WebSearch {
    pub fn new(clients: NetworkClients) -> Self {
        Self {
            client: SearchClient::Managed(clients),
            engines: catalog::engines(),
        }
    }

    pub fn built_in() -> Self {
        Self::with_engines(catalog::engines())
    }

    pub fn with_engines<I, E>(engines: I) -> Self
    where
        I: IntoIterator<Item = E>,
        E: Into<SearchEngine>,
    {
        Self {
            client: SearchClient::Direct(reqwest::Client::new()),
            engines: engines.into_iter().map(Into::into).collect(),
        }
    }

    pub fn engine_ids(&self) -> Vec<&'static str> {
        self.engines.iter().map(SearchEngine::id).collect()
    }

    pub async fn search(&self, query: &str) -> Result<Vec<SearchHit>, SearchError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(SearchError("query is empty".into()));
        }
        let client = match &self.client {
            SearchClient::Managed(clients) => clients
                .default_client()
                .await
                .map_err(|error| SearchError(format!("HTTP client failed: {error}")))?,
            SearchClient::Direct(client) => client.clone(),
        };
        let client = &client;
        let tasks = self
            .engines
            .iter()
            .map(|engine| async move { (engine.id(), engine.search(client, query).await) })
            .collect::<Vec<_>>();
        let responses = stream::iter(tasks)
            .buffer_unordered(MAX_CONCURRENT_ENGINES)
            .collect::<Vec<_>>()
            .await;
        let mut merged = HashMap::<String, SearchHit>::new();
        let mut failures = Vec::new();
        for (engine_id, response) in responses {
            match response {
                Ok(results) if !results.is_empty() => {
                    tracing::debug!(
                        engine = engine_id,
                        results = results.len(),
                        "search engine completed"
                    );
                    merge(&mut merged, engine_id, results)
                }
                Ok(_) => {
                    tracing::debug!(engine = engine_id, "search engine returned no results");
                    failures.push(engine_id.to_string());
                }
                Err(error) => {
                    tracing::warn!(engine = engine_id, %error, "search engine failed");
                    failures.push(engine_id.to_string());
                }
            }
        }
        if merged.is_empty() {
            failures.sort_unstable();
            return Err(SearchError(format!(
                "no results from engines: {}",
                failures.join(", ")
            )));
        }
        let mut results = merged.into_values().collect::<Vec<_>>();
        results.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.url.cmp(&right.url))
        });
        results.truncate(MAX_RESULTS);
        Ok(results)
    }
}

impl Default for WebSearch {
    fn default() -> Self {
        Self::built_in()
    }
}

fn merge(merged: &mut HashMap<String, SearchHit>, engine: &'static str, results: Vec<SearchHit>) {
    for (rank, mut result) in results.into_iter().enumerate() {
        let score = 1.0 / (RRF_K + rank as f64 + 1.0);
        match merged.get_mut(&result.url) {
            Some(existing) => {
                // Reciprocal Rank Fusion sums one term per ranked list. One
                // engine listing a URL more than once is still one list, so
                // only its best rank counts; a later repeat contributes
                // nothing but its snippet.
                if !existing.engines.contains(&engine) {
                    existing.score += score;
                    existing.engines.push(engine);
                }
                if result.chunk.len() > existing.chunk.len() {
                    existing.chunk = result.chunk;
                }
            }
            None => {
                result.score = score;
                merged.insert(result.url.clone(), result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(url: &str, engine: &'static str, chunk: &str) -> SearchHit {
        SearchHit::new("title", url, chunk, vec![engine])
    }

    fn rrf(rank: usize) -> f64 {
        1.0 / (RRF_K + rank as f64 + 1.0)
    }

    #[test]
    fn an_engine_that_lists_one_url_twice_contributes_a_single_rrf_term() {
        let mut merged = HashMap::new();
        merge(
            &mut merged,
            "duckduckgo",
            vec![
                hit("https://example.com/p", "duckduckgo", "short"),
                hit("https://example.com/p", "duckduckgo", "longer snippet"),
            ],
        );

        let entry = &merged["https://example.com/p"];
        assert_eq!(entry.engines, vec!["duckduckgo"]);
        assert_eq!(entry.score, rrf(0));
        assert_eq!(entry.chunk, "longer snippet");
    }

    #[test]
    fn two_engines_that_agree_on_a_url_still_sum_both_ranks() {
        let mut merged = HashMap::new();
        merge(
            &mut merged,
            "google",
            vec![hit("https://example.com/p", "google", "a")],
        );
        merge(
            &mut merged,
            "bing",
            vec![
                hit("https://example.com/other", "bing", "b"),
                hit("https://example.com/p", "bing", "c"),
            ],
        );

        let entry = &merged["https://example.com/p"];
        assert_eq!(entry.engines, vec!["google", "bing"]);
        assert_eq!(entry.score, rrf(0) + rrf(1));
    }

    #[test]
    fn agreement_between_engines_outranks_one_engine_repeating_itself() {
        let mut merged = HashMap::new();
        merge(
            &mut merged,
            "duckduckgo",
            vec![
                hit("https://example.com/repeated", "duckduckgo", "a"),
                hit("https://example.com/repeated", "duckduckgo", "b"),
                hit("https://example.com/agreed", "duckduckgo", "c"),
            ],
        );
        merge(
            &mut merged,
            "brave",
            vec![hit("https://example.com/agreed", "brave", "d")],
        );

        assert!(
            merged["https://example.com/agreed"].score
                > merged["https://example.com/repeated"].score
        );
    }

    #[tokio::test]
    async fn web_search_new_uses_managed_clients_and_catalog() {
        fn assert_send<F: std::future::Future + Send>(_: F) {}

        let directory = tempfile::tempdir().unwrap();
        let store = crate::store::Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("search.db").display()
        ))
        .await
        .unwrap();
        let search = WebSearch::new(NetworkClients::new(store));

        assert_eq!(search.engine_ids().len(), 23);
        assert_send(search.search("rust"));
    }

    #[tokio::test]
    async fn federation_caps_in_flight_engine_concurrency() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering as AtomicOrdering},
            Arc,
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let engine_ids = [
            "e01", "e02", "e03", "e04", "e05", "e06", "e07", "e08", "e09", "e10", "e11", "e12",
            "e13", "e14", "e15", "e16",
        ];
        let total = engine_ids.len();

        let server_in_flight = in_flight.clone();
        let server_max = max_in_flight.clone();
        let server = tokio::spawn(async move {
            let body =
                r#"{"items":[{"title":"Hit","link":"https://example.com/shared","snippet":"ok"}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let mut handlers = Vec::with_capacity(total);
            for _ in 0..total {
                let (mut socket, _) = listener.accept().await.unwrap();
                let in_flight = server_in_flight.clone();
                let max_in_flight = server_max.clone();
                let response = response.clone();
                handlers.push(tokio::spawn(async move {
                    let mut request = [0_u8; 512];
                    let _ = socket.read(&mut request).await;
                    let current = in_flight.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                    max_in_flight.fetch_max(current, AtomicOrdering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    in_flight.fetch_sub(1, AtomicOrdering::SeqCst);
                    socket.write_all(response.as_bytes()).await.unwrap();
                }));
            }
            for handle in handlers {
                handle.await.unwrap();
            }
        });

        let engines = engine_ids
            .into_iter()
            .map(|id| {
                SearchEngine::from(super::super::JsonEngine::new(
                    id,
                    format!("http://{address}/{id}?q={{query}}"),
                    "/items",
                    "/title",
                    "/link",
                    "/snippet",
                    None,
                ))
            })
            .collect();
        let search = WebSearch {
            client: SearchClient::Direct(reqwest::Client::builder().no_proxy().build().unwrap()),
            engines,
        };

        let hits = search.search("rust").await.unwrap();
        server.await.unwrap();

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].engines.len(), total);
        assert!(
            max_in_flight.load(AtomicOrdering::SeqCst) <= MAX_CONCURRENT_ENGINES,
            "observed {} concurrent engines, cap is {}",
            max_in_flight.load(AtomicOrdering::SeqCst),
            MAX_CONCURRENT_ENGINES
        );
    }
}
