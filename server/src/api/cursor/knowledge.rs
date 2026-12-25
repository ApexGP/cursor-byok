//! HTTP adapters for Cursor KnowledgeBase RPCs and their proxy upstream bridge.
use std::{future::Future, pin::Pin};

use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{header, request::Parts, HeaderMap, HeaderValue, Method, Request, Response},
};
use parking_lot::Mutex;

use crate::{
    cursor::{
        protocol::connect,
        routes::UPSTREAM_URL_HEADER,
        services::knowledge::{
            KnowledgeBaseAddRequest, KnowledgeBaseListRequest, KnowledgeBaseRemoveRequest,
            KnowledgeBaseUpdateRequest, KnowledgeOutcome, KnowledgeUpstream,
        },
    },
    Result,
};

use super::{
    http,
    proxy::{BufferedResponse, CursorProxy},
    state::CursorApiState,
};

pub async fn add(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = http::read_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
    let message: KnowledgeBaseAddRequest = connect::decode_unary(&body)?;
    let upstream = ProxyKnowledgeUpstream::new(state.proxy.clone(), "add", parts, body);
    match state.knowledge.add(&upstream, message).await? {
        KnowledgeOutcome::Upstream(body) => Ok(upstream.into_response(body)),
        KnowledgeOutcome::Local(reply) => Ok(http::proto_message(&reply)),
    }
}

pub async fn list(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = http::read_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
    let message: KnowledgeBaseListRequest = connect::decode_unary(&body)?;
    let upstream = ProxyKnowledgeUpstream::new(state.proxy.clone(), "list", parts, body);
    match state.knowledge.list(&upstream, message).await? {
        KnowledgeOutcome::Upstream(body) => Ok(upstream.into_response(body)),
        KnowledgeOutcome::Local(reply) => Ok(http::proto_message(&reply)),
    }
}

pub async fn update(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = http::read_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
    let message: KnowledgeBaseUpdateRequest = connect::decode_unary(&body)?;
    let upstream = ProxyKnowledgeUpstream::new(state.proxy.clone(), "update", parts, body);
    match state.knowledge.update(&upstream, message).await? {
        KnowledgeOutcome::Upstream(body) => Ok(upstream.into_response(body)),
        KnowledgeOutcome::Local(reply) => Ok(http::proto_message(&reply)),
    }
}

pub async fn remove(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = http::read_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
    let message: KnowledgeBaseRemoveRequest = connect::decode_unary(&body)?;
    let upstream = ProxyKnowledgeUpstream::new(state.proxy.clone(), "remove", parts, body);
    match state.knowledge.remove(&upstream, message).await? {
        KnowledgeOutcome::Upstream(body) => Ok(upstream.into_response(body)),
        KnowledgeOutcome::Local(reply) => Ok(http::proto_message(&reply)),
    }
}

/// Bridges `KnowledgeUpstream` to `CursorProxy`, preserving the original
/// HTTP response status and headers when upstream handles the request.
pub struct ProxyKnowledgeUpstream {
    proxy: CursorProxy,
    operation: &'static str,
    headers: HeaderMap,
    pending_request: Mutex<Option<(Parts, Bytes)>>,
    upstream_response: Mutex<Option<BufferedResponse>>,
}

impl ProxyKnowledgeUpstream {
    pub fn new(proxy: CursorProxy, operation: &'static str, parts: Parts, body: Bytes) -> Self {
        let headers = parts.headers.clone();
        Self {
            proxy,
            operation,
            headers,
            pending_request: Mutex::new(Some((parts, body))),
            upstream_response: Mutex::new(None),
        }
    }

    pub fn into_response(self, fallback_body: Bytes) -> Response<Body> {
        match self.upstream_response.into_inner() {
            Some(response) => response.into_response(),
            None => http::proto_bytes(fallback_body),
        }
    }
}

impl KnowledgeUpstream for ProxyKnowledgeUpstream {
    fn forward_current(&self) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + '_>> {
        Box::pin(async move {
            let (parts, body) = self.pending_request.lock().take()?;
            let request = Request::from_parts(parts, Body::from(body));
            match self.proxy.forward_buffered(request).await {
                Ok(response) if response.status.is_success() => {
                    let body = response.body.clone();
                    *self.upstream_response.lock() = Some(response);
                    Some(body)
                }
                Ok(response) => {
                    tracing::warn!(
                        operation = self.operation,
                        status = %response.status,
                        "rules upstream rejected request; falling back locally"
                    );
                    None
                }
                Err(error) => {
                    tracing::warn!(
                        operation = self.operation,
                        %error,
                        "rules upstream unavailable; falling back locally"
                    );
                    None
                }
            }
        })
    }

    fn replay_unary<'a>(
        &'a self,
        path: &'static str,
        payload: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + 'a>> {
        Box::pin(async move {
            let mut headers = self.headers.clone();
            // 模板里的上游 URL 头指向原始 RPC 路径,必须移除才能命中回放路径。
            headers.remove(UPSTREAM_URL_HEADER);
            headers.remove(header::CONTENT_LENGTH);
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/proto"),
            );
            let mut request = Request::new(Body::from(payload));
            *request.method_mut() = Method::POST;
            *request.uri_mut() = path.parse().expect("replay path is a valid URI");
            *request.headers_mut() = headers;

            match self.proxy.forward_buffered(request).await {
                Ok(response) if response.status.is_success() => Some(response.body),
                Ok(response) => {
                    tracing::warn!(
                        path,
                        status = %response.status,
                        "rules journal replay rejected by upstream"
                    );
                    None
                }
                Err(error) => {
                    tracing::warn!(path, %error, "rules journal replay cannot reach upstream");
                    None
                }
            }
        })
    }
}
