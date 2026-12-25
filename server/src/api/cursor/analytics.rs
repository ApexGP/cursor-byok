//! HTTP handler for Cursor's `BootstrapStatsig` RPC.
use axum::{
    body::Body,
    extract::State,
    http::{Request, Response},
};

use crate::{cursor::services::analytics, Result};

use super::{http, state::CursorApiState};

pub async fn bootstrap_statsig(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    tracing::info!("Cursor Statsig bootstrap requested");
    let user_id = state.auth_subject(request.headers());
    if state.is_local_auth(request.headers()) {
        http::consume_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
        return local_response(user_id.as_deref());
    }
    match state.proxy.forward_buffered(request).await {
        Ok(response) if response.status.is_success() => {
            match analytics::patch_upstream_bootstrap(&response.body) {
                Ok(body) => Ok(response.with_body(body)),
                Err(error) => {
                    tracing::warn!(%error, "Cursor Statsig bootstrap was invalid; using local bootstrap");
                    local_response(user_id.as_deref())
                }
            }
        }
        Ok(response) => {
            tracing::warn!(status = %response.status, "Cursor Statsig bootstrap was rejected; using local bootstrap");
            local_response(user_id.as_deref())
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor Statsig bootstrap was unavailable; using local bootstrap");
            local_response(user_id.as_deref())
        }
    }
}

fn local_response(user_id: Option<&str>) -> Result<Response<Body>> {
    Ok(http::proto_bytes(analytics::encode_local_bootstrap(
        user_id,
    )?))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::to_bytes,
        http::{header, StatusCode},
    };
    use prost::Message;
    use serde_json::Value;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::{
        api::cursor::proxy::CursorProxy,
        cursor::{
            prompting::{PromptAssets, PromptCompiler},
            routes::BOOTSTRAP_STATSIG_PATH,
            services::{
                auth::{CursorAuthInspector, CursorAuthToken, LOCAL_CURSOR_SUBJECT},
                catalog_cache::CatalogCache,
                knowledge::KnowledgeService,
            },
            transport::TransportRegistry,
        },
        model::ModelInvocation,
        network::NetworkClients,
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
            Box::pin(futures_util::stream::pending())
        }
    }

    struct LocalTestAuth;
    impl CursorAuthInspector for LocalTestAuth {
        fn classify_authorization<'a>(
            &self,
            authorization: Option<&'a str>,
        ) -> CursorAuthToken<'a> {
            match authorization {
                Some("Bearer local-test-token") => CursorAuthToken::Local,
                _ => CursorAuthToken::Anonymous,
            }
        }

        fn authorization_subject(&self, authorization: Option<&str>) -> Option<String> {
            (authorization == Some("Bearer local-test-token"))
                .then(|| LOCAL_CURSOR_SUBJECT.to_owned())
        }
    }

    #[tokio::test]
    async fn local_token_bootstrap_returns_matching_subject_without_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let clients = NetworkClients::new(store.clone());
        let assets = PromptAssets::embedded().unwrap();
        let registry =
            TransportRegistry::new(store, Arc::new(NoopProvider), PromptCompiler::new(assets));
        let state = CursorApiState::new(
            registry,
            CursorProxy::cursor(clients),
            KnowledgeService::with_root(dir.path().join("rules")).unwrap(),
            CatalogCache::in_memory(),
            Arc::new(LocalTestAuth),
        );
        let request = Request::builder()
            .method("POST")
            .uri(BOOTSTRAP_STATSIG_PATH)
            .header(header::AUTHORIZATION, "Bearer local-test-token")
            .body(Body::from(&b"ignored-request-body"[..]))
            .unwrap();

        let response = bootstrap_statsig(State(state), request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), http::MAX_CONTROL_BODY_BYTES)
            .await
            .unwrap();
        let message = analytics::BootstrapStatsigResponse::decode(body).unwrap();
        let config: Value = serde_json::from_str(&message.config).unwrap();
        assert_eq!(config["user"]["userID"], LOCAL_CURSOR_SUBJECT);
        assert_eq!(config["feature_gates"]["meta_mcp_tool"]["value"], true);
        assert_eq!(
            config["feature_gates"]["mcp_meta_tool_slim_descriptors"]["value"],
            true
        );
        assert_eq!(
            config["feature_gates"]["mcp_input_schema_json"]["value"],
            true
        );
        assert_eq!(config["feature_gates"]["cursor_agent_host"]["value"], false);
        assert_eq!(
            config["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
        assert_eq!(
            config["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
    }
}
