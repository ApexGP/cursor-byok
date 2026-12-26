//! Implements control dashboard overview endpoints.
//! HTTP handler for the desktop overview aggregates.

use axum::{
    extract::{Query, State},
    Json,
};
use serde::Deserialize;

use crate::{model::Overview, Error, Result};

use super::ControlService;

#[derive(Debug, Default, Deserialize)]
pub struct OverviewRange {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    model_hashes: Option<String>,
    bucket_ms: Option<i64>,
}

pub async fn get(
    State(service): State<ControlService>,
    Query(range): Query<OverviewRange>,
) -> Result<Json<Overview>> {
    let model_hashes = parse_model_hashes(range.model_hashes.as_deref())?;
    Ok(Json(
        service
            .overview(
                range.start_ms,
                range.end_ms,
                model_hashes.as_deref(),
                range.bucket_ms,
            )
            .await?,
    ))
}

fn parse_model_hashes(raw: Option<&str>) -> Result<Option<Vec<String>>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let hashes: Vec<String> = serde_json::from_str(raw)
        .map_err(|error| Error::Config(format!("invalid model_hashes query parameter: {error}")))?;
    Ok((!hashes.is_empty()).then_some(hashes))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    use super::*;
    use crate::{
        control::api_router,
        local_app::CursorHarness,
        model::ModelInvocation,
        provider::{Provider, ProviderStream},
        store::Store,
    };

    struct NoopProvider;

    impl Provider for NoopProvider {
        fn stream(
            &self,
            _invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            Box::pin(tokio_stream::empty())
        }
    }

    async fn test_router() -> (axum::Router, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let clients = crate::network::NetworkClients::new(store.clone());
        let harness = CursorHarness::with_ca_dir(store.clone(), temp.path().join("ca"));
        let service =
            ControlService::with_harness(store, harness, Arc::new(NoopProvider), clients, None);
        (api_router(service), temp)
    }

    #[test]
    fn parse_model_hashes_validates_json_string_array() {
        assert_eq!(parse_model_hashes(None).unwrap(), None);
        assert_eq!(parse_model_hashes(Some("[]")).unwrap(), None);
        assert_eq!(
            parse_model_hashes(Some(r#"["hash-a","hash-b"]"#)).unwrap(),
            Some(vec!["hash-a".to_owned(), "hash-b".to_owned()])
        );
        for invalid in ["", "not-json", "123", "null", r#"{"a":1}"#, "[1,2]"] {
            assert!(
                matches!(parse_model_hashes(Some(invalid)), Err(Error::Config(_))),
                "expected Error::Config for {invalid:?}"
            );
        }
    }

    #[tokio::test]
    async fn overview_route_returns_bad_request_for_invalid_model_hashes() {
        let (router, _temp) = test_router().await;

        for query in [
            "model_hashes=not-json",
            "model_hashes=%7B%22a%22%3A1%7D",
            "model_hashes=%5B1%2C2%5D",
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/__byok-api__/api/overview?{query}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "query {query} must return 400"
            );
        }

        for path in [
            "/__byok-api__/api/overview",
            "/__byok-api__/api/overview?model_hashes=%5B%5D",
            "/__byok-api__/api/overview?model_hashes=%5B%22model-a%22%5D",
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "path {path} must succeed"
            );
        }
    }
}
