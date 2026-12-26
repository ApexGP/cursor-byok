//! Executes one Run across model cycles, Tool rounds, and message commits.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{
    model::{
        CanonicalMessage, CheckpointId, MessageContent, ModelRequest, Origin, PreparedRun,
        ProjectedMessage, Role, RunAction, ToolRoundAssistant, ToolRoundId, Usage,
    },
    provider::Provider,
    store::{ContextUsageAnchor, RunStatus, Store},
};

use super::{
    attempt, commit, compaction, history, messages, tool_round, CommitCause, MessageBatch,
    ModelCycleResult, RunEvent, RunFailure, RunOutcome, RunPort,
};

pub struct RunEngine {
    store: Store,
    provider: Arc<dyn Provider>,
}

/// Provider-visible tail appended when the committed history ends with the
/// assistant, which happens when Cursor resumes a turn that had already
/// finished (for example after a cancelled follow-up).
const CONTINUE_MESSAGE_ID: &str = "runtime:continue";
const CONTINUE_INSTRUCTION: &str = "Continue from where you left off.";

struct RunState {
    checkpoint: CheckpointId,
    context_usage_anchor: Option<ContextUsageAnchor>,
    usage: Option<Usage>,
    overflow_compacted: bool,
}

impl RunState {
    fn new(checkpoint: CheckpointId) -> Self {
        Self {
            checkpoint,
            context_usage_anchor: None,
            usage: None,
            overflow_compacted: false,
        }
    }
}

struct CompletedCycle {
    provider_call_index: u64,
    cycle: ModelCycleResult,
    pending_insertions: Vec<MessageBatch>,
}

impl RunEngine {
    pub fn new(store: Store, provider: Arc<dyn Provider>) -> Self {
        Self { store, provider }
    }

    #[tracing::instrument(
        skip_all,
        fields(run_id = %prepared.run_id, conversation_id = %prepared.conversation_id)
    )]
    pub async fn run(
        &self,
        prepared: PreparedRun,
        mut client: RunPort,
        cancellation: CancellationToken,
    ) -> RunOutcome {
        if cancellation.is_cancelled() {
            let outcome = client
                .take_abort_failure()
                .map_or(RunOutcome::Cancelled, RunOutcome::Failed);
            let outcome = finalize_outcome(&prepared, &client, outcome).await;
            tracing::info!(outcome = ?outcome, "Run stopped before claim");
            return outcome;
        }
        let claimed = match self.store.claim_run(&prepared).await {
            Ok(claimed) => claimed,
            Err(error) => {
                let outcome =
                    finalize_outcome(&prepared, &client, RunOutcome::Failed(error.into())).await;
                tracing::info!(outcome = ?outcome, "Run claim failed");
                return outcome;
            }
        };
        let (mut outcome, usage) = self
            .run_claimed(
                &prepared,
                claimed.head_checkpoint_id,
                &mut client,
                &cancellation,
            )
            .await;
        if matches!(
            outcome,
            RunOutcome::Cancelled | RunOutcome::Failed(RunFailure::Client(_))
        ) {
            if let Some(failure) = client.take_abort_failure() {
                outcome = RunOutcome::Failed(failure);
            } else if cancellation.is_cancelled() {
                outcome = RunOutcome::Cancelled;
            }
        }
        let (status, failure) = match &outcome {
            RunOutcome::Completed => (RunStatus::Completed, None),
            RunOutcome::Cancelled => (RunStatus::Cancelled, None),
            RunOutcome::Failed(failure) => (
                RunStatus::Failed,
                Some((failure.category(), commit::failure_message(failure))),
            ),
        };
        let failure_ref = failure
            .as_ref()
            .map(|(category, summary)| (*category, summary.as_str()));
        if let Err(error) = self
            .store
            .finish_run(&prepared.run_id, status, usage, failure_ref)
            .await
        {
            tracing::error!(run_id = %prepared.run_id, %error, "failed to persist Run outcome");
        }
        let outcome = finalize_outcome(&prepared, &client, outcome).await;
        tracing::info!(outcome = ?outcome, usage = ?usage, "Run ended");
        outcome
    }

    async fn run_claimed(
        &self,
        prepared: &PreparedRun,
        checkpoint: CheckpointId,
        client: &mut RunPort,
        cancellation: &CancellationToken,
    ) -> (RunOutcome, Option<Usage>) {
        let mut state = RunState::new(checkpoint);
        let outcome = match self
            .execute_claimed(prepared, client, cancellation, &mut state)
            .await
        {
            Ok(()) => RunOutcome::Completed,
            Err(outcome) => outcome,
        };
        (outcome, state.usage)
    }

    async fn execute_claimed(
        &self,
        prepared: &PreparedRun,
        client: &mut RunPort,
        cancellation: &CancellationToken,
        state: &mut RunState,
    ) -> std::result::Result<(), RunOutcome> {
        if cancellation.is_cancelled() {
            return Err(RunOutcome::Cancelled);
        }
        state.context_usage_anchor = self
            .store
            .latest_context_usage(prepared.conversation_id.as_str())
            .await
            .map_err(failed)?;
        tracing::info!(
            checkpoint_id = state.checkpoint.0,
            "Run claimed conversation ownership"
        );
        self.commit_initial_messages(prepared, client, cancellation, state)
            .await?;

        if let RunAction::Resume {
            pending_tool_round: Some(round),
        } = &prepared.action
        {
            state.checkpoint = tool_round::execute(
                &self.store,
                prepared,
                client,
                cancellation,
                state.checkpoint,
                tool_round::ToolRound {
                    id: ToolRoundId::new(format!("{}:round:resume", prepared.run_id)),
                    assistant: round.assistant.clone(),
                    calls: round.calls.clone(),
                    recovered_started_at_ms: Some(round.started_at_ms),
                },
                Vec::new(),
            )
            .await?;
        }

        // A provider refusal for an over-limit prompt triggers one compaction
        // per run. A second refusal after compacting means the current input
        // itself does not fit, and compacting again would only destroy history.
        'model: loop {
            if cancellation.is_cancelled() {
                return Err(RunOutcome::Cancelled);
            }
            let checkpoint_messages = self
                .store
                .load_checkpoint_messages(state.checkpoint)
                .await
                .map_err(failed)?;
            let mut projected_history =
                crate::model::project_messages(&checkpoint_messages).map_err(failed)?;
            let compaction_estimate = (prepared.action != RunAction::Compact)
                .then(|| {
                    compaction::compaction_estimate(
                        prepared,
                        &projected_history,
                        state.context_usage_anchor,
                    )
                })
                .flatten();
            if let Some(estimated_tokens) = compaction_estimate {
                commit::emit(
                    client,
                    RunEvent::UsageSnapshot(compaction::context_usage_snapshot(estimated_tokens)),
                )
                .await?;
                self.run_auto_compaction(
                    prepared,
                    &checkpoint_messages,
                    client,
                    cancellation,
                    state,
                )
                .await?;
                continue 'model;
            }
            if cancellation.is_cancelled() {
                return Err(RunOutcome::Cancelled);
            }
            let provider_call_index = self
                .store
                .begin_provider_call(&prepared.run_id)
                .await
                .map_err(failed)?;
            tracing::debug!(
                provider_call_index,
                checkpoint_id = state.checkpoint.0,
                "starting model call"
            );
            hydrate_tool_images(&self.store, &mut projected_history)
                .await
                .map_err(failed)?;
            // The usage anchor counts persisted messages only; a transient
            // tail is provider-visible but never committed.
            let anchored_messages = projected_history.len();
            let request = ModelRequest {
                prompt: prepared.prompt.clone(),
                model: prepared.model.clone(),
                history: terminate_history(
                    prepared.action == RunAction::Compact,
                    projected_history,
                ),
            };

            let completed = match attempt::execute(
                attempt::AttemptParams {
                    store: &self.store,
                    provider: self.provider.as_ref(),
                    prepared,
                    checkpoint: state.checkpoint,
                    provider_call_index,
                    request,
                    anchored_messages,
                    can_overflow_compact: !state.overflow_compacted
                        && prepared.action != RunAction::Compact,
                },
                client,
                cancellation,
                attempt::AttemptUsage {
                    context_usage_anchor: &mut state.context_usage_anchor,
                    total: &mut state.usage,
                },
            )
            .await?
            {
                attempt::AttemptOutcome::Completed {
                    cycle,
                    pending_insertions,
                } => CompletedCycle {
                    provider_call_index,
                    cycle: *cycle,
                    pending_insertions,
                },
                attempt::AttemptOutcome::Interrupted { checkpoint } => {
                    state.checkpoint = checkpoint;
                    continue 'model;
                }
                attempt::AttemptOutcome::ContextOverflow { pending_insertions } => {
                    state.overflow_compacted = true;
                    state.checkpoint = messages::append_batches(
                        &self.store,
                        prepared,
                        client,
                        cancellation,
                        state.checkpoint,
                        pending_insertions,
                    )
                    .await?
                    .0;
                    let checkpoint_messages = self
                        .store
                        .load_checkpoint_messages(state.checkpoint)
                        .await
                        .map_err(failed)?;
                    self.run_auto_compaction(
                        prepared,
                        &checkpoint_messages,
                        client,
                        cancellation,
                        state,
                    )
                    .await?;
                    continue 'model;
                }
            };

            if prepared.action == RunAction::Compact {
                state.checkpoint = compaction::finish_explicit_compaction(
                    &self.store,
                    prepared,
                    state.checkpoint,
                    completed.cycle,
                    completed.pending_insertions,
                    client,
                    cancellation,
                )
                .await?;
                return Ok(());
            }
            if completed.cycle.calls.is_empty() {
                if self
                    .finish_assistant_turn(prepared, completed, client, cancellation, state)
                    .await?
                {
                    continue 'model;
                }
                return Ok(());
            }

            let round_id = ToolRoundId::new(format!(
                "{}:round:{}",
                prepared.run_id, completed.provider_call_index
            ));
            state.checkpoint = tool_round::execute(
                &self.store,
                prepared,
                client,
                cancellation,
                state.checkpoint,
                tool_round::ToolRound {
                    id: round_id,
                    assistant: ToolRoundAssistant {
                        text: completed.cycle.text,
                        thinking: completed.cycle.reasoning,
                        model_call_id: completed.cycle.model_call_id,
                        replay_state: completed.cycle.replay_state,
                    },
                    calls: completed.cycle.calls,
                    recovered_started_at_ms: None,
                },
                completed.pending_insertions,
            )
            .await?;
        }
    }

    async fn commit_initial_messages(
        &self,
        prepared: &PreparedRun,
        client: &RunPort,
        cancellation: &CancellationToken,
        state: &mut RunState,
    ) -> std::result::Result<(), RunOutcome> {
        if prepared.initial_messages.is_empty() {
            return Ok(());
        }
        let mut changed = false;
        for message in &prepared.initial_messages {
            if cancellation.is_cancelled() {
                return Err(RunOutcome::Cancelled);
            }
            let (next, inserted) = self
                .store
                .append_message_once(
                    &prepared.conversation_id,
                    &prepared.run_id,
                    state.checkpoint,
                    message,
                )
                .await
                .map_err(failed)?;
            state.checkpoint = next;
            changed |= inserted;
        }
        if changed {
            commit::commit_with_barrier(
                client,
                cancellation,
                state.checkpoint,
                CommitCause::InitialMessages,
            )
            .await?;
        }
        Ok(())
    }

    async fn run_auto_compaction(
        &self,
        prepared: &PreparedRun,
        checkpoint_messages: &[CanonicalMessage],
        client: &mut RunPort,
        cancellation: &CancellationToken,
        state: &mut RunState,
    ) -> std::result::Result<(), RunOutcome> {
        let (next_checkpoint, compaction_usage) = compaction::execute_auto_compaction(
            &self.store,
            self.provider.as_ref(),
            prepared,
            state.checkpoint,
            checkpoint_messages,
            client,
            cancellation,
        )
        .await?;
        state.checkpoint = next_checkpoint;
        state.context_usage_anchor = None;
        if let Some(compaction_usage) = compaction_usage {
            attempt::accumulate_usage(&mut state.usage, compaction_usage);
        }
        Ok(())
    }

    async fn finish_assistant_turn(
        &self,
        prepared: &PreparedRun,
        completed: CompletedCycle,
        client: &mut RunPort,
        cancellation: &CancellationToken,
        state: &mut RunState,
    ) -> std::result::Result<bool, RunOutcome> {
        let CompletedCycle {
            provider_call_index,
            cycle,
            pending_insertions,
        } = completed;
        let assistant = CanonicalMessage {
            message_id: format!("{}:assistant:{provider_call_index}", prepared.run_id),
            role: Role::Assistant,
            origin: Origin::Assistant,
            content: MessageContent::Assistant {
                text: cycle.text,
                thinking: cycle.reasoning,
                tool_round_id: None,
                replay_state: cycle.replay_state,
                tool_calls: Vec::new(),
            },
            runtime_event_id: None,
        };
        state.checkpoint = self
            .store
            .append_checkpoint(
                &prepared.conversation_id,
                &prepared.run_id,
                state.checkpoint,
                &[assistant],
            )
            .await
            .map_err(failed)?;
        if !pending_insertions.is_empty() {
            let (next, inserted) = messages::append_batches(
                &self.store,
                prepared,
                client,
                cancellation,
                state.checkpoint,
                pending_insertions,
            )
            .await?;
            state.checkpoint = next;
            if inserted {
                return Ok(true);
            }
        }
        client.phase.begin_finalizing();
        let closing_insertions = messages::drain_accepted(client)?;
        if !closing_insertions.is_empty() {
            state.checkpoint = messages::append_batches(
                &self.store,
                prepared,
                client,
                cancellation,
                state.checkpoint,
                closing_insertions,
            )
            .await?
            .0;
            client.phase.resume_running();
            return Ok(true);
        }
        commit::commit_with_barrier(
            client,
            cancellation,
            state.checkpoint,
            CommitCause::FinalTurn,
        )
        .await?;
        Ok(false)
    }
}

async fn finalize_outcome(
    prepared: &PreparedRun,
    client: &RunPort,
    outcome: RunOutcome,
) -> RunOutcome {
    crate::diagnostics::capture_run_outcome(
        &prepared.run_id.to_string(),
        &prepared.conversation_id.to_string(),
        prepared.cursor_request_id.as_deref(),
        Some(prepared.model.model_id.as_str()),
        &outcome,
    );
    client.phase.finish();
    let _ = client.events.send(RunEvent::Ended(outcome.clone())).await;
    outcome
}

fn terminate_history(
    is_compact: bool,
    projected_history: Vec<ProjectedMessage>,
) -> Vec<ProjectedMessage> {
    if is_compact {
        history::user_terminated(
            projected_history,
            "compaction:instruction",
            compaction::INSTRUCTIONS,
        )
    } else {
        history::user_terminated(projected_history, CONTINUE_MESSAGE_ID, CONTINUE_INSTRUCTION)
    }
}

async fn hydrate_tool_images(
    store: &Store,
    messages: &mut [ProjectedMessage],
) -> crate::Result<()> {
    use crate::{
        model::{ContentPart, ProjectedContent},
        store::BlobId,
        Error,
    };

    for message in messages {
        let ProjectedContent::ToolResult(result) = &mut message.content else {
            continue;
        };
        let Some(image) = &result.image else {
            continue;
        };
        let id = BlobId::from_base64(&image.blob_id)?;
        let data = store.get_blob(&id).await?.ok_or_else(|| {
            Error::Protocol(format!("Read image Blob is missing: {}", image.blob_id))
        })?;
        result.provider_parts = vec![
            ContentPart::Text {
                text: result.content.clone(),
            },
            ContentPart::Image {
                mime_type: image.mime_type.clone(),
                data,
            },
        ];
    }
    Ok(())
}

fn failed(error: crate::Error) -> RunOutcome {
    RunOutcome::Failed(error.into())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
    };

    use tokio::sync::Notify;

    use super::*;
    use crate::{
        model::{
            ContentPart, ConversationId, ModelInvocation, ModelSpec, ProjectedContent, PromptSpec,
            RunId, RunKind,
        },
        provider::{FinishReason, ModelEvent, ProviderStream},
        run::{channel, CommandResult},
    };

    struct CountingProvider {
        calls: Arc<AtomicUsize>,
    }

    impl Provider for CountingProvider {
        fn stream(
            &self,
            _invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(tokio_stream::iter(vec![
                Ok(ModelEvent::Start {
                    model_call_id: "call-1".into(),
                }),
                Ok(ModelEvent::TextStart),
                Ok(ModelEvent::TextDelta("hello".into())),
                Ok(ModelEvent::TextEnd),
                Ok(ModelEvent::Done(FinishReason::Stop)),
            ]))
        }
    }

    enum ScriptedStream {
        Events(Vec<crate::Result<ModelEvent>>),
        Pending(Arc<Notify>),
    }

    struct ScriptedProvider {
        responses: Mutex<VecDeque<ScriptedStream>>,
        requests: Mutex<Vec<ModelRequest>>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<ScriptedStream>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<ModelRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Provider for ScriptedProvider {
        fn stream(
            &self,
            invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            self.requests.lock().unwrap().push(invocation.request);
            let next = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("configured scripted stream");
            match next {
                ScriptedStream::Events(events) => Box::pin(tokio_stream::iter(events)),
                ScriptedStream::Pending(started) => {
                    started.notify_one();
                    Box::pin(futures_util::stream::pending())
                }
            }
        }
    }

    fn text_stream(call_id: &str, text: &str, usage: Option<Usage>) -> ScriptedStream {
        let mut events = vec![
            Ok(ModelEvent::Start {
                model_call_id: call_id.into(),
            }),
            Ok(ModelEvent::TextStart),
            Ok(ModelEvent::TextDelta(text.into())),
            Ok(ModelEvent::TextEnd),
        ];
        if let Some(usage) = usage {
            events.push(Ok(ModelEvent::Usage(usage)));
        }
        events.push(Ok(ModelEvent::Done(FinishReason::Stop)));
        ScriptedStream::Events(events)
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

    fn prepared_run(
        run_id: &str,
        conversation_id: ConversationId,
        base_checkpoint_id: CheckpointId,
        model: ModelSpec,
        initial_messages: Vec<CanonicalMessage>,
    ) -> PreparedRun {
        PreparedRun {
            run_id: RunId::new(run_id),
            cursor_request_id: None,
            conversation_id,
            kind: RunKind::Root,
            model,
            prompt: PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            initial_messages,
            action: RunAction::Start,
            base_checkpoint_id,
        }
    }

    #[tokio::test]
    async fn client_disconnect_during_stream_does_not_retry_provider() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let conversation_id = ConversationId::new("conv-disconnect");
        let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let engine = RunEngine::new(
            store,
            Arc::new(CountingProvider {
                calls: calls.clone(),
            }),
        );
        let run_id = RunId::new("run-disconnect");
        let prepared = prepared_run(
            run_id.as_str(),
            conversation_id,
            base_checkpoint_id,
            ModelSpec::new("test-model"),
            Vec::new(),
        );
        let (port, session, handle) = channel(run_id, 1);
        drop(session);

        let outcome = engine.run(prepared, port, handle.cancellation()).await;

        assert!(
            matches!(outcome, RunOutcome::Failed(RunFailure::Client(_))),
            "expected non-retryable client failure, got {outcome:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "provider must not be retried after client event channel closes"
        );
    }

    #[tokio::test]
    async fn auto_compact_runs_silently_and_replaces_checkpoint_before_model_call() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let conversation_id = ConversationId::new("conv-auto-compact");
        let prior = vec![
            CanonicalMessage::text(
                "request-context:ctx-1",
                Role::User,
                Origin::Runtime,
                "project rules",
            ),
            CanonicalMessage::text("old-user", Role::User, Origin::User, "x".repeat(4_000)),
            CanonicalMessage {
                message_id: "old-assistant".into(),
                role: Role::Assistant,
                origin: Origin::Assistant,
                content: MessageContent::Assistant {
                    text: "old answer".into(),
                    thinking: String::new(),
                    tool_round_id: None,
                    replay_state: None,
                    tool_calls: Vec::new(),
                },
                runtime_event_id: None,
            },
        ];
        let base_checkpoint_id = store
            .import_checkpoint(&conversation_id, &prior)
            .await
            .unwrap();
        let compaction_usage = Usage {
            input_tokens: Some(100),
            context_input_tokens: Some(100),
            output_tokens: Some(25),
            total_tokens: Some(125),
            ..Default::default()
        };
        let main_usage = Usage {
            input_tokens: Some(60),
            context_input_tokens: Some(60),
            output_tokens: Some(10),
            total_tokens: Some(70),
            ..Default::default()
        };
        let provider = Arc::new(ScriptedProvider::new(vec![
            ScriptedStream::Events(vec![
                Ok(ModelEvent::Start {
                    model_call_id: "compact-call".into(),
                }),
                Ok(ModelEvent::ThinkingStart),
                Ok(ModelEvent::ThinkingDelta("hidden thought".into())),
                Ok(ModelEvent::ThinkingEnd),
                Ok(ModelEvent::TextStart),
                Ok(ModelEvent::TextDelta("Compacted summary".into())),
                Ok(ModelEvent::TextEnd),
                Ok(ModelEvent::Usage(compaction_usage)),
                Ok(ModelEvent::Done(FinishReason::Stop)),
            ]),
            text_stream("main-call", "Final reply", Some(main_usage)),
        ]));
        let mut model = ModelSpec::new("test-model");
        model.context_window_tokens = Some(500);
        let prepared = prepared_run(
            "run-auto-compact",
            conversation_id,
            base_checkpoint_id,
            model,
            vec![CanonicalMessage::text(
                "current-user",
                Role::User,
                Origin::User,
                "continue",
            )],
        );
        let (port, mut session, handle) = channel(prepared.run_id.clone(), 32);
        let task = tokio::spawn({
            let engine = RunEngine::new(store, provider.clone());
            let cancellation = handle.cancellation();
            async move { engine.run(prepared, port, cancellation).await }
        });

        let mut saw_started = false;
        let mut saw_completed = false;
        let mut committed_summary = None;
        let mut streamed_text = String::new();
        let mut streamed_thinking = String::new();
        while let Some(event) = session.events.recv().await {
            match event {
                RunEvent::AutoCompactionStarted => saw_started = true,
                RunEvent::AutoCompactionCompleted => saw_completed = true,
                RunEvent::TextDelta(delta) => streamed_text.push_str(&delta),
                RunEvent::ThinkingDelta(delta) => streamed_thinking.push_str(&delta),
                RunEvent::MessagesCommitted(committed) => {
                    if let CommitCause::Compaction { summary } = &committed.cause {
                        committed_summary = Some(summary.clone());
                    }
                    committed.barrier.complete(Ok(()));
                }
                RunEvent::Ended(outcome) => {
                    assert_eq!(outcome, RunOutcome::Completed);
                    break;
                }
                _ => {}
            }
        }

        assert_eq!(task.await.unwrap(), RunOutcome::Completed);
        assert!(saw_started);
        assert!(saw_completed);
        assert_eq!(committed_summary.as_deref(), Some("Compacted summary"));
        assert_eq!(streamed_text, "Final reply");
        assert!(streamed_thinking.is_empty());

        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].prompt.instructions, compaction::INSTRUCTIONS);
        assert!(requests[0].prompt.tools.is_empty());
        assert_eq!(requests[1].history.len(), 3);
        assert_eq!(requests[1].history[0].message_id, "request-context:ctx-1");
        assert!(requests[1].history[1]
            .message_id
            .starts_with("runtime:summary:auto:"));
        assert!(matches!(
            &requests[1].history[1].content,
            ProjectedContent::Parts(parts)
                if matches!(parts.as_slice(), [ContentPart::Text { text }] if text.contains("Compacted summary"))
        ));
        assert_eq!(requests[1].history[2].message_id, "current-user");
    }

    #[tokio::test]
    async fn break_messages_during_stream_aborts_cycle_and_continues_next_turn() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let conversation_id = ConversationId::new("conv-break-stream");
        let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
        let started = Arc::new(Notify::new());
        let provider = Arc::new(ScriptedProvider::new(vec![
            ScriptedStream::Pending(started.clone()),
            text_stream("call-2", "after stream break", None),
        ]));
        let prepared = prepared_run(
            "run-break-stream",
            conversation_id,
            base_checkpoint_id,
            ModelSpec::new("test-model"),
            Vec::new(),
        );
        let (port, mut session, handle) = channel(prepared.run_id.clone(), 32);
        let task = tokio::spawn({
            let engine = RunEngine::new(store, provider.clone());
            let cancellation = handle.cancellation();
            async move { engine.run(prepared, port, cancellation).await }
        });

        started.notified().await;
        let break_task = tokio::spawn({
            let handle = handle.clone();
            async move {
                handle
                    .break_messages(
                        "brk-stream".into(),
                        vec![runtime_message("brk-stream", "new instruction")],
                    )
                    .await
            }
        });

        let mut lifecycle = Vec::new();
        let mut streamed_text = String::new();
        while let Some(event) = session.events.recv().await {
            match event {
                RunEvent::CycleInterrupted => lifecycle.push("interrupted".to_string()),
                RunEvent::TextDelta(delta) => streamed_text.push_str(&delta),
                RunEvent::MessagesCommitted(committed) => {
                    match &committed.cause {
                        CommitCause::RuntimeEvent { event_id } => {
                            lifecycle.push(format!("runtime:{event_id}"));
                        }
                        CommitCause::FinalTurn => lifecycle.push("final_turn".to_string()),
                        _ => {}
                    }
                    committed.barrier.complete(Ok(()));
                }
                RunEvent::Ended(outcome) => {
                    assert_eq!(outcome, RunOutcome::Completed);
                    break;
                }
                _ => {}
            }
        }

        assert_eq!(break_task.await.unwrap(), CommandResult::Applied);
        assert_eq!(task.await.unwrap(), RunOutcome::Completed);
        assert_eq!(
            lifecycle,
            ["interrupted", "runtime:brk-stream", "final_turn"]
        );
        assert_eq!(streamed_text, "after stream break");
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[1]
            .history
            .iter()
            .any(|message| message.message_id == "runtime:brk-stream"));
    }

    #[tokio::test]
    async fn break_messages_during_retry_backoff_aborts_wait_and_continues_next_turn() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let conversation_id = ConversationId::new("conv-break-backoff");
        let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
        let provider = Arc::new(ScriptedProvider::new(vec![
            ScriptedStream::Events(vec![Err(crate::Error::provider_with_status(
                502,
                "bad gateway",
            ))]),
            text_stream("call-2", "after backoff break", None),
        ]));
        let prepared = prepared_run(
            "run-break-backoff",
            conversation_id,
            base_checkpoint_id,
            ModelSpec::new("test-model"),
            Vec::new(),
        );
        let (port, mut session, handle) = channel(prepared.run_id.clone(), 32);
        let task = tokio::spawn({
            let engine = RunEngine::new(store, provider.clone());
            let cancellation = handle.cancellation();
            async move { engine.run(prepared, port, cancellation).await }
        });

        let mut lifecycle = Vec::new();
        let mut streamed_text = String::new();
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
                RunEvent::TextDelta(delta) => streamed_text.push_str(&delta),
                RunEvent::MessagesCommitted(committed) => {
                    match &committed.cause {
                        CommitCause::RuntimeEvent { event_id } => {
                            lifecycle.push(format!("runtime:{event_id}"));
                        }
                        CommitCause::FinalTurn => lifecycle.push("final_turn".to_string()),
                        _ => {}
                    }
                    committed.barrier.complete(Ok(()));
                }
                RunEvent::Ended(outcome) => {
                    assert_eq!(outcome, RunOutcome::Completed);
                    break;
                }
                _ => {}
            }
        }

        assert_eq!(
            break_task.expect("break sent").await.unwrap(),
            CommandResult::Applied
        );
        assert_eq!(task.await.unwrap(), RunOutcome::Completed);
        assert_eq!(
            lifecycle,
            [
                "failed:1",
                "interrupted",
                "runtime:brk-backoff",
                "final_turn"
            ]
        );
        assert_eq!(streamed_text, "after backoff break");
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[1]
            .history
            .iter()
            .any(|message| message.message_id == "runtime:brk-backoff"));
    }

    #[tokio::test]
    async fn non_retryable_4xx_fails_run_without_retry() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let conversation_id = ConversationId::new("conv-4xx");
        let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
        let provider = Arc::new(ScriptedProvider::new(vec![ScriptedStream::Events(vec![
            Err(crate::Error::provider_with_status(401, "invalid api key")),
        ])]));
        let prepared = prepared_run(
            "run-4xx",
            conversation_id,
            base_checkpoint_id,
            ModelSpec::new("test-model"),
            Vec::new(),
        );
        let (port, mut session, handle) = channel(prepared.run_id.clone(), 16);
        let task = tokio::spawn({
            let engine = RunEngine::new(store, provider.clone());
            let cancellation = handle.cancellation();
            async move { engine.run(prepared, port, cancellation).await }
        });

        let mut saw_attempt_failed = false;
        let mut ended = None;
        while let Some(event) = session.events.recv().await {
            match event {
                RunEvent::ModelAttemptFailed { .. } => saw_attempt_failed = true,
                RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
                RunEvent::Ended(outcome) => {
                    ended = Some(outcome);
                    break;
                }
                _ => {}
            }
        }

        let expected = RunOutcome::Failed(RunFailure::Provider {
            message: "invalid api key".into(),
            http_status: Some(401),
        });
        assert_eq!(ended, Some(expected.clone()));
        assert_eq!(task.await.unwrap(), expected);
        assert!(!saw_attempt_failed);
        assert_eq!(provider.requests().len(), 1);
    }
}
