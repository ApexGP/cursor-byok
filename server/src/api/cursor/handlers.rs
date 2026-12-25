//! Wires all Cursor HTTP endpoints onto a single typed `CursorApiState` router.
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, Request, Response, StatusCode},
    routing::{get, post},
    Router,
};
use prost::Message;
use tower_http::decompression::RequestDecompressionLayer;

use crate::{
    api::cursor::{
        account, analytics, bidi, catalog, commit_message, http, knowledge, run_sse,
        state::CursorApiState,
    },
    cursor::{
        protocol::{
            connect,
            proto::{agent::v1 as agent, aiserver::v1 as ai},
        },
        routes,
        services::server_config,
        transport::{TransportParent, TransportRoute},
    },
    Result,
};

#[derive(Clone, Copy, PartialEq, Message)]
struct EmptyResponse {}

pub fn router(state: CursorApiState) -> Router {
    let web_cache = state.registry.web_cache().router();
    let router = Router::new()
        .route(routes::HEALTHZ_PATH, get(health))
        // Agent (2)
        .route(routes::RUN_SSE_PATH, post(run_sse_handler))
        .route(routes::BIDI_APPEND_PATH, post(bidi_handler))
        // Compatibility (4)
        .route(routes::AVAILABLE_DOCS_PATH, post(available_docs))
        .route(
            routes::EFFECTIVE_USER_PLUGINS_PATH,
            post(effective_user_plugins),
        )
        .route(routes::USER_PRIVACY_MODE_PATH, post(user_privacy_mode))
        .route(
            routes::UPDATE_CONVERSATION_METADATA_PATH,
            post(update_conversation_metadata),
        )
        // ServerConfig (2)
        .route(routes::AI_GET_SERVER_CONFIG_PATH, post(get_server_config))
        .route(
            routes::SERVER_CONFIG_GET_SERVER_CONFIG_PATH,
            post(get_server_config),
        )
        // ModelCatalog (10)
        .route(
            routes::AI_AVAILABLE_MODELS_PATH,
            post(catalog::available_models),
        )
        .route(
            routes::AGENT_USABLE_MODELS_PATH,
            post(catalog::usable_models),
        )
        .route(routes::AI_USABLE_MODELS_PATH, post(catalog::usable_models))
        .route(
            routes::CPP_AVAILABLE_MODELS_PATH,
            post(catalog::cpp_available_models),
        )
        .route(routes::MODEL_LABELS_PATH, post(catalog::model_labels))
        .route(
            routes::LAST_DEFAULT_MODEL_NUDGE_PATH,
            post(catalog::last_default_model_nudge),
        )
        .route(
            routes::AGENT_DEFAULT_MODEL_FOR_CLI_PATH,
            post(catalog::default_model_for_cli),
        )
        .route(
            routes::AI_DEFAULT_MODEL_FOR_CLI_PATH,
            post(catalog::default_model_for_cli),
        )
        .route(routes::DEFAULT_MODEL_PATH, post(catalog::default_model))
        .route(
            routes::DEFAULT_MODEL_NUDGE_DATA_PATH,
            post(catalog::default_model_nudge),
        )
        // CommitMessage (1)
        .route(
            routes::WRITE_GIT_COMMIT_MESSAGE_PATH,
            post(commit_message::write_git_commit_message),
        )
        // Network (1)
        .route(routes::IS_CONNECTED_PATH, post(is_connected))
        // Account (9)
        .route(routes::GET_EMAIL_PATH, post(account::get_email))
        .route(routes::GET_USER_META_PATH, post(account::get_user_meta))
        .route(routes::GET_ME_PATH, post(account::get_me))
        .route(routes::GET_TEAMS_PATH, post(account::get_teams))
        .route(
            routes::GET_USER_PROFILE_PATH,
            post(account::get_user_profile),
        )
        .route(
            routes::CURRENT_PERIOD_USAGE_PATH,
            post(account::current_period_usage),
        )
        .route(
            routes::USAGE_LIMIT_STATUS_PATH,
            post(account::usage_limit_status),
        )
        .route(
            routes::FULL_STRIPE_PROFILE_PATH,
            get(account::stripe_profile),
        )
        .route(routes::STRIPE_PROFILE_PATH, get(account::stripe_profile))
        // Knowledge (4)
        .route(routes::KNOWLEDGE_BASE_ADD_PATH, post(knowledge::add))
        .route(routes::KNOWLEDGE_BASE_LIST_PATH, post(knowledge::list))
        .route(routes::KNOWLEDGE_BASE_UPDATE_PATH, post(knowledge::update))
        .route(routes::KNOWLEDGE_BASE_REMOVE_PATH, post(knowledge::remove))
        // Analytics (1)
        .route(
            routes::BOOTSTRAP_STATSIG_PATH,
            post(analytics::bootstrap_statsig),
        );
    // Tab (15)
    let router = routes::TAB_PATHS
        .into_iter()
        .fold(router, |router, path| router.route(path, post(forward_tab)));
    router
        .route_layer(DefaultBodyLimit::disable())
        .route_layer(RequestDecompressionLayer::new())
        .fallback(fallback_proxy)
        .method_not_allowed_fallback(fallback_proxy)
        .with_state(state)
        .merge(web_cache)
}

async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn fallback_proxy(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    state.proxy.forward(request).await
}

async fn forward_tab(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let settings = state.registry.store().tab_settings().await?;
    match settings.service_url() {
        Some(service_url) => state.proxy.forward_to_service(request, service_url).await,
        None => state.proxy.forward(request).await,
    }
}

async fn get_server_config(State(state): State<CursorApiState>) -> Result<Response<Body>> {
    let payload = server_config::encode_server_config(state.registry.web_cache().service_addr());
    Ok(http::proto_bytes(payload))
}

async fn available_docs(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route_compatibility(&state, request, EmptyResponse {}).await
}

async fn effective_user_plugins(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route_compatibility(&state, request, EmptyResponse {}).await
}

async fn user_privacy_mode(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route_compatibility(&state, request, EmptyResponse {}).await
}

async fn update_conversation_metadata(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    route_compatibility(
        &state,
        request,
        agent::UpdateConversationMetadataResponse {},
    )
    .await
}

async fn route_compatibility<M: Message>(
    state: &CursorApiState,
    request: Request<Body>,
    mock: M,
) -> Result<Response<Body>> {
    if state.is_local_auth(request.headers()) {
        http::consume_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
        return Ok(http::proto_message(&mock));
    }
    state.proxy.forward(request).await
}

/// `NetworkService/IsConnected` probe. Cursor's always-local extension checks
/// connectivity roughly 10s after any slow request starts; a 404/error here is
/// treated as "network disconnected" and aborts in-flight work (e.g. commit
/// message generation) even while the model is still streaming. Always answer
/// connected with an empty `IsConnectedResponse` so local BYOK generation is
/// never cancelled by this probe.
async fn is_connected() -> Result<Response<Body>> {
    let payload = connect::encode_message(&ai::IsConnectedResponse {})?;
    Ok(http::proto_bytes(payload))
}

async fn run_sse_handler(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = http::read_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
    let request: agent::BidiRequestId = connect::decode_unary(&body)?;
    let route = tokio::time::timeout(
        // Cursor opens RunSSE and BidiAppend as separate requests. Under a
        // transient local stall the append can arrive well after 30s; waiting
        // longer avoids a spurious error and a client reconnect loop.
        std::time::Duration::from_secs(60),
        state.registry.wait_route(&request.request_id),
    )
    .await
    .map_err(|_| {
        crate::Error::Protocol(format!(
            "RunSSE {} timed out waiting for the first BidiAppend",
            request.request_id
        ))
    })?;
    let trace = state.registry.trace(&request.request_id);
    trace.resume();
    trace.request(
        "run_sse_request",
        body.clone(),
        serde_json::json!({"request_id": request.request_id}),
    );
    match route {
        TransportRoute::Local => run_sse::stream(&state.registry, &request.request_id).await,
        TransportRoute::Upstream(generation) => {
            let response = state
                .proxy
                .forward(Request::from_parts(parts, Body::from(body)))
                .await?;
            Ok(run_sse::upstream(
                (*state.registry).clone(),
                request.request_id,
                generation,
                response,
                Some(trace),
            )
            .await)
        }
    }
}

async fn bidi_handler(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = http::read_body(request, http::MAX_BIDI_BODY_BYTES).await?;
    let request: ai::BidiAppendRequest = connect::decode_unary(&body)?;
    let decoded = bidi::decode(&request)?;
    let first_model = decoded.model_id().map(str::to_owned);
    let conversation_id = decoded.conversation_id().map(str::to_owned);
    let summary_len = decoded.summary_len();
    if let Some(model_id) = first_model.as_deref() {
        tracing::info!(
            request_id = decoded.request_id,
            conversation_id = conversation_id.as_deref(),
            model_id,
            payload_bytes = decoded.payload_len,
            summary_bytes = summary_len.unwrap_or(0),
            has_summary = summary_len.is_some(),
            "decoded Cursor run request"
        );
    }
    let trace_metadata = decoded.trace_metadata();
    let trace = state.registry.trace(&decoded.request_id);
    let local = if let Some(model_id) = decoded.model_id() {
        if state.registry.store().model(model_id).await?.is_some() {
            tracing::info!(
                request_id = decoded.request_id,
                model_id,
                "routing Cursor Run to BYOK provider"
            );
            true
        } else {
            tracing::info!(
                request_id = decoded.request_id,
                model_id,
                "routing Cursor Run to Cursor upstream"
            );
            false
        }
    } else if state.registry.local(&decoded.request_id).await.is_some() {
        true
    } else if state.registry.upstream(&decoded.request_id).await {
        false
    } else {
        trace.resume();
        trace.request(
            "bidi_request",
            body.clone(),
            trace_outcome(trace_metadata, false, "missing_transport", None),
        );
        return Err(crate::Error::Protocol(
            "first BidiAppend message must select a model".into(),
        ));
    };
    if first_model.is_some() {
        trace.begin(
            conversation_id.as_deref(),
            if local {
                "local_byok"
            } else {
                "cursor_official"
            },
            first_model.as_deref(),
        );
    } else {
        trace.resume();
    }
    if !local {
        if first_model.is_some() {
            state.registry.mark_upstream(&decoded.request_id).await;
        }
        trace.request(
            "bidi_request",
            body.clone(),
            trace_outcome(trace_metadata, true, "upstream", None),
        );
        return state
            .proxy
            .forward(Request::from_parts(parts, Body::from(body)))
            .await;
    }
    let parent = match parent_headers(&parts.headers) {
        Ok(parent) => parent,
        Err(error) => {
            trace.request(
                "bidi_request",
                body,
                trace_outcome(
                    trace_metadata,
                    false,
                    "invalid_parent",
                    Some(error.to_string()),
                ),
            );
            return Err(error);
        }
    };
    match bidi::append(&state.registry, decoded, parent).await {
        Ok(_) => trace.request(
            "bidi_request",
            body,
            trace_outcome(trace_metadata, true, "local", None),
        ),
        Err(error) => {
            trace.request(
                "bidi_request",
                body,
                trace_outcome(
                    trace_metadata,
                    false,
                    "command_rejected",
                    Some(error.to_string()),
                ),
            );
            return Err(error);
        }
    }
    Ok(http::proto_bytes(Bytes::new()))
}

fn trace_outcome(
    mut metadata: serde_json::Value,
    accepted: bool,
    route_outcome: &str,
    error: Option<String>,
) -> serde_json::Value {
    if let Some(metadata) = metadata.as_object_mut() {
        metadata.insert("accepted".into(), accepted.into());
        metadata.insert("route_outcome".into(), route_outcome.into());
        if let Some(error) = error {
            metadata.insert("error".into(), error.into());
        }
    }
    metadata
}

fn parent_headers(headers: &HeaderMap) -> Result<Option<TransportParent>> {
    let request_id = header_text(headers, "x-parent-request-id")?;
    let tool_call_id = header_text(headers, "x-parent-agent-tool-call-id")?;
    match (request_id, tool_call_id) {
        (None, None) => Ok(None),
        (Some(request_id), Some(tool_call_id)) => Ok(Some(TransportParent {
            request_id: request_id.into(),
            tool_call_id: tool_call_id.into(),
        })),
        // Cursor adds the two headers independently. Checkpoint projection
        // only consumes the tool call id, so a missing request id must not
        // reject the subagent run.
        (None, Some(tool_call_id)) => {
            tracing::warn!(
                tool_call_id,
                "Cursor subagent request has no x-parent-request-id; using the tool call id"
            );
            Ok(Some(TransportParent {
                request_id: tool_call_id.into(),
                tool_call_id: tool_call_id.into(),
            }))
        }
        (Some(request_id), None) => {
            tracing::warn!(
                request_id,
                "Cursor subagent request has no parent tool call id; treating it as a root run"
            );
            Ok(None)
        }
    }
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>> {
    headers
        .get(name)
        .map(|value| value.to_str())
        .transpose()
        .map_err(|error| crate::Error::Protocol(format!("invalid {name} header: {error}")))
}

#[cfg(test)]
mod parent_header_tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn accepts_a_tool_call_id_without_a_parent_request_id() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-parent-agent-tool-call-id",
            HeaderValue::from_static("call-1"),
        );

        let parent = parent_headers(&headers).unwrap().expect("parent");
        assert_eq!(parent.tool_call_id, "call-1");
        assert_eq!(parent.request_id, "call-1");
    }

    #[test]
    fn ignores_a_parent_request_id_without_a_tool_call_id() {
        let mut headers = HeaderMap::new();
        headers.insert("x-parent-request-id", HeaderValue::from_static("request-1"));

        assert!(parent_headers(&headers).unwrap().is_none());
    }

    #[test]
    fn keeps_both_parent_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-parent-request-id", HeaderValue::from_static("request-1"));
        headers.insert(
            "x-parent-agent-tool-call-id",
            HeaderValue::from_static("call-1"),
        );

        let parent = parent_headers(&headers).unwrap().expect("parent");
        assert_eq!(parent.request_id, "request-1");
        assert_eq!(parent.tool_call_id, "call-1");
    }
}
