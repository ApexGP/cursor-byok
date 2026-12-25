//! Bounded request body readers and binary/JSON response helpers for Cursor RPCs.
use axum::{
    body::{to_bytes, Body, Bytes},
    http::{header, request::Parts, HeaderValue, Request, Response, StatusCode},
};
use prost::Message;

use crate::{Error, Result};

/// Maximum buffered body size for control-plane RPCs (metadata, account,
/// model catalog, rules, commit message, Statsig, RunSSE).
pub const MAX_CONTROL_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Maximum buffered body size for Agent `BidiAppend` requests, which may carry
/// inline images or large pre-fetched conversation blobs.
pub const MAX_BIDI_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Splits `request` and reads its body up to `max_bytes`.
pub async fn read_body(request: Request<Body>, max_bytes: usize) -> Result<(Parts, Bytes)> {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, max_bytes)
        .await
        .map_err(|error| Error::Protocol(format!("cannot read request body: {error}")))?;
    Ok((parts, bytes))
}

/// Drains `request` body up to `max_bytes` before returning a local response so
/// HTTP/1.1 and HTTP/2 clients do not observe a premature stream reset.
pub async fn consume_body(request: Request<Body>, max_bytes: usize) -> Result<()> {
    to_bytes(request.into_body(), max_bytes)
        .await
        .map_err(|error| Error::Protocol(format!("cannot read request body: {error}")))?;
    Ok(())
}

/// Builds a `200 OK` `application/proto` response with an explicit `Content-Length`.
pub fn proto_bytes(body: impl Into<Bytes>) -> Response<Body> {
    binary_response("application/proto", body.into())
}

/// Encodes `message` as bare protobuf and wraps it in `proto_bytes`.
pub fn proto_message(message: &impl Message) -> Response<Body> {
    proto_bytes(message.encode_to_vec())
}

/// Builds a `200 OK` `application/json` response with an explicit `Content-Length`.
pub fn json_bytes(body: impl Into<Bytes>) -> Response<Body> {
    binary_response("application/json", body.into())
}

fn binary_response(content_type: &'static str, body: Bytes) -> Response<Body> {
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).expect("body length is a valid header value"),
    );
    response
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    use futures_util::stream;

    use super::*;

    #[derive(Clone, Copy, PartialEq, Message)]
    struct EmptyMessage {}

    #[tokio::test]
    async fn consume_body_drains_request_stream_before_returning() {
        let polled = Arc::new(AtomicBool::new(false));
        let observed = polled.clone();
        let body = Body::from_stream(stream::once(async move {
            observed.store(true, Ordering::SeqCst);
            Ok::<_, std::convert::Infallible>(Bytes::from_static(b"request"))
        }));

        consume_body(Request::new(body), MAX_CONTROL_BODY_BYTES)
            .await
            .unwrap();

        assert!(polled.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn read_body_rejects_payloads_exceeding_limit() {
        let request = Request::new(Body::from(vec![b'x'; 32]));
        let error = read_body(request, 16).await.unwrap_err();
        assert!(matches!(error, Error::Protocol(_)));
    }

    #[tokio::test]
    async fn proto_message_sets_bare_protobuf_headers_and_length() {
        let response = proto_message(&EmptyMessage {});
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/proto"))
        );
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "0");
        let body = to_bytes(response.into_body(), MAX_CONTROL_BODY_BYTES)
            .await
            .unwrap();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn json_bytes_sets_json_content_type_and_length() {
        let response = json_bytes(Bytes::from_static(br#"{"ok":true}"#));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json"))
        );
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "11");
    }
}
