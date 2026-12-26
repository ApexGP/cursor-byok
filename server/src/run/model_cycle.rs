//! Executes and consumes one streaming provider call.
use std::{collections::btree_map::Entry, collections::BTreeMap, time::Instant};

use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    model::{normalize_tool_name, ProviderReplayState, ToolCall, Usage},
    provider::{FinishReason, ModelEvent, ProviderStream},
};

use super::{RunEvent, RunFailure};

#[derive(Clone, Debug, PartialEq)]
pub struct ModelCycleResult {
    pub model_call_id: String,
    pub text: String,
    pub reasoning: String,
    pub replay_state: Option<ProviderReplayState>,
    pub calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
    pub finish_reason: FinishReason,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelCycleFailure {
    pub failure: RunFailure,
    pub partial_text: String,
    pub partial_reasoning: String,
    pub usage: Option<Usage>,
    pub retryable: bool,
}

struct OpenTool {
    call: ToolCall,
    ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendError {
    ClientClosed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventError {
    Protocol(&'static str),
    ClientClosed,
}

impl From<SendError> for EventError {
    fn from(error: SendError) -> Self {
        match error {
            SendError::ClientClosed => Self::ClientClosed,
        }
    }
}

pub async fn consume_model_cycle(
    mut stream: ProviderStream,
    client: Option<&mpsc::Sender<RunEvent>>,
    cancellation: &CancellationToken,
) -> std::result::Result<ModelCycleResult, Box<ModelCycleFailure>> {
    let mut model_call_id = None;
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut text_open = false;
    let mut thinking_started = None::<Instant>;
    let mut tools = BTreeMap::<usize, OpenTool>::new();
    let mut call_ids = std::collections::HashSet::new();
    let mut replay_state = None;
    let mut usage = None;
    let mut finish = None;

    loop {
        let next = tokio::select! {
            // Give the provider stream first chance to observe the shared token. Its
            // cancellation branch owns the HTTP response body and recorder cleanup.
            // The second branch remains a fallback for providers that ignore tokens.
            biased;
            next = stream.next() => next,
            _ = cancellation.cancelled() => {
                interrupt_cycle(client, text_open, thinking_started.take()).await;
                return Err(failure(
                    RunFailure::Client("run was cancelled".into()),
                    text,
                    reasoning,
                    usage,
                ));
            }
        };
        let Some(next) = next else {
            if cancellation.is_cancelled() {
                interrupt_cycle(client, text_open, thinking_started.take()).await;
                return Err(failure(
                    RunFailure::Client("run was cancelled".into()),
                    text,
                    reasoning,
                    usage,
                ));
            }
            break;
        };
        let event = match next {
            Ok(event) => event,
            Err(error) => {
                return Err(failure(error.into(), text, reasoning, usage));
            }
        };
        if finish.is_some() {
            return Err(failure(
                RunFailure::Protocol("provider emitted an event after Done".into()),
                text,
                reasoning,
                usage,
            ));
        }
        let result: std::result::Result<(), EventError> = match event {
            ModelEvent::Start { model_call_id: id } => {
                if model_call_id.replace(id).is_some() {
                    Err(EventError::Protocol("provider emitted duplicate Start"))
                } else {
                    Ok(())
                }
            }
            ModelEvent::TextStart => {
                if model_call_id.is_none() {
                    Err(EventError::Protocol(
                        "provider emitted content before Start",
                    ))
                } else if text_open {
                    Err(EventError::Protocol("provider emitted duplicate TextStart"))
                } else {
                    text_open = true;
                    send(client, RunEvent::TextStart).await.map_err(Into::into)
                }
            }
            ModelEvent::TextDelta(delta) => {
                if !text_open {
                    Err(EventError::Protocol(
                        "provider emitted TextDelta before TextStart",
                    ))
                } else {
                    text.push_str(&delta);
                    send(client, RunEvent::TextDelta(delta))
                        .await
                        .map_err(Into::into)
                }
            }
            ModelEvent::TextEnd => {
                if !text_open {
                    Err(EventError::Protocol(
                        "provider emitted TextEnd before TextStart",
                    ))
                } else {
                    text_open = false;
                    send(client, RunEvent::TextEnd).await.map_err(Into::into)
                }
            }
            ModelEvent::ThinkingStart => {
                if model_call_id.is_none() {
                    Err(EventError::Protocol(
                        "provider emitted content before Start",
                    ))
                } else if thinking_started.replace(Instant::now()).is_some() {
                    Err(EventError::Protocol(
                        "provider emitted duplicate ThinkingStart",
                    ))
                } else {
                    send(client, RunEvent::ThinkingStart)
                        .await
                        .map_err(Into::into)
                }
            }
            ModelEvent::ThinkingDelta(delta) => {
                if thinking_started.is_none() {
                    Err(EventError::Protocol(
                        "provider emitted ThinkingDelta before ThinkingStart",
                    ))
                } else {
                    reasoning.push_str(&delta);
                    send(client, RunEvent::ThinkingDelta(delta))
                        .await
                        .map_err(Into::into)
                }
            }
            ModelEvent::ThinkingEnd => {
                if let Some(started) = thinking_started.take() {
                    send(
                        client,
                        RunEvent::ThinkingEnd {
                            duration: started.elapsed(),
                        },
                    )
                    .await
                    .map_err(Into::into)
                } else {
                    Err(EventError::Protocol(
                        "provider emitted ThinkingEnd before ThinkingStart",
                    ))
                }
            }
            ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            } => {
                let name = normalize_tool_name(&name);
                let Some(model_call_id) = model_call_id.as_ref() else {
                    return Err(failure(
                        RunFailure::Protocol("provider emitted content before Start".into()),
                        text,
                        reasoning,
                        usage,
                    ));
                };
                match tools.entry(index) {
                    Entry::Occupied(_) => Err(EventError::Protocol("provider reused a tool index")),
                    Entry::Vacant(_) if !call_ids.insert(call_id.clone()) => {
                        Err(EventError::Protocol("provider reused a tool call_id"))
                    }
                    Entry::Vacant(entry) => {
                        entry.insert(OpenTool {
                            call: ToolCall {
                                index,
                                call_id: call_id.clone(),
                                model_call_id: model_call_id.clone(),
                                name: name.clone(),
                                arguments_text: String::new(),
                                arguments: serde_json::Value::Null,
                                argument_error: None,
                            },
                            ended: false,
                        });
                        send(
                            client,
                            RunEvent::ToolCallStart {
                                index,
                                call_id,
                                name,
                                model_call_id: model_call_id.clone(),
                            },
                        )
                        .await
                        .map_err(Into::into)
                    }
                }
            }
            ModelEvent::ToolCallArgumentsDelta { index, delta } => match tools.get_mut(&index) {
                Some(tool) if !tool.ended => {
                    tool.call.arguments_text.push_str(&delta);
                    send(client, RunEvent::ToolCallArgumentsDelta { index, delta })
                        .await
                        .map_err(Into::into)
                }
                Some(_) => Err(EventError::Protocol(
                    "provider emitted tool arguments after ToolCallEnd",
                )),
                None => Err(EventError::Protocol(
                    "provider emitted tool arguments for an unknown index",
                )),
            },
            ModelEvent::ToolCallEnd { index } => match tools.get_mut(&index) {
                Some(tool) if !tool.ended => {
                    let arguments = if tool.call.arguments_text.trim().is_empty() {
                        Ok(serde_json::json!({}))
                    } else {
                        serde_json::from_str(&tool.call.arguments_text)
                    };
                    match arguments {
                        Ok(arguments) if arguments.is_object() => {
                            tool.call.arguments = arguments;
                        }
                        Ok(_) => {
                            tool.call.arguments = serde_json::json!({});
                            tool.call.argument_error = Some(format!(
                                "{} arguments must be a JSON object",
                                tool.call.name
                            ));
                        }
                        Err(error) => {
                            tool.call.arguments = serde_json::json!({});
                            tool.call.argument_error = Some(format!(
                                "{} arguments are not valid JSON: {error}",
                                tool.call.name
                            ));
                        }
                    }
                    tool.ended = true;
                    send(client, RunEvent::ToolCallEnd { index })
                        .await
                        .map_err(Into::into)
                }
                Some(_) => Err(EventError::Protocol(
                    "provider emitted duplicate ToolCallEnd",
                )),
                None => Err(EventError::Protocol("provider ended an unknown tool index")),
            },
            ModelEvent::ProviderReplayState(state) => {
                if replay_state.replace(state).is_some() {
                    Err(EventError::Protocol(
                        "provider emitted duplicate ProviderReplayState",
                    ))
                } else {
                    Ok(())
                }
            }
            ModelEvent::Usage(value) => {
                if usage.replace(value).is_some() {
                    Err(EventError::Protocol("provider emitted duplicate Usage"))
                } else {
                    send(client, RunEvent::Usage(value))
                        .await
                        .map_err(Into::into)
                }
            }
            ModelEvent::Done(reason) => {
                if model_call_id.is_none() {
                    Err(EventError::Protocol(
                        "provider emitted content before Start",
                    ))
                } else if text_open
                    || thinking_started.is_some()
                    || tools.values().any(|tool| !tool.ended)
                {
                    Err(EventError::Protocol(
                        "provider emitted Done with an open content block",
                    ))
                } else {
                    finish = Some(reason);
                    Ok(())
                }
            }
        };
        if let Err(error) = result {
            let run_failure = match error {
                EventError::Protocol(message) => RunFailure::Protocol(message.into()),
                EventError::ClientClosed => {
                    RunFailure::Client("client event channel closed".into())
                }
            };
            return Err(failure(run_failure, text, reasoning, usage));
        }
    }

    let Some(finish_reason) = finish else {
        return Err(failure(
            RunFailure::provider("provider stream reached EOF before Done"),
            text,
            reasoning,
            usage,
        ));
    };
    let calls = tools
        .into_values()
        .map(|tool| tool.call)
        .collect::<Vec<_>>();
    if finish_reason == FinishReason::Length {
        return Err(terminal_failure(
            RunFailure::provider("model stopped before completing the response"),
            text,
            reasoning,
            usage,
        ));
    }
    let has_tool_calls = !calls.is_empty();
    if matches!(finish_reason, FinishReason::ToolUse) != has_tool_calls {
        return Err(failure(
            RunFailure::Protocol("finish reason and tool calls disagree".into()),
            text,
            reasoning,
            usage,
        ));
    }
    let model_call_id = model_call_id.ok_or_else(|| {
        failure(
            RunFailure::Protocol("provider completed without Start".into()),
            text.clone(),
            reasoning.clone(),
            usage,
        )
    })?;
    Ok(ModelCycleResult {
        model_call_id,
        text,
        reasoning,
        replay_state,
        calls,
        usage,
        finish_reason,
    })
}

async fn send(
    client: Option<&mpsc::Sender<RunEvent>>,
    event: RunEvent,
) -> std::result::Result<(), SendError> {
    let Some(client) = client else {
        return Ok(());
    };
    client
        .send(event)
        .await
        .map_err(|_| SendError::ClientClosed)
}

async fn interrupt_cycle(
    client: Option<&mpsc::Sender<RunEvent>>,
    text_open: bool,
    thinking_started: Option<Instant>,
) {
    let Some(client) = client else {
        return;
    };
    if text_open {
        let _ = send(Some(client), RunEvent::TextEnd).await;
    }
    if let Some(started) = thinking_started {
        let _ = send(
            Some(client),
            RunEvent::ThinkingEnd {
                duration: started.elapsed(),
            },
        )
        .await;
    }
}

fn failure(
    failure: RunFailure,
    partial_text: String,
    partial_reasoning: String,
    usage: Option<Usage>,
) -> Box<ModelCycleFailure> {
    let retryable = match &failure {
        RunFailure::Protocol(_) => true,
        RunFailure::Provider {
            message,
            http_status,
        } if is_rejected_request(*http_status, message) => false,
        RunFailure::Provider { .. } => true,
        RunFailure::Store(_) | RunFailure::Client(_) => false,
    };
    Box::new(ModelCycleFailure {
        failure,
        partial_text,
        partial_reasoning,
        usage,
        retryable,
    })
}

/// A rejected request (wrong key, unknown model, malformed or oversized body)
/// fails identically every time, so retrying it only delays the error the user
/// needs to see. Prefer the structured HTTP status when present, falling back
/// to parsing the `<label> <status>: <body>` head. 408, 425, and 429 stay
/// retryable.
fn is_rejected_request(http_status: Option<u16>, message: &str) -> bool {
    if let Some(status) = http_status {
        return (400..500).contains(&status) && !matches!(status, 408 | 425 | 429);
    }
    let head = message.split_once(": ").map_or(message, |(head, _)| head);
    head.split_whitespace().any(|token| {
        token.len() == 3
            && token.starts_with('4')
            && token.bytes().all(|byte| byte.is_ascii_digit())
            && !matches!(token, "408" | "425" | "429")
    })
}

fn terminal_failure(
    failure: RunFailure,
    partial_text: String,
    partial_reasoning: String,
    usage: Option<Usage>,
) -> Box<ModelCycleFailure> {
    Box::new(ModelCycleFailure {
        failure,
        partial_text,
        partial_reasoning,
        usage,
        retryable: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::Usage,
        provider::{FinishReason, ModelEvent},
    };
    use tokio_stream::wrappers::ReceiverStream;

    #[tokio::test]
    async fn provider_tool_names_are_normalized_when_received() {
        let events = vec![
            Ok(ModelEvent::Start {
                model_call_id: "call".into(),
            }),
            Ok(ModelEvent::ToolCallStart {
                index: 0,
                call_id: "tool-call".into(),
                name: "multi_tool_use.parallel".into(),
            }),
            Ok(ModelEvent::ToolCallEnd { index: 0 }),
            Ok(ModelEvent::Done(FinishReason::ToolUse)),
        ];
        let stream = Box::pin(tokio_stream::iter(events));
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(4);

        let result = consume_model_cycle(stream, Some(&event_tx), &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(result.calls[0].name, "multi_tool_use_parallel");
        assert!(matches!(
            event_rx.recv().await,
            Some(RunEvent::ToolCallStart { name, .. }) if name == "multi_tool_use_parallel"
        ));
    }

    #[tokio::test]
    async fn usage_is_forwarded_before_the_provider_call_finishes() {
        let (provider_tx, provider_rx) = tokio::sync::mpsc::channel(4);
        let stream = Box::pin(ReceiverStream::new(provider_rx));
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(4);
        let cancellation = CancellationToken::new();
        let cycle_cancellation = cancellation.clone();
        let cycle = tokio::spawn(async move {
            consume_model_cycle(stream, Some(&event_tx), &cycle_cancellation).await
        });
        let usage = Usage {
            input_tokens: Some(100),
            context_input_tokens: Some(100),
            output_tokens: Some(20),
            total_tokens: Some(120),
            ..Default::default()
        };

        provider_tx
            .send(Ok(ModelEvent::Start {
                model_call_id: "call".into(),
            }))
            .await
            .unwrap();
        provider_tx
            .send(Ok(ModelEvent::Usage(usage)))
            .await
            .unwrap();

        let event = tokio::time::timeout(std::time::Duration::from_secs(1), event_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, RunEvent::Usage(value) if value == usage));
        assert!(!cycle.is_finished(), "usage must arrive before Done");

        provider_tx
            .send(Ok(ModelEvent::Done(FinishReason::Stop)))
            .await
            .unwrap();
        drop(provider_tx);
        let result = cycle.await.unwrap().unwrap();
        assert_eq!(result.usage, Some(usage));
        assert!(event_rx.try_recv().is_err(), "usage must be forwarded once");
    }

    #[test]
    fn other_provider_errors_are_retryable() {
        let result = failure(
            RunFailure::provider_with_status(502, "Anthropic 502 Bad Gateway"),
            String::new(),
            String::new(),
            None,
        );
        assert!(result.retryable);
        let timeout = failure(
            RunFailure::provider_with_status(408, "Anthropic 408 Request Timeout"),
            String::new(),
            String::new(),
            None,
        );
        assert!(timeout.retryable);
        let rate_limit = failure(
            RunFailure::provider_with_status(429, "rate limited"),
            String::new(),
            String::new(),
            None,
        );
        assert!(rate_limit.retryable);
    }

    #[test]
    fn rejected_requests_are_not_retryable() {
        // Verbatim from a wedged conversation: eight retries of the same
        // over-limit prompt only delayed the error by forty seconds.
        let too_long = failure(
            RunFailure::provider(
                "Anthropic 400 Bad Request: {\"type\":\"error\",\"error\":{\"type\":\
                 \"invalid_request_error\",\"message\":\"prompt is too long: 1002148 \
                 tokens > 1000000 maximum\"}}",
            ),
            String::new(),
            String::new(),
            None,
        );
        assert!(!too_long.retryable);
        let unauthorized = failure(
            RunFailure::provider("OpenAI Chat 401 Unauthorized: invalid api key"),
            String::new(),
            String::new(),
            None,
        );
        assert!(!unauthorized.retryable);
        let structured_rejected = failure(
            RunFailure::provider_with_status(403, "upstream denied"),
            String::new(),
            String::new(),
            None,
        );
        assert!(!structured_rejected.retryable);
        // A status-looking number inside the body is not a status code.
        let body_number = failure(
            RunFailure::provider("Anthropic 502 Bad Gateway: upstream returned 400"),
            String::new(),
            String::new(),
            None,
        );
        assert!(body_number.retryable);
        let structured_502_with_400_text = failure(
            RunFailure::provider_with_status(502, "400 in message text"),
            String::new(),
            String::new(),
            None,
        );
        assert!(structured_502_with_400_text.retryable);
    }

    #[tokio::test]
    async fn client_disconnect_produces_non_retryable_client_failure() {
        for events in [
            vec![
                Ok(ModelEvent::Start {
                    model_call_id: "call".into(),
                }),
                Ok(ModelEvent::TextStart),
                Ok(ModelEvent::TextDelta("hello".into())),
            ],
            vec![
                Ok(ModelEvent::Start {
                    model_call_id: "call".into(),
                }),
                Ok(ModelEvent::ThinkingStart),
                Ok(ModelEvent::ThinkingDelta("plan".into())),
            ],
            vec![
                Ok(ModelEvent::Start {
                    model_call_id: "call".into(),
                }),
                Ok(ModelEvent::ToolCallStart {
                    index: 0,
                    call_id: "tool-1".into(),
                    name: "Read".into(),
                }),
            ],
        ] {
            let stream = Box::pin(tokio_stream::iter(events));
            let (event_tx, event_rx) = tokio::sync::mpsc::channel(1);
            drop(event_rx);

            let error = consume_model_cycle(stream, Some(&event_tx), &CancellationToken::new())
                .await
                .unwrap_err();

            assert!(
                matches!(error.failure, RunFailure::Client(_)),
                "expected RunFailure::Client, got {:?}",
                error.failure
            );
            assert!(
                !error.retryable,
                "client disconnect must never be marked retryable"
            );
        }
    }

    #[tokio::test]
    async fn silent_cycle_consumes_stream_and_cancels_without_client_channel() {
        let usage = Usage {
            input_tokens: Some(40),
            context_input_tokens: Some(40),
            output_tokens: Some(12),
            total_tokens: Some(52),
            ..Default::default()
        };
        let events = vec![
            Ok(ModelEvent::Start {
                model_call_id: "silent-call".into(),
            }),
            Ok(ModelEvent::ThinkingStart),
            Ok(ModelEvent::ThinkingDelta("plan".into())),
            Ok(ModelEvent::ThinkingEnd),
            Ok(ModelEvent::TextStart),
            Ok(ModelEvent::TextDelta("compact summary".into())),
            Ok(ModelEvent::TextEnd),
            Ok(ModelEvent::Usage(usage)),
            Ok(ModelEvent::Done(FinishReason::Stop)),
        ];
        let result = consume_model_cycle(
            Box::pin(tokio_stream::iter(events)),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(result.model_call_id, "silent-call");
        assert_eq!(result.reasoning, "plan");
        assert_eq!(result.text, "compact summary");
        assert_eq!(result.usage, Some(usage));
        assert_eq!(result.finish_reason, FinishReason::Stop);

        let (provider_tx, provider_rx) = tokio::sync::mpsc::channel(1);
        let cancellation = CancellationToken::new();
        let cycle_cancellation = cancellation.clone();
        let cycle = tokio::spawn(async move {
            consume_model_cycle(
                Box::pin(ReceiverStream::new(provider_rx)),
                None,
                &cycle_cancellation,
            )
            .await
        });
        provider_tx
            .send(Ok(ModelEvent::Start {
                model_call_id: "silent-cancel".into(),
            }))
            .await
            .unwrap();
        provider_tx.send(Ok(ModelEvent::TextStart)).await.unwrap();
        provider_tx
            .send(Ok(ModelEvent::TextDelta("partial".into())))
            .await
            .unwrap();
        tokio::task::yield_now().await;
        cancellation.cancel();
        let error = cycle.await.unwrap().unwrap_err();
        assert!(matches!(error.failure, RunFailure::Client(_)));
        assert!(!error.retryable);
    }

    #[tokio::test]
    async fn structured_provider_error_status_controls_retryability() {
        let rejected = consume_model_cycle(
            Box::pin(tokio_stream::iter(vec![Err(
                crate::Error::provider_with_status(400, "invalid request"),
            )])),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(rejected.failure.provider_http_status(), Some(400));
        assert!(!rejected.retryable);

        let rate_limited = consume_model_cycle(
            Box::pin(tokio_stream::iter(vec![Err(
                crate::Error::provider_with_status(429, "rate limited"),
            )])),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(rate_limited.failure.provider_http_status(), Some(429));
        assert!(rate_limited.retryable);
    }
}
