//! Drives provider HTTP SSE streams, chunk recording, cancellation, and adapter finalization.
use std::future::ready;

use async_stream::try_stream;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

use super::{
    attempt::{send_once, Attempt},
    CallRecorder, ModelEvent, ProviderStream,
};

pub(crate) trait SseAdapter {
    fn label(&self) -> &'static str;

    fn handle_event(
        &mut self,
        event_name: &str,
        value: Value,
        out: &mut Vec<ModelEvent>,
    ) -> Result<()>;

    fn on_done_marker(&mut self) {}

    fn finish(&mut self, out: &mut Vec<ModelEvent>) -> Result<()>;
}

pub(crate) fn error_stream(error: Error) -> ProviderStream {
    Box::pin(futures_util::stream::once(ready(Err(error))))
}

async fn send_sse_request<F>(
    label: &str,
    request_headers: Value,
    body: Value,
    build_request: F,
    recorder: Option<&CallRecorder>,
    cancellation: &CancellationToken,
) -> Result<Attempt>
where
    F: FnOnce(&Value) -> reqwest::RequestBuilder,
{
    if let Some(recorder) = recorder {
        recorder.request(request_headers, &body).await?;
    }
    send_once(label, || build_request(&body), cancellation, recorder).await
}

pub(crate) fn drive_sse_stream<A, F>(
    call_id: String,
    request_headers: Value,
    body: Value,
    build_request: F,
    recorder: Option<CallRecorder>,
    cancellation: CancellationToken,
    mut adapter: A,
) -> ProviderStream
where
    A: SseAdapter + Send + 'static,
    F: FnOnce(&Value) -> reqwest::RequestBuilder + Send + 'static,
{
    Box::pin(try_stream! {
        let label = adapter.label();
        let attempt = send_sse_request(
            label,
            request_headers,
            body,
            build_request,
            recorder.as_ref(),
            &cancellation,
        )
        .await?;
        let Attempt::Response(response) = attempt else {
            return;
        };
        yield ModelEvent::Start {
            model_call_id: call_id,
        };
        let chunks = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(Error::from))
            .then(move |chunk| {
                let recorder = recorder.clone();
                async move {
                    let chunk = chunk?;
                    if let Some(recorder) = recorder {
                        recorder.response_chunk(&chunk).await?;
                    }
                    Ok::<_, Error>(chunk)
                }
            });
        let source = chunks.eventsource();
        futures_util::pin_mut!(source);
        let mut emitted = Vec::new();
        let mut loop_iteration: u64 = 0;
        loop {
            loop_iteration += 1;
            let event = tokio::select! {
                _ = cancellation.cancelled() => {
                    tracing::debug!(
                        provider = label,
                        iteration = loop_iteration,
                        "provider SSE stream cancelled"
                    );
                    return;
                }
                event = source.next() => event,
            };
            let Some(event) = event else {
                tracing::debug!(
                    provider = label,
                    iteration = loop_iteration,
                    "provider SSE stream ended"
                );
                break;
            };
            let event = event.map_err(|error| {
                tracing::debug!(
                    provider = label,
                    iteration = loop_iteration,
                    error = %error,
                    "provider SSE event failed"
                );
                map_sse_error(label, error)
            })?;
            if event.data == "[DONE]" {
                adapter.on_done_marker();
                break;
            }
            let value: Value = serde_json::from_str(&event.data)?;
            if let Some(error) = provider_event_error(label, &value) {
                Err(error)?;
            }
            emitted.clear();
            let result = adapter.handle_event(&event.event, value, &mut emitted);
            for model_event in emitted.drain(..) {
                yield model_event;
            }
            result?;
        }
        emitted.clear();
        let result = adapter.finish(&mut emitted);
        for model_event in emitted.drain(..) {
            yield model_event;
        }
        result?;
    })
}

fn map_sse_error(
    label: &str,
    error: eventsource_stream::EventStreamError<crate::Error>,
) -> crate::Error {
    match error {
        eventsource_stream::EventStreamError::Transport(error) => error,
        eventsource_stream::EventStreamError::Utf8(error) => {
            crate::Error::provider(format!("{label} SSE UTF-8 error: {error}"))
        }
        eventsource_stream::EventStreamError::Parser(error) => {
            crate::Error::provider(format!("{label} SSE parse error: {error}"))
        }
    }
}

fn provider_event_error(label: &str, value: &Value) -> Option<crate::Error> {
    let kind = value.get("type").and_then(Value::as_str);
    let direct_error = value.get("error").filter(|error| !error.is_null());
    if !matches!(kind, Some("error" | "response.failed")) && direct_error.is_none() {
        return None;
    }

    let message = value
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/error/message").and_then(Value::as_str))
        .or_else(|| {
            value
                .pointer("/response/error/message")
                .and_then(Value::as_str)
        })
        .or_else(|| direct_error.and_then(Value::as_str))
        .or_else(|| value.pointer("/response/error").and_then(Value::as_str))
        .unwrap_or("provider returned an error event without a message");

    Some(crate::Error::provider(format!("{label} error: {message}")))
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::provider::FinishReason;

    #[derive(Default)]
    struct TestAdapter {
        saw_done: bool,
    }

    impl SseAdapter for TestAdapter {
        fn label(&self) -> &'static str {
            "Test Provider"
        }

        fn handle_event(
            &mut self,
            _event_name: &str,
            value: Value,
            out: &mut Vec<ModelEvent>,
        ) -> Result<()> {
            if let Some(text) = value.get("delta").and_then(Value::as_str) {
                out.push(ModelEvent::TextDelta(text.into()));
            }
            Ok(())
        }

        fn on_done_marker(&mut self) {
            self.saw_done = true;
        }

        fn finish(&mut self, out: &mut Vec<ModelEvent>) -> Result<()> {
            if self.saw_done {
                out.push(ModelEvent::Done(FinishReason::Stop));
                Ok(())
            } else {
                Err(Error::provider("missing [DONE] marker"))
            }
        }
    }

    async fn serve_raw(response: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await;
            socket.write_all(response).await.unwrap();
        });
        format!("http://{address}")
    }

    fn no_proxy_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    #[test]
    fn sse_transport_errors_are_not_relabelled_as_parse_errors() {
        let error = map_sse_error(
            "test provider",
            eventsource_stream::EventStreamError::Transport(crate::Error::provider(
                "connection closed",
            )),
        );

        let crate::Error::Provider { message, .. } = error else {
            panic!("transport error category must be preserved");
        };
        assert_eq!(message, "connection closed");
    }

    #[test]
    fn provider_error_events_extract_flat_and_nested_messages() {
        assert_provider_error(
            "OpenAI Responses",
            serde_json::json!({
                "type": "error",
                "message": "Internal error during token generation"
            }),
            "OpenAI Responses error: Internal error during token generation",
        );
        assert_provider_error(
            "OpenAI Chat",
            serde_json::json!({
                "error": {"message": "quota exceeded", "type": "server_error"}
            }),
            "OpenAI Chat error: quota exceeded",
        );
        assert_provider_error(
            "Anthropic",
            serde_json::json!({
                "type": "error",
                "error": {"type": "overloaded_error", "message": "Overloaded"}
            }),
            "Anthropic error: Overloaded",
        );
        assert_provider_error(
            "OpenAI Responses",
            serde_json::json!({
                "type": "response.failed",
                "response": {"error": {"message": "generation failed"}}
            }),
            "OpenAI Responses error: generation failed",
        );
    }

    #[test]
    fn successful_provider_events_are_not_errors() {
        assert!(provider_event_error(
            "OpenAI Responses",
            &serde_json::json!({"type": "response.completed", "error": null})
        )
        .is_none());
    }

    #[tokio::test]
    async fn drive_sse_stream_emits_start_deltas_and_done_marker_finish() {
        let url = serve_raw(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
              data: {\"delta\":\"hello\"}\n\n\
              data: [DONE]\n\n",
        )
        .await;
        let client = no_proxy_client();
        let stream = drive_sse_stream(
            "call-1".into(),
            serde_json::json!({}),
            serde_json::json!({}),
            move |body| client.post(&url).json(body),
            None,
            CancellationToken::new(),
            TestAdapter::default(),
        );

        let events = stream
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            events,
            vec![
                ModelEvent::Start {
                    model_call_id: "call-1".into()
                },
                ModelEvent::TextDelta("hello".into()),
                ModelEvent::Done(FinishReason::Stop),
            ]
        );
    }

    #[tokio::test]
    async fn drive_sse_stream_surfaces_provider_error_events() {
        let url = serve_raw(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
              data: {\"type\":\"error\",\"message\":\"rate limited\"}\n\n",
        )
        .await;
        let client = no_proxy_client();
        let stream = drive_sse_stream(
            "call-2".into(),
            serde_json::json!({}),
            serde_json::json!({}),
            move |body| client.post(&url).json(body),
            None,
            CancellationToken::new(),
            TestAdapter::default(),
        );

        let items = stream.collect::<Vec<_>>().await;
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].as_ref().unwrap(),
            &ModelEvent::Start {
                model_call_id: "call-2".into()
            }
        );
        let err = items[1].as_ref().unwrap_err();
        assert!(matches!(
            err,
            Error::Provider { message, http_status: None }
                if message == "Test Provider error: rate limited"
        ));
    }

    #[tokio::test]
    async fn drive_sse_stream_preserves_http_status_from_send_once() {
        let url = serve_raw(
            b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 9\r\nConnection: close\r\n\r\nslow down",
        )
        .await;
        let client = no_proxy_client();
        let stream = drive_sse_stream(
            "call-3".into(),
            serde_json::json!({}),
            serde_json::json!({}),
            move |body| client.post(&url).json(body),
            None,
            CancellationToken::new(),
            TestAdapter::default(),
        );

        let items = stream.collect::<Vec<_>>().await;
        assert_eq!(items.len(), 1);
        let err = items[0].as_ref().unwrap_err();
        assert_eq!(err.provider_http_status(), Some(429));
    }

    #[tokio::test]
    async fn drive_sse_stream_stops_cleanly_on_cancellation() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                      data: {\"delta\":\"first\"}\n\n",
                )
                .await
                .unwrap();
            let _ = release_rx.await;
        });

        let client = no_proxy_client();
        let url = format!("http://{address}");
        let cancellation = CancellationToken::new();
        let mut stream = drive_sse_stream(
            "call-4".into(),
            serde_json::json!({}),
            serde_json::json!({}),
            move |body| client.post(&url).json(body),
            None,
            cancellation.clone(),
            TestAdapter::default(),
        );

        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            ModelEvent::Start {
                model_call_id: "call-4".into()
            }
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            ModelEvent::TextDelta("first".into())
        );
        cancellation.cancel();
        assert!(stream.next().await.is_none());
        let _ = release_tx.send(());
    }

    fn assert_provider_error(label: &str, value: Value, expected: &str) {
        let Some(crate::Error::Provider { message, .. }) = provider_event_error(label, &value)
        else {
            panic!("expected provider error");
        };
        assert_eq!(message, expected);
    }
}
