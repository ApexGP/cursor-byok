//! HTTP handler for Cursor's `WriteGitCommitMessage` RPC.
use std::time::Duration;

use axum::{
    body::Body,
    extract::State,
    http::{Request, Response},
};

use crate::{
    cursor::{
        protocol::{connect, proto::aiserver::v1 as ai},
        services::commit_message,
    },
    Result,
};

use super::{http, state::CursorApiState};

pub async fn write_git_commit_message(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let settings = state.registry.store().commit_settings().await?;
    if settings.is_direct() {
        return forward_direct(&state, request).await;
    }
    let (parts, body) = http::read_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
    let connect_timeout_ms = parts
        .headers
        .get("connect-timeout-ms")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    tracing::info!(?connect_timeout_ms, "write git commit message received");
    let request: ai::WriteGitCommitMessageRequest = connect::decode_unary(&body)?;
    let provider = state
        .registry
        .conversations()
        .dependencies()
        .provider
        .clone();
    let response = commit_message::generate_commit_message(
        state.registry.store(),
        provider,
        &settings,
        &request,
        connect_timeout_ms.map(Duration::from_millis),
    )
    .await?;
    Ok(http::proto_message(&response))
}

async fn forward_direct(state: &CursorApiState, request: Request<Body>) -> Result<Response<Body>> {
    let settings = state.registry.store().tab_settings().await?;
    match settings.service_url() {
        Some(service_url) => state.proxy.forward_to_service(request, service_url).await,
        None => state.proxy.forward(request).await,
    }
}
