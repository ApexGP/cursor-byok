//! Manages per-generation Run activation, replacement, and execution.

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        checkpoint::{CheckpointBuilder, PendingSteps},
        compile,
        goal::GoalHandle,
        protocol::proto::agent::v1 as pb,
        services::{blob_sync::BlobSynchronizer, context_sync::RequestContextSynchronizer},
        tools::{
            codec,
            runtime::CursorToolRuntime,
            tool_call_result::{tool_result_channel, ToolResultReceiver, ToolResultSender},
            ToolDispatcher,
        },
        transport::TransportHandle,
    },
    run::{CommandResult, RunEngine, RunHandle},
};

use super::{
    actor::ConversationActor, CompiledMessages, ConversationDependencies, ConversationOutput,
    ConversationOutputDependencies, ConversationRegistry, MessageDelivery, RunFinish,
    TransportCommand, TransportFinish,
};

#[derive(Clone)]
pub(super) struct RunGeneration {
    pub(super) id: u64,
    pub(super) request: pb::AgentRunRequest,
    pub(super) goal: GoalHandle,
    pub(super) superseded: CancellationToken,
    pub(super) finished: CancellationToken,
    pub(super) run: Arc<parking_lot::Mutex<Option<RunHandle>>>,
    pub(super) results: ToolResultSender,
    pub(super) runtime_actions: mpsc::UnboundedSender<compile::RuntimeAction>,
    pub(super) tool_runtime: CursorToolRuntime,
    pub(super) tools: ToolDispatcher,
    /// Conversation state last published to the client. A goal continuation
    /// resumes from it so the turn it extends is part of the next request.
    pub(super) published: Arc<parking_lot::Mutex<Option<pb::ConversationStateStructure>>>,
}

struct FinishGeneration(CancellationToken);

impl Drop for FinishGeneration {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct GenerationContext {
    registry: ConversationRegistry,
    handle: TransportHandle,
    request: pb::AgentRunRequest,
    dependencies: ConversationDependencies,
    blob_sync: BlobSynchronizer,
    context_sync: RequestContextSynchronizer,
    generation: RunGeneration,
    previous_finished: Option<CancellationToken>,
    results: ToolResultReceiver,
    runtime_actions: mpsc::UnboundedReceiver<compile::RuntimeAction>,
}

impl ConversationActor {
    pub(super) async fn start_generation(
        &mut self,
        request: pb::AgentRunRequest,
        previous_goal: Option<GoalHandle>,
    ) {
        let previous_finished = if let Some(previous) = self.current.take() {
            previous.superseded.cancel();
            if let Some(run) = previous.run.lock().clone() {
                run.cancel();
            }
            for id in previous.tool_runtime.interrupt_for_run_replacement().await {
                let _ = self.handle.emit(&codec::abort(id));
            }
            Some(previous.finished.clone())
        } else {
            None
        };
        let (results, result_receiver) = tool_result_channel();
        let (runtime_actions, runtime_action_receiver) =
            mpsc::unbounded_channel::<compile::RuntimeAction>();
        let tool_runtime = self.tool_runtime_factory.next_run();
        let goal = GoalHandle::for_generation(
            previous_goal,
            request
                .conversation_state
                .as_ref()
                .and_then(|state| state.goal_state.clone()),
        );
        let tools = ToolDispatcher::with_results(
            tool_runtime.clone(),
            results.clone(),
            self.dependencies.store.clone(),
            self.dependencies.web_cache.clone(),
        )
        .with_clients(self.dependencies.clients.clone());
        let generation = RunGeneration {
            id: self.next_generation,
            request: request.clone(),
            goal,
            superseded: CancellationToken::new(),
            finished: CancellationToken::new(),
            run: Arc::new(parking_lot::Mutex::new(None)),
            results,
            runtime_actions,
            tool_runtime,
            tools,
            published: Arc::new(parking_lot::Mutex::new(None)),
        };
        self.next_generation = self.next_generation.saturating_add(1);
        self.current = Some(generation.clone());
        spawn_run_request(GenerationContext {
            registry: self.registry.clone(),
            handle: self.handle.clone(),
            request,
            dependencies: self.dependencies.clone(),
            blob_sync: self.blob_sync.clone(),
            context_sync: self.context_sync.clone(),
            generation,
            previous_finished,
            results: result_receiver,
            runtime_actions: runtime_action_receiver,
        });
    }
}

fn spawn_run_request(ctx: GenerationContext) {
    tokio::spawn(async move {
        let GenerationContext {
            registry,
            handle,
            mut request,
            dependencies,
            blob_sync,
            context_sync,
            generation,
            previous_finished,
            results,
            runtime_actions,
        } = ctx;
        let _finished = FinishGeneration(generation.finished.clone());
        if let Some(previous_finished) = previous_finished {
            // Wait unconditionally so chained replacements (`A -> B -> C`) on
            // the same transport cannot release `B.finished` while `A` is still
            // shutting down.
            previous_finished.cancelled().await;
        }
        if generation.superseded.is_cancelled() {
            return;
        }
        fill_missing_user_message_id(&mut request, handle.request_id());

        let mut checkpoint = CheckpointBuilder::new(
            dependencies.store.clone(),
            blob_sync.clone(),
            handle.parent().map(|parent| parent.tool_call_id.clone()),
            request.conversation_state.clone(),
            generation.goal.clone(),
            generation.published.clone(),
        );
        let subagent_model = handle
            .parent()
            .and_then(|parent| dependencies.subagent_models.get(&parent.tool_call_id));
        let prepared = tokio::select! {
            biased;
            _ = generation.superseded.cancelled() => return,
            prepared = compile::prepare(
                handle.request_id(),
                &request,
                compile::PrepareDependencies {
                    compiler: &dependencies.compiler,
                    store: &dependencies.store,
                    checkpoint: &checkpoint,
                    blob_sync: &blob_sync,
                    context_sync: &context_sync,
                    local_rules_dir: dependencies.local_rules_dir.as_deref(),
                    subagent_models: &dependencies.subagent_models,
                    subagent_model: subagent_model.as_ref(),
                },
            ) => prepared,
        };
        let (mut prepared, context) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if generation.superseded.is_cancelled() {
                    return;
                }
                tracing::error!(
                    request_id = handle.request_id(),
                    %error,
                    "failed to prepare Cursor Run"
                );
                let _ = handle
                    .command(TransportCommand::RunFinished {
                        generation: generation.id,
                        finish: RunFinish::Transport(TransportFinish::Failed(error)),
                    })
                    .await;
                return;
            }
        };
        checkpoint.configure(
            prepared.model.model_id.clone(),
            prepared.model.context_window_tokens,
            context.checkpoint_prompt.instructions.clone(),
            context.checkpoint_prompt.tools.clone(),
            context.dynamic_tools.keys().cloned().collect(),
            context.turn_user.clone(),
        );
        if context.skip_model {
            let messages = dependencies
                .store
                .load_checkpoint_messages(prepared.base_checkpoint_id)
                .await;
            let state = match messages {
                Ok(messages) => {
                    checkpoint
                        .settled(&messages, context.mode, &PendingSteps::default())
                        .await
                }
                Err(error) => Err(error),
            };
            let finish = match state {
                Ok(state) => match checkpoint.publish(&handle, &state).await {
                    Ok(()) => RunFinish::Transport(TransportFinish::Success),
                    Err(error) => {
                        tracing::error!(
                            request_id = handle.request_id(),
                            %error,
                            "failed to publish goal checkpoint"
                        );
                        RunFinish::Transport(TransportFinish::Failed(error))
                    }
                },
                Err(error) => {
                    tracing::error!(
                        request_id = handle.request_id(),
                        %error,
                        "failed to build goal checkpoint"
                    );
                    RunFinish::Transport(TransportFinish::Failed(error))
                }
            };
            if !generation.superseded.is_cancelled() {
                let _ = handle
                    .command(TransportCommand::RunFinished {
                        generation: generation.id,
                        finish,
                    })
                    .await;
            }
            return;
        }
        if context.background_completion {
            let event_id = prepared
                .initial_messages
                .first()
                .and_then(|message| message.runtime_event_id.clone())
                .unwrap_or_else(|| format!("background:{}", prepared.run_id));
            match registry
                .deliver(
                    &prepared.conversation_id,
                    CompiledMessages {
                        event_id,
                        target_run_id: None,
                        messages: prepared.initial_messages.clone(),
                        delivery: MessageDelivery::InsertMessages,
                    },
                )
                .await
            {
                CommandResult::Applied | CommandResult::Duplicate => {
                    if !generation.superseded.is_cancelled() {
                        let _ = handle
                            .command(TransportCommand::RunFinished {
                                generation: generation.id,
                                finish: RunFinish::Transport(TransportFinish::Success),
                            })
                            .await;
                    }
                    return;
                }
                CommandResult::RunClosing => {
                    prepared.initial_messages.clear();
                    tokio::select! {
                        biased;
                        _ = generation.superseded.cancelled() => return,
                        _ = registry.wait_until_idle(&prepared.conversation_id) => {}
                    }
                }
                CommandResult::RunEnded => {
                    prepared.initial_messages.clear();
                }
                CommandResult::StaleTarget => {
                    if !generation.superseded.is_cancelled() {
                        let _ = handle
                            .command(TransportCommand::RunFinished {
                                generation: generation.id,
                                finish: RunFinish::Transport(TransportFinish::Success),
                            })
                            .await;
                    }
                    return;
                }
            }
        }
        if generation.superseded.is_cancelled() {
            return;
        }

        let run_id = prepared.run_id.clone();
        let conversation_id = prepared.conversation_id.clone();
        let (port, core, run_handle) = crate::run::channel(run_id.clone(), 256);
        *generation.run.lock() = Some(run_handle.clone());
        if generation.superseded.is_cancelled() {
            run_handle.cancel();
            port.phase.finish();
            *generation.run.lock() = None;
            return;
        }
        let pending = if context.background_completion {
            match registry
                .activate_if_idle_with_pending(
                    conversation_id.clone(),
                    run_id.clone(),
                    run_handle.clone(),
                    generation.superseded.clone(),
                    generation.finished.clone(),
                )
                .await
            {
                Some(pending) => pending,
                None => {
                    run_handle.cancel();
                    port.phase.finish();
                    *generation.run.lock() = None;
                    let finish = if generation.superseded.is_cancelled() {
                        RunFinish::Transport(TransportFinish::Cancelled)
                    } else {
                        RunFinish::Transport(TransportFinish::Success)
                    };
                    let _ = handle
                        .command(TransportCommand::RunFinished {
                            generation: generation.id,
                            finish,
                        })
                        .await;
                    return;
                }
            }
        } else {
            if !registry
                .activate(
                    conversation_id.clone(),
                    run_id.clone(),
                    run_handle.clone(),
                    generation.superseded.clone(),
                    generation.finished.clone(),
                )
                .await
            {
                run_handle.cancel();
                port.phase.finish();
                *generation.run.lock() = None;
                let _ = handle
                    .command(TransportCommand::RunFinished {
                        generation: generation.id,
                        finish: RunFinish::Transport(TransportFinish::Cancelled),
                    })
                    .await;
                return;
            }
            registry.take_pending(&conversation_id).await
        };
        if !pending.is_empty() {
            let mut messages = pending
                .into_iter()
                .flat_map(|pending| pending.messages)
                .collect::<Vec<_>>();
            messages.extend(prepared.initial_messages);
            prepared.initial_messages = messages;
            if let Ok(checkpoint) = dependencies
                .store
                .ensure_conversation(&prepared.conversation_id)
                .await
            {
                prepared.base_checkpoint_id = checkpoint;
            }
        }
        if !prepared.initial_messages.is_empty() {
            match dependencies
                .store
                .match_checkpoint_prefix(
                    &prepared.conversation_id,
                    prepared.base_checkpoint_id,
                    &prepared.initial_messages,
                )
                .await
            {
                Ok((checkpoint, reused)) => {
                    prepared.base_checkpoint_id = checkpoint;
                    prepared.initial_messages.drain(..reused);
                }
                Err(error) => {
                    run_handle.cancel();
                    port.phase.finish();
                    registry.release(&conversation_id, &run_id).await;
                    if generation
                        .run
                        .lock()
                        .as_ref()
                        .is_some_and(|run| run.run_id() == &run_id)
                    {
                        *generation.run.lock() = None;
                    }
                    let finish = if generation.superseded.is_cancelled() {
                        RunFinish::Transport(TransportFinish::Cancelled)
                    } else {
                        tracing::error!(
                            request_id = handle.request_id(),
                            %error,
                            "failed to align prepared checkpoints with conversation head"
                        );
                        RunFinish::Transport(TransportFinish::Failed(error))
                    };
                    let _ = handle
                        .command(TransportCommand::RunFinished {
                            generation: generation.id,
                            finish,
                        })
                        .await;
                    return;
                }
            }
        }
        if generation.superseded.is_cancelled() {
            run_handle.cancel();
            port.phase.finish();
            registry.release(&conversation_id, &run_id).await;
            if generation
                .run
                .lock()
                .as_ref()
                .is_some_and(|run| run.run_id() == &run_id)
            {
                *generation.run.lock() = None;
            }
            let _ = handle
                .command(TransportCommand::RunFinished {
                    generation: generation.id,
                    finish: RunFinish::Transport(TransportFinish::Cancelled),
                })
                .await;
            return;
        }
        let cancellation = run_handle.cancellation();
        let engine = RunEngine::new(dependencies.store.clone(), dependencies.provider.clone());
        let core_run = tokio::spawn(async move { engine.run(prepared, port, cancellation).await });
        let output = ConversationOutput::new(
            handle.clone(),
            dependencies.store.clone(),
            context,
            core,
            run_handle,
            registry.clone(),
            ConversationOutputDependencies {
                superseded: generation.superseded.clone(),
                tools: generation.tools.clone(),
                results,
                runtime_actions,
                compiler: dependencies.compiler.clone(),
                blob_sync,
                checkpoint,
                tool_runtime: generation.tool_runtime.clone(),
            },
        );
        let finish = match output.run().await {
            Ok(finish) => finish,
            Err(error) => {
                if generation.superseded.is_cancelled() {
                    RunFinish::Transport(TransportFinish::Cancelled)
                } else {
                    tracing::error!(
                        request_id = handle.request_id(),
                        %error,
                        "Cursor session failed"
                    );
                    RunFinish::Transport(TransportFinish::Failed(error))
                }
            }
        };
        let _ = core_run.await;
        registry.release(&conversation_id, &run_id).await;
        if generation
            .run
            .lock()
            .as_ref()
            .is_some_and(|run| run.run_id() == &run_id)
        {
            *generation.run.lock() = None;
        }
        let _ = handle
            .command(TransportCommand::RunFinished {
                generation: generation.id,
                finish,
            })
            .await;
    });
}

fn fill_missing_user_message_id(request: &mut pb::AgentRunRequest, request_id: &str) {
    // A transport can carry several follow-up actions. Prefer the per-run id
    // so two empty message ids on one transport cannot collapse into one.
    let identity = request
        .run_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .unwrap_or(request_id)
        .to_string();
    let Some(pb::conversation_action::Action::UserMessageAction(action)) = request
        .action
        .as_mut()
        .and_then(|action| action.action.as_mut())
    else {
        return;
    };
    let Some(user) = action.user_message.as_mut() else {
        return;
    };
    if user.message_id.is_empty() {
        user.message_id = format!("byok-subagent:{identity}");
        tracing::warn!(
            request_id,
            %identity,
            "Cursor user message has no message_id; synthesized one"
        );
    }
}

#[cfg(test)]
mod user_message_id_tests {
    use super::*;

    fn request(message_id: &str) -> pb::AgentRunRequest {
        pb::AgentRunRequest {
            action: Some(pb::ConversationAction {
                action: Some(pb::conversation_action::Action::UserMessageAction(
                    pb::UserMessageAction {
                        user_message: Some(pb::UserMessage {
                            message_id: message_id.into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn message_id(request: &pb::AgentRunRequest) -> &str {
        let Some(pb::conversation_action::Action::UserMessageAction(action)) = request
            .action
            .as_ref()
            .and_then(|action| action.action.as_ref())
        else {
            panic!("expected user message action");
        };
        action
            .user_message
            .as_ref()
            .expect("user message")
            .message_id
            .as_str()
    }

    #[test]
    fn synthesizes_a_missing_user_message_id_for_subagent_runs() {
        let mut request = request("");
        fill_missing_user_message_id(&mut request, "request-1");
        assert_eq!(message_id(&request), "byok-subagent:request-1");
    }

    #[test]
    fn prefers_the_run_id_for_follow_up_actions() {
        let mut request = request("");
        request.run_id = Some("run-1".into());
        fill_missing_user_message_id(&mut request, "request-1");
        assert_eq!(message_id(&request), "byok-subagent:run-1");
    }

    #[test]
    fn preserves_an_existing_user_message_id() {
        let mut request = request("client-message");
        fill_missing_user_message_id(&mut request, "request-1");
        assert_eq!(message_id(&request), "client-message");
    }
}
