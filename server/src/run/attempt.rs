//! Executes one logical model call across streaming, command interruption, and retries.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::{
    model::{CheckpointId, ModelInvocation, ModelRequest, PreparedRun, Usage},
    provider::Provider,
    store::{ContextUsageAnchor, Store},
};

use super::{
    commit, compaction, consume_model_cycle, messages,
    model_retry::{should_retry, MAX_MODEL_RETRIES, MODEL_RETRY_DELAY},
    MessageBatch, ModelCycleResult, RunCommand, RunEvent, RunFailure, RunOutcome, RunPort,
};

pub(super) struct AttemptParams<'a> {
    pub store: &'a Store,
    pub provider: &'a dyn Provider,
    pub prepared: &'a PreparedRun,
    pub checkpoint: CheckpointId,
    pub provider_call_index: u64,
    pub request: ModelRequest,
    pub anchored_messages: usize,
    pub can_overflow_compact: bool,
}

pub(super) struct AttemptUsage<'a> {
    pub context_usage_anchor: &'a mut Option<ContextUsageAnchor>,
    pub total: &'a mut Option<Usage>,
}

pub(super) enum AttemptOutcome {
    Completed {
        cycle: Box<ModelCycleResult>,
        pending_insertions: Vec<MessageBatch>,
    },
    Interrupted {
        checkpoint: CheckpointId,
    },
    ContextOverflow {
        pending_insertions: Vec<MessageBatch>,
    },
}

pub(super) async fn execute(
    params: AttemptParams<'_>,
    client: &mut RunPort,
    cancellation: &CancellationToken,
    usage: AttemptUsage<'_>,
) -> std::result::Result<AttemptOutcome, RunOutcome> {
    execute_with_retry_delay(params, client, cancellation, usage, MODEL_RETRY_DELAY).await
}

async fn execute_with_retry_delay(
    params: AttemptParams<'_>,
    client: &mut RunPort,
    cancellation: &CancellationToken,
    mut usage: AttemptUsage<'_>,
    retry_delay: Duration,
) -> std::result::Result<AttemptOutcome, RunOutcome> {
    let mut retries = 0_u32;
    let mut pending_insertions = Vec::new();
    let cycle = 'attempt: loop {
        let call_id = if retries == 0 {
            format!("{}:{}", params.prepared.run_id, params.provider_call_index)
        } else {
            format!(
                "{}:{}:retry-{retries}",
                params.prepared.run_id, params.provider_call_index
            )
        };
        let invocation = ModelInvocation {
            call_id,
            run_id: params.prepared.run_id.to_string(),
            conversation_id: params.prepared.conversation_id.to_string(),
            provider_call_index: params.provider_call_index,
            request: params.request.clone(),
        };
        let cycle_cancellation = cancellation.child_token();
        let cycle_events = client.events.clone();
        let cycle = consume_model_cycle(
            params
                .provider
                .stream(invocation, cycle_cancellation.clone()),
            Some(&cycle_events),
            &cycle_cancellation,
        );
        tokio::pin!(cycle);
        let cycle = loop {
            tokio::select! {
                biased;
                command = client.commands.recv() => {
                    let interruption = match command {
                        Some(RunCommand::InsertMessages(insertion)) => {
                            pending_insertions.push(insertion);
                            continue;
                        }
                        Some(RunCommand::BreakMessages(messages)) => messages,
                        Some(RunCommand::Cancel) => {
                            cycle_cancellation.cancel();
                            let _ = cycle.await;
                            let _ = commit::emit(client, RunEvent::CycleInterrupted).await;
                            return Err(RunOutcome::Cancelled);
                        }
                        Some(RunCommand::ToolResult(_)) => {
                            cycle_cancellation.cancel();
                            let _ = cycle.await;
                            let _ = commit::emit(client, RunEvent::CycleInterrupted).await;
                            return Err(RunOutcome::Failed(RunFailure::Protocol(
                                "received a tool result while the model was running".into(),
                            )));
                        }
                        None => {
                            cycle_cancellation.cancel();
                            let _ = cycle.await;
                            let _ = commit::emit(client, RunEvent::CycleInterrupted).await;
                            return Err(commit::client_failure());
                        }
                    };
                    cycle_cancellation.cancel();
                    let interrupted = cycle.await;
                    let cycle_usage = match interrupted {
                        Ok(cycle) => cycle.usage,
                        Err(failure) => failure.usage,
                    };
                    record_cycle_usage(&mut usage, cycle_usage, params.anchored_messages);
                    let checkpoint = handle_break_messages(
                        &params,
                        client,
                        cancellation,
                        pending_insertions,
                        interruption,
                    )
                    .await?;
                    return Ok(AttemptOutcome::Interrupted { checkpoint });
                }
                result = &mut cycle => break result,
            }
        };
        match cycle {
            Ok(cycle) => break 'attempt cycle,
            Err(cycle_failure) => {
                cycle_cancellation.cancel();
                record_cycle_usage(&mut usage, cycle_failure.usage, params.anchored_messages);
                if cancellation.is_cancelled() {
                    let _ = commit::emit(client, RunEvent::CycleInterrupted).await;
                    return Err(RunOutcome::Cancelled);
                }
                // The estimate that cleared the compaction check can still land
                // over the real limit: it trails the provider's own count by
                // whatever the request adds after the anchor was taken. The
                // provider is the authority, so treat its refusal as the
                // trigger the estimate missed. Without this a conversation that
                // crosses the line is wedged: every retry rebuilds the same
                // prompt and gets the same refusal.
                if params.can_overflow_compact
                    && matches!(
                        &cycle_failure.failure,
                        RunFailure::Provider { message, .. }
                        if compaction::is_context_overflow(message)
                    )
                {
                    tracing::warn!(
                        provider_call_index = params.provider_call_index,
                        checkpoint_id = params.checkpoint.0,
                        "provider rejected the prompt as over-limit; compacting and retrying"
                    );
                    return Ok(AttemptOutcome::ContextOverflow { pending_insertions });
                }
                if !should_retry(&cycle_failure, retries) {
                    return Err(RunOutcome::Failed(cycle_failure.failure));
                }
                retries += 1;
                let message = commit::failure_message(&cycle_failure.failure);
                tracing::warn!(
                    provider_call_index = params.provider_call_index,
                    retries,
                    max_retries = MAX_MODEL_RETRIES,
                    delay_ms = retry_delay.as_millis() as u64,
                    %message,
                    checkpoint_id = params.checkpoint.0,
                    "model attempt failed; retrying from current checkpoint"
                );
                commit::emit(
                    client,
                    RunEvent::ModelAttemptFailed {
                        attempt: retries,
                        message,
                    },
                )
                .await?;

                if let Some(checkpoint) = wait_for_retry_backoff(
                    &params,
                    client,
                    cancellation,
                    retry_delay,
                    &mut pending_insertions,
                )
                .await?
                {
                    return Ok(AttemptOutcome::Interrupted { checkpoint });
                }
            }
        }
    };
    record_cycle_usage(&mut usage, cycle.usage, params.anchored_messages);
    if cancellation.is_cancelled() {
        let _ = commit::emit(client, RunEvent::CycleInterrupted).await;
        return Err(RunOutcome::Cancelled);
    }
    Ok(AttemptOutcome::Completed {
        cycle: Box::new(cycle),
        pending_insertions,
    })
}

async fn wait_for_retry_backoff(
    params: &AttemptParams<'_>,
    client: &mut RunPort,
    cancellation: &CancellationToken,
    retry_delay: Duration,
    pending_insertions: &mut Vec<MessageBatch>,
) -> std::result::Result<Option<CheckpointId>, RunOutcome> {
    let delay = tokio::time::sleep(retry_delay);
    tokio::pin!(delay);
    loop {
        tokio::select! {
            biased;
            command = client.commands.recv() => {
                let interruption = match command {
                    Some(RunCommand::InsertMessages(insertion)) => {
                        pending_insertions.push(insertion);
                        continue;
                    }
                    Some(RunCommand::BreakMessages(messages)) => messages,
                    Some(RunCommand::Cancel) => {
                        let _ = commit::emit(client, RunEvent::CycleInterrupted).await;
                        return Err(RunOutcome::Cancelled);
                    }
                    Some(RunCommand::ToolResult(_)) => {
                        return Err(RunOutcome::Failed(RunFailure::Protocol(
                            "received a tool result while waiting to retry the model".into(),
                        )));
                    }
                    None => return Err(commit::client_failure()),
                };
                let checkpoint = handle_break_messages(
                    params,
                    client,
                    cancellation,
                    std::mem::take(pending_insertions),
                    interruption,
                )
                .await?;
                return Ok(Some(checkpoint));
            }
            _ = cancellation.cancelled() => {
                let _ = commit::emit(client, RunEvent::CycleInterrupted).await;
                return Err(RunOutcome::Cancelled);
            }
            _ = &mut delay => return Ok(None),
        }
    }
}

async fn handle_break_messages(
    params: &AttemptParams<'_>,
    client: &RunPort,
    cancellation: &CancellationToken,
    pending_insertions: Vec<MessageBatch>,
    interruption: MessageBatch,
) -> std::result::Result<CheckpointId, RunOutcome> {
    commit::emit(client, RunEvent::CycleInterrupted).await?;
    if cancellation.is_cancelled() {
        return Err(RunOutcome::Cancelled);
    }
    let checkpoint = messages::append_batches(
        params.store,
        params.prepared,
        client,
        cancellation,
        params.checkpoint,
        pending_insertions,
    )
    .await?
    .0;
    let checkpoint = messages::append_batches(
        params.store,
        params.prepared,
        client,
        cancellation,
        checkpoint,
        vec![interruption],
    )
    .await?
    .0;
    Ok(checkpoint)
}

fn record_cycle_usage(
    usage: &mut AttemptUsage<'_>,
    cycle_usage: Option<Usage>,
    anchored_messages: usize,
) {
    let Some(cycle_usage) = cycle_usage else {
        return;
    };
    if let Some(context_input_tokens) = cycle_usage.context_input_tokens {
        *usage.context_usage_anchor = Some(ContextUsageAnchor {
            context_input_tokens,
            message_count: anchored_messages,
        });
    }
    accumulate_usage(usage.total, cycle_usage);
}

pub(super) fn accumulate_usage(total: &mut Option<Usage>, usage: Usage) {
    match total {
        Some(total) => *total += usage,
        None => *total = Some(usage),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        },
    };

    use tokio::sync::Notify;

    use super::*;
    use crate::{
        model::{
            CanonicalMessage, ConversationId, ModelSpec, Origin, PromptSpec, Role, RunAction,
            RunId, RunKind,
        },
        provider::{FinishReason, ModelEvent, ProviderStream},
        run::{channel, CommandResult, CommitCause},
    };

    enum FakeStream {
        Events(Vec<crate::Result<ModelEvent>>),
        Pending(Arc<Notify>),
    }

    struct FakeProvider {
        responses: Mutex<VecDeque<FakeStream>>,
        calls: AtomicUsize,
    }

    impl FakeProvider {
        fn new(responses: Vec<FakeStream>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Provider for FakeProvider {
        fn stream(
            &self,
            _invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let next = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("configured fake stream");
            match next {
                FakeStream::Events(events) => Box::pin(tokio_stream::iter(events)),
                FakeStream::Pending(started) => {
                    started.notify_one();
                    Box::pin(futures_util::stream::pending())
                }
            }
        }
    }

    async fn setup_claimed(run_id: &str) -> (Store, PreparedRun, CheckpointId) {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let conversation_id = ConversationId::new(format!("conv-{run_id}"));
        let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
        let prepared = PreparedRun {
            run_id: RunId::new(run_id),
            cursor_request_id: None,
            conversation_id,
            kind: RunKind::Root,
            model: ModelSpec::new("test-model"),
            prompt: PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            initial_messages: Vec::new(),
            action: RunAction::Start,
            base_checkpoint_id,
        };
        let claimed = store.claim_run(&prepared).await.unwrap();
        (store, prepared, claimed.head_checkpoint_id)
    }

    fn empty_request(prepared: &PreparedRun) -> ModelRequest {
        ModelRequest {
            prompt: prepared.prompt.clone(),
            model: prepared.model.clone(),
            history: Vec::new(),
        }
    }

    fn runtime_message(event_id: &str, text: &str) -> CanonicalMessage {
        let mut message = CanonicalMessage::text(
            format!("runtime:{event_id}"),
            Role::User,
            Origin::Runtime,
            text,
        );
        message.runtime_event_id = Some(event_id.into());
        message
    }

    #[tokio::test]
    async fn non_retryable_4xx_terminates_immediately_without_retry() {
        let (store, prepared, checkpoint) = setup_claimed("attempt-4xx").await;
        let provider = FakeProvider::new(vec![FakeStream::Events(vec![Err(
            crate::Error::provider_with_status(400, "invalid parameter"),
        )])]);
        let (mut port, mut session, handle) = channel(prepared.run_id.clone(), 16);
        let mut anchor = None;
        let mut total = None;

        let result = execute_with_retry_delay(
            AttemptParams {
                store: &store,
                provider: &provider,
                prepared: &prepared,
                checkpoint,
                provider_call_index: 1,
                request: empty_request(&prepared),
                anchored_messages: 0,
                can_overflow_compact: false,
            },
            &mut port,
            &handle.cancellation(),
            AttemptUsage {
                context_usage_anchor: &mut anchor,
                total: &mut total,
            },
            Duration::from_millis(5),
        )
        .await;

        assert!(matches!(
            result,
            Err(RunOutcome::Failed(RunFailure::Provider {
                http_status: Some(400),
                ..
            }))
        ));
        assert_eq!(provider.calls(), 1);
        assert!(session.events.try_recv().is_err());
    }

    #[tokio::test]
    async fn retryable_5xx_retries_and_succeeds() {
        let (store, prepared, checkpoint) = setup_claimed("attempt-5xx").await;
        let call_usage = Usage {
            input_tokens: Some(120),
            context_input_tokens: Some(120),
            output_tokens: Some(15),
            total_tokens: Some(135),
            ..Default::default()
        };
        let provider = FakeProvider::new(vec![
            FakeStream::Events(vec![Err(crate::Error::provider_with_status(
                502,
                "bad gateway",
            ))]),
            FakeStream::Events(vec![
                Ok(ModelEvent::Start {
                    model_call_id: "call-2".into(),
                }),
                Ok(ModelEvent::TextStart),
                Ok(ModelEvent::TextDelta("recovered".into())),
                Ok(ModelEvent::TextEnd),
                Ok(ModelEvent::Usage(call_usage)),
                Ok(ModelEvent::Done(FinishReason::Stop)),
            ]),
        ]);
        let (mut port, mut session, handle) = channel(prepared.run_id.clone(), 16);
        let mut anchor = None;
        let mut total = None;

        let result = execute_with_retry_delay(
            AttemptParams {
                store: &store,
                provider: &provider,
                prepared: &prepared,
                checkpoint,
                provider_call_index: 1,
                request: empty_request(&prepared),
                anchored_messages: 2,
                can_overflow_compact: true,
            },
            &mut port,
            &handle.cancellation(),
            AttemptUsage {
                context_usage_anchor: &mut anchor,
                total: &mut total,
            },
            Duration::from_millis(5),
        )
        .await
        .unwrap();

        let AttemptOutcome::Completed {
            cycle,
            pending_insertions,
        } = result
        else {
            panic!("expected completed attempt");
        };
        assert_eq!(cycle.text, "recovered");
        assert!(pending_insertions.is_empty());
        assert_eq!(provider.calls(), 2);
        assert_eq!(total, Some(call_usage));
        assert_eq!(
            anchor,
            Some(ContextUsageAnchor {
                context_input_tokens: 120,
                message_count: 2,
            })
        );
        assert!(matches!(
            session.events.recv().await,
            Some(RunEvent::ModelAttemptFailed { attempt: 1, .. })
        ));
    }

    #[tokio::test]
    async fn break_messages_interrupts_during_stream_and_commits_batch() {
        let (store, prepared, checkpoint) = setup_claimed("attempt-break-stream").await;
        let started = Arc::new(Notify::new());
        let provider = Arc::new(FakeProvider::new(vec![FakeStream::Pending(
            started.clone(),
        )]));
        let (mut port, mut session, handle) = channel(prepared.run_id.clone(), 16);

        let task = tokio::spawn({
            let store = store.clone();
            let provider = provider.clone();
            let prepared = prepared.clone();
            let cancellation = handle.cancellation();
            async move {
                let mut anchor = None;
                let mut total = None;
                execute_with_retry_delay(
                    AttemptParams {
                        store: &store,
                        provider: provider.as_ref(),
                        prepared: &prepared,
                        checkpoint,
                        provider_call_index: 1,
                        request: empty_request(&prepared),
                        anchored_messages: 0,
                        can_overflow_compact: false,
                    },
                    &mut port,
                    &cancellation,
                    AttemptUsage {
                        context_usage_anchor: &mut anchor,
                        total: &mut total,
                    },
                    Duration::from_secs(30),
                )
                .await
            }
        });

        started.notified().await;
        let break_task = tokio::spawn({
            let handle = handle.clone();
            async move {
                handle
                    .break_messages(
                        "brk-stream".into(),
                        vec![runtime_message("brk-stream", "interrupt stream")],
                    )
                    .await
            }
        });

        let mut lifecycle = Vec::new();
        while let Some(event) = session.events.recv().await {
            match event {
                RunEvent::CycleInterrupted => lifecycle.push("interrupted".to_string()),
                RunEvent::MessagesCommitted(committed) => {
                    if let CommitCause::RuntimeEvent { event_id } = &committed.cause {
                        lifecycle.push(format!("runtime:{event_id}"));
                    }
                    committed.barrier.complete(Ok(()));
                }
                _ => {}
            }
        }

        assert_eq!(break_task.await.unwrap(), CommandResult::Applied);
        let AttemptOutcome::Interrupted {
            checkpoint: next_checkpoint,
        } = task.await.unwrap().unwrap()
        else {
            panic!("expected interrupted outcome");
        };
        assert_eq!(lifecycle, ["interrupted", "runtime:brk-stream"]);
        assert_eq!(provider.calls(), 1);
        let persisted = store
            .load_checkpoint_messages(next_checkpoint)
            .await
            .unwrap();
        assert!(persisted
            .iter()
            .any(|message| message.runtime_event_id.as_deref() == Some("brk-stream")));
    }

    #[tokio::test]
    async fn break_messages_interrupts_during_retry_backoff_and_commits_batch() {
        let (store, prepared, checkpoint) = setup_claimed("attempt-break-backoff").await;
        let provider = Arc::new(FakeProvider::new(vec![FakeStream::Events(vec![Err(
            crate::Error::provider_with_status(503, "service unavailable"),
        )])]));
        let (mut port, mut session, handle) = channel(prepared.run_id.clone(), 16);

        let task = tokio::spawn({
            let store = store.clone();
            let provider = provider.clone();
            let prepared = prepared.clone();
            let cancellation = handle.cancellation();
            async move {
                let mut anchor = None;
                let mut total = None;
                execute_with_retry_delay(
                    AttemptParams {
                        store: &store,
                        provider: provider.as_ref(),
                        prepared: &prepared,
                        checkpoint,
                        provider_call_index: 1,
                        request: empty_request(&prepared),
                        anchored_messages: 0,
                        can_overflow_compact: false,
                    },
                    &mut port,
                    &cancellation,
                    AttemptUsage {
                        context_usage_anchor: &mut anchor,
                        total: &mut total,
                    },
                    Duration::from_secs(30),
                )
                .await
            }
        });

        let mut lifecycle = Vec::new();
        let mut break_message = Some(runtime_message("brk-backoff", "interrupt backoff"));
        let mut break_task = None;
        while let Some(event) = session.events.recv().await {
            match event {
                RunEvent::ModelAttemptFailed { attempt, .. } => {
                    lifecycle.push(format!("failed:{attempt}"));
                    if let Some(message) = break_message.take() {
                        let handle = handle.clone();
                        break_task = Some(tokio::spawn(async move {
                            handle
                                .break_messages("brk-backoff".into(), vec![message])
                                .await
                        }));
                    }
                }
                RunEvent::CycleInterrupted => lifecycle.push("interrupted".to_string()),
                RunEvent::MessagesCommitted(committed) => {
                    if let CommitCause::RuntimeEvent { event_id } = &committed.cause {
                        lifecycle.push(format!("runtime:{event_id}"));
                    }
                    committed.barrier.complete(Ok(()));
                }
                _ => {}
            }
        }

        assert_eq!(
            break_task.expect("break sent").await.unwrap(),
            CommandResult::Applied
        );
        let AttemptOutcome::Interrupted {
            checkpoint: next_checkpoint,
        } = task.await.unwrap().unwrap()
        else {
            panic!("expected interrupted outcome");
        };
        assert_eq!(
            lifecycle,
            ["failed:1", "interrupted", "runtime:brk-backoff"]
        );
        assert_eq!(provider.calls(), 1);
        let persisted = store
            .load_checkpoint_messages(next_checkpoint)
            .await
            .unwrap();
        assert!(persisted
            .iter()
            .any(|message| message.runtime_event_id.as_deref() == Some("brk-backoff")));
    }

    #[tokio::test]
    async fn context_overflow_returns_overflow_outcome_only_when_allowed() {
        let (store, prepared, checkpoint) = setup_claimed("attempt-overflow").await;
        let provider = FakeProvider::new(vec![
            FakeStream::Events(vec![Err(crate::Error::provider_with_status(
                400,
                "prompt is too long: 200000 tokens > 100000 maximum",
            ))]),
            FakeStream::Events(vec![Err(crate::Error::provider_with_status(
                400,
                "prompt is too long: 200000 tokens > 100000 maximum",
            ))]),
        ]);
        let (mut port, _session, handle) = channel(prepared.run_id.clone(), 16);
        let mut anchor = None;
        let mut total = None;

        let allowed = execute_with_retry_delay(
            AttemptParams {
                store: &store,
                provider: &provider,
                prepared: &prepared,
                checkpoint,
                provider_call_index: 1,
                request: empty_request(&prepared),
                anchored_messages: 0,
                can_overflow_compact: true,
            },
            &mut port,
            &handle.cancellation(),
            AttemptUsage {
                context_usage_anchor: &mut anchor,
                total: &mut total,
            },
            Duration::from_millis(5),
        )
        .await;
        assert!(matches!(
            allowed,
            Ok(AttemptOutcome::ContextOverflow { .. })
        ));

        let disallowed = execute_with_retry_delay(
            AttemptParams {
                store: &store,
                provider: &provider,
                prepared: &prepared,
                checkpoint,
                provider_call_index: 2,
                request: empty_request(&prepared),
                anchored_messages: 0,
                can_overflow_compact: false,
            },
            &mut port,
            &handle.cancellation(),
            AttemptUsage {
                context_usage_anchor: &mut anchor,
                total: &mut total,
            },
            Duration::from_millis(5),
        )
        .await;
        assert!(matches!(
            disallowed,
            Err(RunOutcome::Failed(RunFailure::Provider {
                http_status: Some(400),
                ..
            }))
        ));
        assert_eq!(provider.calls(), 2);
    }
}
