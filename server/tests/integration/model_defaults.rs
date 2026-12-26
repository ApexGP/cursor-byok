//! Verifies default model selection endpoint persistence and validation.

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::support::{ModelFixtureBuilder, TestHarness};

#[tokio::test]
async fn default_model_endpoint_persists_and_rejects_unknown_ids() {
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(
            ModelFixtureBuilder::new("qwen/model")
                .display_name("Example")
                .group_name("work")
                .api_key("upstream")
                .tooltip_data("test")
                .build(),
        )
        .await;
    let router = harness.control_router(None);

    let (status, body) = send(
        router.clone(),
        "GET",
        "/__byok-api__/api/models/default",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["model_id"], model.model_hash);

    let (status, _) = send(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/default",
        json!({"model_id": model.model_hash}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        harness.store.default_model_id().await.unwrap().as_deref(),
        Some(model.model_hash.as_str())
    );

    let (status, _) = send(
        router,
        "PUT",
        "/__byok-api__/api/models/default",
        json!({"model_id": "missing-model"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        harness.store.default_model_id().await.unwrap().as_deref(),
        Some(model.model_hash.as_str())
    );
}

async fn send(router: axum::Router, method: &str, path: &str, body: Value) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    let response = router
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}
