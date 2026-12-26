//! Projects Run events to live Cursor output and checkpoint steps.

mod checkpoint_coord;
mod state;

use std::collections::{HashMap, HashSet};

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use prost::Message;
use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        checkpoint::CheckpointBuilder,
        compile::{
            compile_injection, compile_user_message_action, CursorRunContext, RuntimeAction,
        },
        prompting::PromptCompiler,
        protocol::{events, proto::agent::v1 as pb},
        services::blob_sync::BlobSynchronizer,
        tools::{
            codec, compat,
            runtime::CursorToolRuntime,
            stream::ToolCallStream,
            tool_call_result::{ToolCompletion, ToolResultReceiver},
            ToolBatchState, ToolDispatcher,
        },
        transport::TransportHandle,
    },
    model::{ConversationId, ToolCall},
    run::{
        CommandResult, CommitCause, MessagesCommitted, RunEvent, RunFailure, RunHandle, RunOutcome,
        RunSession,
    },
    store::{Store, ToolRoundStatus},
    Error, Result,
};

use super::{CompiledMessages, ConversationRegistry, MessageDelivery, RunFinish, TransportFinish};
use checkpoint_coord::{CheckpointCoordinator, CommitDisposition};
use state::OutputState;

pub struct ConversationOutput {
    handle: TransportHandle,
    store: Store,
    context: CursorRunContext,
    core: RunSession,
    run: RunHandle,
    registry: ConversationRegistry,
    tools: ToolDispatcher,
    results: ToolResultReceiver,
    checkpoint: CheckpointBuilder,
    tool_runtime: CursorToolRuntime,
    runtime_actions: mpsc::UnboundedReceiver<RuntimeAction>,
    compiler: PromptCompiler,
    blob_sync: BlobSynchronizer,
    injection_ids: HashSet<String>,
    pending_injections: HashMap<String, PendingInjection>,
    delivery_tasks: JoinSet<(String, CommandResult)>,
    superseded: CancellationToken,
}

struct PendingInjection {
    user_message: Option<pb::UserMessage>,
    delivery_batch_id: String,
}

pub(crate) struct ConversationOutputDependencies {
    pub superseded: CancellationToken,
    pub tools: ToolDispatcher,
    pub results: ToolResultReceiver,
    pub checkpoint: CheckpointBuilder,
    pub tool_runtime: CursorToolRuntime,
    pub runtime_actions: mpsc::UnboundedReceiver<RuntimeAction>,
    pub compiler: PromptCompiler,
    pub blob_sync: BlobSynchronizer,
}

impl ConversationOutput {
    pub(crate) fn new(
        handle: TransportHandle,
        store: Store,
        context: CursorRunContext,
        core: RunSession,
        run: RunHandle,
        registry: ConversationRegistry,
        runtime: ConversationOutputDependencies,
    ) -> Self {
        Self {
            handle,
            store,
            context,
            core,
            run,
            registry,
            tools: runtime.tools,
            results: runtime.results,
            checkpoint: runtime.checkpoint,
            tool_runtime: runtime.tool_runtime,
            runtime_actions: runtime.runtime_actions,
            compiler: runtime.compiler,
            blob_sync: runtime.blob_sync,
            injection_ids: HashSet::new(),
            pending_injections: HashMap::new(),
            delivery_tasks: JoinSet::new(),
            superseded: runtime.superseded,
        }
    }

    pub async fn run(mut self) -> Result<RunFinish> {
        let result = self.run_inner().await;
        if let Err(error) = &result {
            if !self.superseded.is_cancelled() {
                self.delivery_tasks.abort_all();
                self.abort_execs().await;
                self.run.fail(session_failure(error));
            }
        }
        result
    }

    async fn run_inner(&mut self) -> Result<RunFinish> {
        if self.context.compacting {
            self.handle.emit(&events::summary_started())?;
        }
        let mut coordinator = CheckpointCoordinator::spawn(
            self.store.clone(),
            self.checkpoint.clone(),
            self.handle.clone(),
            self.context.mode,
            self.superseded.clone(),
        );
        let mut state = OutputState::default();

        loop {
            if self.superseded.is_cancelled() {
                coordinator.abort();
                self.delivery_tasks.abort_all();
                self.abort_execs().await;
                return Ok(RunFinish::Transport(TransportFinish::Cancelled));
            }
            let input = if let Ok(action) = self.runtime_actions.try_recv() {
                Input::RuntimeAction(Some(Box::new(action)))
            } else if let Some(completion) = state.ready.pop_front() {
                Input::Completion(completion)
            } else {
                tokio::select! {
                    biased;
                    _ = self.superseded.cancelled() => {
                        coordinator.abort();
                        self.delivery_tasks.abort_all();
                        self.abort_execs().await;
                        return Ok(RunFinish::Transport(TransportFinish::Cancelled));
                    }
                    action = self.runtime_actions.recv() => Input::RuntimeAction(action.map(Box::new)),
                    event = self.core.events.recv() => Input::Event(event),
                    completion = self.results.recv() => Input::CompletionResult(completion),
                    failure = coordinator.recv_failure(), if coordinator.is_worker_open() => {
                        Input::CheckpointFailure(failure)
                    }
                    delivery = self.delivery_tasks.join_next(), if !self.delivery_tasks.is_empty() => {
                        Input::InjectionDelivery(delivery)
                    }
                }
            };
            match input {
                Input::CheckpointFailure(Some(error)) => return Err(error),
                Input::CheckpointFailure(None) => {}
                Input::InjectionDelivery(Some(result)) => {
                    self.handle_injection_delivery(result);
                }
                Input::InjectionDelivery(None) => {}
                Input::Completion(completion) => {
                    if let Some(completion) =
                        self.forward_completion(completion, &mut state).await?
                    {
                        state.ready.push_back(completion);
                    }
                }
                Input::CompletionResult(Some(result)) => {
                    if let Some(completion) = self.forward_completion(result?, &mut state).await? {
                        state.ready.push_back(completion);
                    }
                }
                Input::CompletionResult(None) => {
                    return Err(Error::Protocol("tool result channel closed".into()));
                }
                Input::RuntimeAction(Some(action)) => match *action {
                    RuntimeAction::Inject(action) => {
                        self.forward_injection(action, &mut state).await?;
                    }
                    RuntimeAction::UserMessage(action) => {
                        self.forward_user_message(action, &mut state).await?;
                    }
                },
                Input::RuntimeAction(None) => {
                    return Err(Error::Protocol("runtime action channel closed".into()));
                }
                Input::Event(None) => {
                    coordinator.abort();
                    return Err(Error::Protocol("core event channel closed".into()));
                }
                Input::Event(Some(event)) => {
                    if let Some(finish) = self
                        .handle_run_event(event, &mut state, &coordinator)
                        .await?
                    {
                        return Ok(finish);
                    }
                }
            }
        }
    }

    async fn handle_run_event(
        &mut self,
        event: RunEvent,
        state: &mut OutputState,
        coordinator: &CheckpointCoordinator,
    ) -> Result<Option<RunFinish>> {
        match event {
            RunEvent::AutoCompactionStarted => {
                self.handle.emit(&events::summary_started())?;
            }
            RunEvent::AutoCompactionCompleted => {
                self.handle.emit(&events::summary_completed())?;
            }
            RunEvent::CycleInterrupted => {
                state.clear_model_attempt();
                state.presentation.discard_model_output();
            }
            RunEvent::ModelAttemptFailed { attempt, message } => {
                tracing::warn!(
                    run_id = %self.run.run_id(),
                    attempt,
                    %message,
                    "retrying model call from current checkpoint"
                );
                state.presentation.finish_model_attempt();
                for call in state.calls.values_mut() {
                    if call.arguments.is_null() {
                        call.arguments = serde_json::from_str(&call.arguments_text)
                            .unwrap_or_else(|_| serde_json::json!({}));
                    }
                    let completion = compat::failure_with_message(
                        call,
                        format!("Model attempt failed before tool completion: {message}"),
                    );
                    self.handle
                        .emit(&codec::tool_completed(call, &completion))?;
                    state.presentation.tool_completed(&completion);
                }
                state.clear_model_attempt();
            }
            RunEvent::TextStart => {}
            RunEvent::TextEnd => {
                if !self.context.compacting {
                    state.presentation.finish_text();
                }
            }
            RunEvent::TextDelta(delta) => {
                state.response_text.push_str(&delta);
                if self.context.compacting {
                    self.handle.emit(&events::summary_delta(delta))?;
                } else {
                    state.presentation.text_delta(&delta);
                    self.handle.emit(&events::text_delta(delta))?;
                }
            }
            RunEvent::ThinkingStart => {}
            RunEvent::ThinkingDelta(delta) => {
                state.response_thinking.push_str(&delta);
                if !self.context.compacting {
                    state.presentation.thinking_delta(&delta);
                    self.handle.emit(&events::thinking_delta(delta))?;
                }
            }
            RunEvent::ThinkingEnd { duration } => {
                if !self.context.compacting {
                    state.presentation.finish_thinking(duration);
                    self.handle.emit(&events::thinking_completed(duration))?;
                }
            }
            RunEvent::ToolCallStart {
                index,
                call_id,
                name,
                model_call_id,
            } => {
                let placeholder = match self.context.dynamic_tools.get(&name) {
                    Some(definition) => codec::dynamic_mcp_placeholder(definition, &call_id),
                    None => codec::tool_placeholder(&name, &call_id)?,
                };
                self.handle.emit(&events::partial_tool_call(
                    call_id.clone(),
                    placeholder,
                    String::new(),
                    model_call_id.clone(),
                ))?;
                state.streams.insert(
                    index,
                    ToolCallStream::new(&name, self.context.dynamic_tools.get(&name)),
                );
                state.calls.insert(
                    index,
                    ToolCall {
                        index,
                        call_id,
                        model_call_id,
                        name,
                        arguments_text: String::new(),
                        arguments: serde_json::Value::Null,
                        argument_error: None,
                    },
                );
            }
            RunEvent::ToolCallArgumentsDelta { index, delta } => {
                let call = state.calls.get_mut(&index).ok_or_else(|| {
                    Error::Protocol(format!("unknown streaming tool index: {index}"))
                })?;
                call.arguments_text.push_str(&delta);
                let stream = state.streams.get_mut(&index).ok_or_else(|| {
                    Error::Protocol(format!("missing Cursor tool stream: {index}"))
                })?;
                match stream.arguments_delta(call, &delta) {
                    Ok(messages) => {
                        for message in messages {
                            self.handle.emit(&message)?;
                        }
                    }
                    Err(Error::Protocol(message)) => {
                        tracing::warn!(
                            call_id = %call.call_id,
                            %message,
                            "ignoring invalid streaming tool arguments until completion"
                        );
                    }
                    Err(Error::Json(error)) => {
                        tracing::warn!(
                            call_id = %call.call_id,
                            %error,
                            "ignoring invalid streaming tool arguments until completion"
                        );
                    }
                    Err(error) => return Err(error),
                }
            }
            RunEvent::ToolCallEnd { index } => {
                let call = state.calls.get_mut(&index).ok_or_else(|| {
                    Error::Protocol(format!("unknown completed tool index: {index}"))
                })?;
                // A tool call with no arguments streams no argument text.
                // Treat empty text as an empty object, matching the model
                // cycle, instead of failing the run on `from_str("")`.
                call.arguments = if call.arguments_text.trim().is_empty() {
                    serde_json::json!({})
                } else {
                    serde_json::from_str(&call.arguments_text)
                        .unwrap_or_else(|_| serde_json::json!({}))
                };
            }
            RunEvent::UsageSnapshot(usage) => {
                if !self.context.compacting {
                    if let Some(output_tokens) = usage.output_tokens {
                        self.handle.emit(&events::token_delta(output_tokens))?;
                    }
                    state.context_tokens = usage.context_input_tokens;
                }
            }
            RunEvent::Usage(usage) => {
                if !self.context.compacting {
                    if let Some(output_tokens) = usage.output_tokens {
                        self.handle.emit(&events::token_delta(output_tokens))?;
                    }
                }
                state.record_usage(usage, self.context.compacting);
            }
            RunEvent::ExecuteToolRound {
                round_id,
                calls: round_calls,
            } => {
                state.begin_tool_round(&round_id, &round_calls);
                // Runtime actions are deliberately prioritized over core events. An
                // injection can therefore be observed before the already-queued
                // ToolRoundStarted event reaches this session. In that case the
                // accepted injection is still pending delivery and this round must be
                // detached without starting any root tools.
                if state.interrupted_rounds.contains(&round_id)
                    || !self.pending_injections.is_empty()
                {
                    state.detach_active_round(&round_id);
                    return Ok(None);
                }
                for dispatched in self
                    .tools
                    .start_batch(
                        &round_calls,
                        ToolBatchState {
                            completed: &state.completed,
                            started: &HashSet::new(),
                            response_text: &state.response_text,
                            response_thinking: &state.response_thinking,
                        },
                        &self
                            .store
                            .load_current_messages(&ConversationId::new(
                                &self.context.exec.conversation_id,
                            ))
                            .await?,
                        &self.context.dynamic_tools,
                        &self.context.exec,
                    )
                    .await?
                {
                    for message in dispatched.messages {
                        self.handle.emit(&message)?;
                    }
                    if let Some(completion) = dispatched.completion {
                        state.ready.push_back(completion);
                    }
                }
                state.clear_model_attempt();
            }
            RunEvent::MessagesCommitted(committed) => {
                if matches!(
                    self.handle_messages_committed(committed, state, coordinator)
                        .await?,
                    CommitDisposition::Cancelled
                ) {
                    self.delivery_tasks.abort_all();
                    self.abort_execs().await;
                    return Ok(Some(RunFinish::Transport(TransportFinish::Cancelled)));
                }
            }
            RunEvent::Ended(outcome) => {
                if self.superseded.is_cancelled() {
                    coordinator.abort();
                    self.delivery_tasks.abort_all();
                    self.abort_execs().await;
                    return Ok(Some(RunFinish::Transport(TransportFinish::Cancelled)));
                }
                let finish = match outcome {
                    RunOutcome::Completed => {
                        coordinator
                            .publish_completed(state, self.context.compacting)
                            .await?
                    }
                    RunOutcome::Cancelled => {
                        coordinator.abort();
                        self.delivery_tasks.abort_all();
                        self.abort_execs().await;
                        RunFinish::Transport(TransportFinish::Cancelled)
                    }
                    RunOutcome::Failed(failure) => {
                        coordinator.abort();
                        self.delivery_tasks.abort_all();
                        self.abort_execs().await;
                        RunFinish::Transport(TransportFinish::Failed(cursor_error(failure)))
                    }
                };
                return Ok(Some(finish));
            }
        }
        Ok(None)
    }

    async fn handle_messages_committed(
        &mut self,
        committed: MessagesCommitted,
        state: &mut OutputState,
        coordinator: &CheckpointCoordinator,
    ) -> Result<CommitDisposition> {
        if matches!(&committed.cause, CommitCause::RuntimeEvent { .. }) {
            state.clear_model_attempt();
        }
        if let CommitCause::RuntimeEvent { event_id } = &committed.cause {
            // Injections key `pending_injections` by their raw
            // injection id and commit under `inject-context:{id}`,
            // while runtime user messages key it by (and commit
            // under) the full `user-message:{id}` event id. Strip
            // the injection prefix when present and otherwise use
            // the event id verbatim so both are cleared and emit
            // their delivered/appended events.
            let injection_id = event_id
                .strip_prefix("inject-context:")
                .unwrap_or(event_id.as_str());
            if let Some(pending) = self.pending_injections.remove(injection_id) {
                let delivered_at_ms =
                    crate::cursor::tools::runtime::now_ms().min(i64::MAX as u64) as i64;
                self.handle.emit(&events::context_injection_delivered(
                    injection_id.to_owned(),
                    pending.delivery_batch_id.clone(),
                    delivered_at_ms,
                ))?;
                if let Some(user_message) = pending.user_message {
                    self.handle
                        .emit(&events::user_message_appended(user_message))?;
                }
            }
        }
        if let CommitCause::ToolRoundStarted(round_id) = &committed.cause {
            state.active_round = Some(round_id.clone());
        }
        let mut tool_round_settled = false;
        if let CommitCause::ToolResult {
            call_id,
            interrupted,
        } = &committed.cause
        {
            let snapshot =
                self.store
                    .tool_round(
                        state.active_round.as_ref().ok_or_else(|| {
                            Error::Protocol("tool commit has no active round".into())
                        })?,
                    )
                    .await?
                    .ok_or_else(|| Error::Store("active tool round disappeared".into()))?;
            let call = snapshot
                .calls
                .iter()
                .find(|call| call.call_id == *call_id)
                .ok_or_else(|| {
                    Error::Protocol(format!(
                        "committed call is absent from tool round: {call_id}"
                    ))
                })?;
            if !interrupted {
                let completion = state.completions.remove(call_id).ok_or_else(|| {
                    Error::Protocol(format!(
                        "core committed a tool result without typed Cursor state: {call_id}"
                    ))
                })?;
                self.handle
                    .emit(&codec::tool_completed(call, &completion))?;
                state.presentation.tool_completed(&completion);
            }
            state.completed.insert(call_id.clone());
            tool_round_settled = snapshot.status == ToolRoundStatus::Settled;
        }
        coordinator
            .coordinate_commit(committed, tool_round_settled, state, &self.tool_runtime)
            .await
    }

    fn handle_injection_delivery(
        &mut self,
        result: std::result::Result<(String, CommandResult), tokio::task::JoinError>,
    ) {
        match result {
            Ok((_injection_id, CommandResult::Applied | CommandResult::Duplicate)) => {}
            Ok((injection_id, delivery)) => {
                tracing::warn!(
                    request_id = %self.context.request_id,
                    run_id = %self.run.run_id(),
                    %injection_id,
                    ?delivery,
                    "injection delivery did not apply to active Run"
                );
                self.pending_injections.remove(&injection_id);
            }
            Err(error) => {
                tracing::warn!(
                    request_id = %self.context.request_id,
                    run_id = %self.run.run_id(),
                    %error,
                    "injection delivery task failed"
                );
            }
        }
    }

    async fn abort_execs(&self) {
        for id in self.tool_runtime.drain_running().await {
            let _ = self.handle.emit(&codec::abort(id));
        }
    }

    async fn forward_completion(
        &self,
        mut completion: ToolCompletion,
        state: &mut OutputState,
    ) -> Result<Option<ToolCompletion>> {
        if state
            .interrupted_tool_calls
            .contains(&completion.result().call_id)
        {
            return Ok(None);
        }
        if let Some(image) = completion.take_read_image() {
            let blob_id = self.store.put_blob(&image.data, &[]).await?;
            completion.persist_read_image(&blob_id, &image)?;
        }
        let result = completion.result();
        if result.call_id.is_empty() {
            return Err(Error::Protocol("tool result call_id is empty".into()));
        }
        if state.completions.contains_key(&result.call_id) {
            return Err(Error::Protocol(format!(
                "duplicate tool result call_id: {}",
                result.call_id
            )));
        }
        if !accept_tool_completion(
            self.run.tool_result(result.clone()).await,
            &self.context.request_id,
            self.run.run_id().as_str(),
            &result.call_id,
        )? {
            return Ok(None);
        }
        state
            .completions
            .insert(result.call_id.clone(), completion.clone());
        self.checkpoint.goal().note_tool_call();
        let Some(dispatched) = self.tools.continue_after(&result.call_id).await? else {
            return Ok(None);
        };
        for message in dispatched.messages {
            self.handle.emit(&message)?;
        }
        Ok(dispatched.completion)
    }

    async fn forward_user_message(
        &mut self,
        action: pb::UserMessageAction,
        state: &mut OutputState,
    ) -> Result<()> {
        let user_message = action.user_message.clone().ok_or_else(|| {
            Error::Protocol("Cursor user message action has no UserMessage".into())
        })?;
        let injection_id = format!("user-message:{}", user_message.message_id);
        let message = compile_user_message_action(
            &action,
            self.context.mode,
            &self.compiler,
            &self.blob_sync,
        )
        .await?;
        self.queue_injection(injection_id, Some(user_message), message, state)
            .await
    }

    async fn forward_injection(
        &mut self,
        action: pb::InjectContextAction,
        state: &mut OutputState,
    ) -> Result<()> {
        if action.injection_id.is_empty() {
            return Err(Error::Protocol(
                "InjectContextAction has no injection_id".into(),
            ));
        }
        if self.injection_ids.contains(&action.injection_id) {
            return Ok(());
        }
        if action.expected_run_id != self.context.request_id {
            let reason = format!(
                "InjectContextAction expected run {}, active run is {}",
                action.expected_run_id, self.context.request_id
            );
            self.handle.emit(&events::context_injection_rejected(
                action.injection_id.clone(),
                reason,
            ))?;
            self.injection_ids.insert(action.injection_id);
            return Ok(());
        }
        let user_message = match action.payload.as_ref() {
            Some(pb::inject_context_action::Payload::UserContext(context)) => {
                context.user_message.clone()
            }
            _ => None,
        };
        let message =
            compile_injection(&action, self.context.mode, &self.compiler, &self.blob_sync).await?;
        self.queue_injection(action.injection_id, user_message, message, state)
            .await
    }

    async fn queue_injection(
        &mut self,
        injection_id: String,
        user_message: Option<pb::UserMessage>,
        message: crate::model::CanonicalMessage,
        state: &mut OutputState,
    ) -> Result<()> {
        let delivery_batch_id = injection_id.clone();
        self.injection_ids.insert(injection_id.clone());
        self.pending_injections.insert(
            injection_id.clone(),
            PendingInjection {
                user_message,
                delivery_batch_id,
            },
        );
        self.handle
            .emit(&events::context_injection_queued(injection_id.clone()))?;
        state.mark_active_round_interrupted();
        self.interrupt_execs().await;
        let event_id = message
            .runtime_event_id
            .clone()
            .ok_or_else(|| Error::Protocol("runtime message has no event identity".into()))?;
        let registry = self.registry.clone();
        let conversation_id = ConversationId::new(&self.context.exec.conversation_id);
        self.delivery_tasks.spawn(async move {
            let result = registry
                .deliver(
                    &conversation_id,
                    CompiledMessages {
                        event_id,
                        target_run_id: None,
                        messages: vec![message],
                        delivery: MessageDelivery::BreakMessages,
                    },
                )
                .await;
            (injection_id, result)
        });
        Ok(())
    }

    async fn interrupt_execs(&self) {
        for id in self.tools.interrupt_for_message().await {
            let _ = self.handle.emit(&codec::abort(id));
        }
    }
}

enum Input {
    Event(Option<RunEvent>),
    Completion(ToolCompletion),
    CompletionResult(Option<Result<ToolCompletion>>),
    RuntimeAction(Option<Box<RuntimeAction>>),
    CheckpointFailure(Option<Error>),
    InjectionDelivery(Option<std::result::Result<(String, CommandResult), tokio::task::JoinError>>),
}

fn cursor_error(failure: RunFailure) -> Error {
    match failure {
        RunFailure::Protocol(message) => Error::Protocol(message),
        RunFailure::Provider {
            message,
            http_status,
        } => Error::Provider {
            message,
            http_status,
        },
        RunFailure::Store(message) => Error::Store(message),
        RunFailure::Client(message) => Error::Protocol(message),
    }
}

fn accept_tool_completion(
    delivery: CommandResult,
    request_id: &str,
    run_id: &str,
    call_id: &str,
) -> Result<bool> {
    match delivery {
        CommandResult::Applied | CommandResult::Duplicate => Ok(true),
        CommandResult::RunClosing | CommandResult::RunEnded => {
            tracing::warn!(
                request_id,
                run_id,
                call_id,
                ?delivery,
                "ignoring ToolCompletion delivered after Run stopped accepting results"
            );
            Ok(false)
        }
        CommandResult::StaleTarget => Err(Error::NotFound(request_id.into())),
    }
}

pub(crate) fn finish_success(handle: &TransportHandle) {
    handle.emit_frame(crate::cursor::protocol::connect::encode_end_stream());
    handle.close_output();
}

pub(crate) fn finish_failed(handle: &TransportHandle, error: &Error) -> Result<()> {
    use crate::cursor::protocol::connect::{
        encode_end_stream, encode_error_end_stream, ConnectCode, ConnectErrorDetail,
        ConnectStreamError,
    };
    use crate::cursor::protocol::proto::aiserver::v1 as ai;

    let plain = |code, message| ConnectStreamError {
        code,
        message,
        details: Vec::new(),
    };
    let stream_error = match error {
        Error::Provider { .. } | Error::Http(_) => {
            let detail = ai::ErrorDetails {
                error: ai::error_details::Error::ProviderError as i32,
                details: Some(ai::CustomErrorDetails {
                    title: "Provider Error".into(),
                    detail: error.to_string(),
                    allow_command_links_potentially_unsafe_please_only_use_for_handwritten_trusted_markdown: Some(true),
                    is_retryable: Some(true),
                    show_request_id: Some(true),
                    should_show_immediate_error: Some(false),
                }),
                is_expected: Some(true),
            };
            ConnectStreamError {
                code: ConnectCode::Unavailable,
                message: error.to_string(),
                details: vec![ConnectErrorDetail {
                    type_name: "aiserver.v1.ErrorDetails".into(),
                    value: STANDARD_NO_PAD.encode(detail.encode_to_vec()),
                }],
            }
        }
        Error::Protocol(message) => plain(ConnectCode::InvalidArgument, message.clone()),
        Error::Decode(_) | Error::Json(_) => plain(ConnectCode::InvalidArgument, error.to_string()),
        Error::NotFound(_) => plain(ConnectCode::NotFound, error.to_string()),
        Error::Cancelled => plain(ConnectCode::Canceled, error.to_string()),
        _ => plain(ConnectCode::Internal, error.to_string()),
    };
    handle
        .emit_frame(encode_error_end_stream(&stream_error).unwrap_or_else(|_| encode_end_stream()));
    handle.close_output();
    Ok(())
}

pub(crate) fn finish_cancelled(handle: &TransportHandle) -> Result<()> {
    use crate::cursor::protocol::connect::{
        encode_end_stream, encode_error_end_stream, ConnectCode, ConnectStreamError,
    };
    let error = ConnectStreamError {
        code: ConnectCode::Canceled,
        message: "run was cancelled".into(),
        details: Vec::new(),
    };
    handle.emit_frame(encode_error_end_stream(&error).unwrap_or_else(|_| encode_end_stream()));
    handle.close_output();
    Ok(())
}

fn session_failure(error: &Error) -> RunFailure {
    match error {
        Error::Provider {
            message,
            http_status,
        } => RunFailure::Provider {
            message: message.clone(),
            http_status: *http_status,
        },
        Error::Http(source) => RunFailure::Provider {
            message: error.to_string(),
            http_status: source.status().map(|status| status.as_u16()),
        },
        Error::Store(_) | Error::Database(_) | Error::Migration(_) => {
            RunFailure::Store(error.to_string())
        }
        Error::Protocol(message) => RunFailure::Protocol(message.clone()),
        _ => RunFailure::Protocol(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{accept_tool_completion, checkpoint_coord::checkpoint_context_tokens};
    use crate::{cursor::protocol::proto::agent::v1 as pb, run::CommandResult, Error};

    #[test]
    fn compacted_checkpoint_replaces_the_in_memory_context_usage() {
        let compacted = pb::ConversationStateStructure {
            token_details: Some(pb::ConversationTokenDetails {
                used_tokens: 20_000,
                ..Default::default()
            }),
            ..Default::default()
        };

        assert_eq!(checkpoint_context_tokens(&compacted), Some(20_000));
        assert_eq!(
            checkpoint_context_tokens(&pb::ConversationStateStructure::default()),
            None
        );
    }

    #[test]
    fn closing_and_ended_runs_ignore_known_tool_completions() {
        for delivery in [CommandResult::RunClosing, CommandResult::RunEnded] {
            assert!(!accept_tool_completion(delivery, "request", "run", "call").unwrap());
        }
    }

    #[test]
    fn stale_target_remains_an_error() {
        assert!(matches!(
            accept_tool_completion(CommandResult::StaleTarget, "request", "run", "call"),
            Err(Error::NotFound(request_id)) if request_id == "request"
        ));
    }
}
