//! Runs the per-transport conversation event loop.

use tokio::sync::mpsc;

use crate::{
    cursor::{
        compile,
        goal::STATUS_ACTIVE,
        protocol::proto::agent::v1 as pb,
        services::{blob_sync::BlobSynchronizer, context_sync::RequestContextSynchronizer},
        tools::{codec, compat, runtime::CursorToolRuntime, ClientToolEvent},
        transport::{OrderedInbox, TransportHandle},
    },
    run::RunPhase,
};

use super::{
    generation::RunGeneration, goal_loop::CONTINUATION_IDLE_TIMEOUT, ConversationDependencies,
    ConversationRegistry, RunFinish, TransportCommand, TransportFinish,
};

struct TransportActorGuard(TransportHandle);

impl Drop for TransportActorGuard {
    fn drop(&mut self) {
        self.0.close_transport();
    }
}

pub(super) struct ConversationActor {
    pub(super) registry: ConversationRegistry,
    pub(super) handle: TransportHandle,
    receiver: mpsc::Receiver<TransportCommand>,
    pub(super) dependencies: ConversationDependencies,
    pub(super) blob_sync: BlobSynchronizer,
    pub(super) context_sync: RequestContextSynchronizer,
    pub(super) tool_runtime_factory: CursorToolRuntime,
    inbox: OrderedInbox<pb::AgentClientMessage>,
    pub(super) current: Option<RunGeneration>,
    pub(super) next_generation: u64,
    pending_finish: Option<(u64, TransportFinish)>,
    draining: bool,
    waiting_for_action: bool,
}

impl ConversationActor {
    pub(super) fn new(
        registry: ConversationRegistry,
        handle: TransportHandle,
        receiver: mpsc::Receiver<TransportCommand>,
    ) -> Self {
        let dependencies = registry.dependencies().clone();
        let blob_sync = BlobSynchronizer::new(
            handle.request_id().into(),
            dependencies.store.clone(),
            handle.clone(),
        );
        let context_sync =
            RequestContextSynchronizer::new(handle.clone(), dependencies.store.clone());
        Self {
            registry,
            handle,
            receiver,
            dependencies,
            blob_sync,
            context_sync,
            tool_runtime_factory: CursorToolRuntime::default(),
            inbox: OrderedInbox::starting_at(0),
            current: None,
            next_generation: 1,
            pending_finish: None,
            draining: false,
            waiting_for_action: false,
        }
    }

    pub(super) async fn run(mut self) {
        let _actor_guard = TransportActorGuard(self.handle.clone());
        while let Some(command) = self.next_command().await {
            if !self.handle_command(command).await {
                break;
            }
        }
    }

    async fn next_command(&mut self) -> Option<TransportCommand> {
        loop {
            if self.draining {
                if !self.handle.admissions_drained() {
                    tokio::select! {
                        command = self.receiver.recv() => match command {
                            Some(command) => return Some(command),
                            None => {
                                self.finish_pending();
                                return None;
                            }
                        },
                        _ = self.handle.wait_admissions_drained() => continue,
                    }
                } else {
                    self.handle.mark_draining();
                    match self.receiver.try_recv() {
                        Ok(command) => return Some(command),
                        Err(mpsc::error::TryRecvError::Empty)
                        | Err(mpsc::error::TryRecvError::Disconnected) => {
                            self.finish_pending();
                            return None;
                        }
                    }
                }
            } else if self.waiting_for_action {
                tokio::select! {
                    command = self.receiver.recv() => match command {
                        Some(command) => return Some(command),
                        None => {
                            self.handle.mark_disconnected();
                            super::finish_success(&self.handle);
                            return None;
                        }
                    },
                    _ = tokio::time::sleep(CONTINUATION_IDLE_TIMEOUT) => {
                        let Some(generation) = self.current.as_ref() else {
                            super::finish_success(&self.handle);
                            return None;
                        };
                        self.handle.begin_close();
                        self.pending_finish = Some((generation.id, TransportFinish::Success));
                        self.draining = true;
                        self.waiting_for_action = false;
                        continue;
                    }
                }
            } else {
                match self.receiver.recv().await {
                    Some(command) => return Some(command),
                    None => {
                        self.handle.mark_disconnected();
                        if let Some(generation) = self.current.as_ref() {
                            generation.superseded.cancel();
                            if let Some(run) = generation.run.lock().clone() {
                                run.cancel();
                            }
                        }
                        super::finish_cancelled(&self.handle).ok();
                        return None;
                    }
                }
            }
        }
    }

    async fn handle_command(&mut self, command: TransportCommand) -> bool {
        match command {
            TransportCommand::Disconnect => {
                self.handle.mark_disconnected();
                if let Some(generation) = self.current.as_ref() {
                    generation.superseded.cancel();
                    if let Some(run) = generation.run.lock().clone() {
                        run.cancel();
                    }
                    for id in generation.tool_runtime.drain_running().await {
                        let _ = self.handle.emit(&codec::abort(id));
                    }
                }
                let turn_completed = self.waiting_for_action
                    || self.current.as_ref().is_some_and(|generation| {
                        generation
                            .run
                            .lock()
                            .as_ref()
                            .is_none_or(|run| run.phase() != RunPhase::Running)
                    });
                if turn_completed {
                    super::finish_success(&self.handle);
                } else {
                    super::finish_cancelled(&self.handle).ok();
                }
                false
            }
            TransportCommand::RunFinished { generation, finish } => {
                if self
                    .current
                    .as_ref()
                    .is_none_or(|current| current.id != generation)
                {
                    return true;
                }
                match finish {
                    RunFinish::TurnCompleted => {
                        self.pending_finish = None;
                        self.draining = false;
                        // A goal keeps the turn open: the continuation
                        // starts here instead of waiting for Cursor to
                        // schedule one after it observed the turn end.
                        self.waiting_for_action = !self.continue_goal().await;
                    }
                    RunFinish::Transport(finish) => {
                        self.waiting_for_action = false;
                        self.handle.begin_close();
                        self.pending_finish = Some((generation, finish));
                        self.draining = true;
                    }
                }
                true
            }
            TransportCommand::Append { seqno, message } => {
                let ready = self.inbox.push(seqno, *message);
                for (_seqno, message) in ready {
                    if !self.handle_client_message(message).await {
                        return false;
                    }
                }
                true
            }
        }
    }

    async fn handle_client_message(&mut self, message: pb::AgentClientMessage) -> bool {
        match message.message {
            Some(pb::agent_client_message::Message::RunRequest(request)) => {
                self.waiting_for_action = false;
                if self.draining {
                    self.handle.reopen();
                    self.draining = false;
                    self.pending_finish = None;
                }
                if let Some(conversation_id) = request.conversation_id.as_deref() {
                    if let Err(error) = self.handle.set_conversation_id(conversation_id) {
                        tracing::error!(
                            request_id = self.handle.request_id(),
                            %error,
                            "invalid Cursor conversation id"
                        );
                        let _ = super::finish_failed(&self.handle, &error);
                        return false;
                    }
                }
                self.start_generation(request, None).await;
            }
            Some(pb::agent_client_message::Message::ExecClientMessage(message)) => {
                if self.context_sync.handle_client(&message).await {
                    return true;
                }
                let Some(generation) = self.current.as_ref() else {
                    return true;
                };
                match codec::client_event(&message, &generation.tool_runtime).await {
                    Ok(codec::ClientExecEvent::Delta(message)) => {
                        let _ = self.handle.emit(&message);
                    }
                    Ok(codec::ClientExecEvent::Message(message)) => {
                        let _ = self.handle.emit(&message);
                    }
                    Ok(codec::ClientExecEvent::Completed(result)) => {
                        generation.results.send(*result)
                    }
                    Ok(codec::ClientExecEvent::Pending) => {}
                    Err(error) => generation.results.send_error(error),
                }
            }
            Some(pb::agent_client_message::Message::ExecClientControlMessage(message)) => {
                use pb::exec_client_control_message::Message;
                match message.message {
                    Some(Message::StreamClose(close)) => {
                        if self.context_sync.handle_stream_close(close.id).await {
                            return true;
                        }
                        let Some(generation) = self.current.as_ref() else {
                            return true;
                        };
                        match codec::stream_closed(close.id, &generation.tool_runtime).await {
                            Ok(Some(completion)) => generation.results.send(completion),
                            Ok(None) => {}
                            Err(error) => generation.results.send_error(error),
                        }
                    }
                    Some(Message::Throw(throw)) => {
                        if self
                            .context_sync
                            .handle_throw(
                                throw.id,
                                format!("Cursor request context failed: {}", throw.error),
                            )
                            .await
                        {
                            return true;
                        }
                        let Some(generation) = self.current.as_ref() else {
                            return true;
                        };
                        if generation.tool_runtime.is_interrupted(throw.id).await {
                            generation.tool_runtime.discard_exec(throw.id).await;
                            return true;
                        }
                        match generation.tool_runtime.take_exec(throw.id).await {
                            Some(pending) => generation.results.send(compat::failure_with_message(
                                &pending.call,
                                format!("Exec {} failed: {}", pending.call.call_id, throw.error),
                            )),
                            None => tracing::warn!(
                                id = throw.id,
                                "ignoring failure for unknown tool execution"
                            ),
                        }
                    }
                    Some(Message::Heartbeat(_)) | None => {}
                }
            }
            Some(pb::agent_client_message::Message::InteractionResponse(message)) => {
                let Some(generation) = self.current.as_ref() else {
                    return true;
                };
                match generation.tools.interaction_response(&message).await {
                    Ok(ClientToolEvent::Completed(completion)) => {
                        generation.results.send(*completion)
                    }
                    Ok(ClientToolEvent::Pending) => {}
                    Err(error) => generation.results.send_error(error),
                }
            }
            Some(pb::agent_client_message::Message::KvClientMessage(message)) => {
                let _ = self.blob_sync.handle_client(message).await;
            }
            // TODO: ConversationAction has two different delivery paths that
            // must not be conflated:
            //
            // 1. AgentRunRequest.action starts/resumes a Run. compile::prepare
            //    currently consumes UserMessageAction,
            //    BackgroundTaskCompletionAction, SummarizeAction and
            //    ExecutePlanAction. ResumeAction only works indirectly through
            //    the absence of a new runtime event and still needs an explicit
            //    implementation that consumes ResumeAction.request_context.
            // 2. AgentClientMessage::ConversationAction arrives while a Bidi Run
            //    is already active and needs a runtime dispatcher here. Supporting
            //    an Action in compile::prepare does not mean this path supports it.
            //
            // Cursor 3.16 sends a queued follow-up as InjectContextAction.
            // It targets expected_run_id and asks the active Run to yield to the
            // queued message. The session owns this path because interruption must
            // abort active execs and publish a recoverable checkpoint before the
            // old Run ends. It must not be reduced to handle.cancel() here.
            //
            // The remaining unimplemented Action variants are
            // ShellCommandAction, StartPlanAction,
            // AsyncAskQuestionCompletionAction, BackgroundShellAction,
            // BackgroundSubagentAction,
            // SubscriptionNotificationAction.
            // Variants whose wire behavior is not captured yet need evidence
            // before assigning semantics. Every unsupported runtime Action must
            // return an explicit Protocol Error rather than falling through silently.
            Some(pb::agent_client_message::Message::ConversationAction(conversation_action)) => {
                self.handle_conversation_action(conversation_action).await;
            }
            _ => {}
        }
        true
    }

    async fn handle_conversation_action(&mut self, conversation_action: pb::ConversationAction) {
        match conversation_action.action.clone() {
            Some(pb::conversation_action::Action::UserMessageAction(action)) => {
                let delivered_to_active_run = self.current.as_ref().is_some_and(|generation| {
                    generation
                        .run
                        .lock()
                        .as_ref()
                        .is_some_and(|run| run.phase() == RunPhase::Running)
                        && generation
                            .runtime_actions
                            .send(compile::RuntimeAction::UserMessage(action.clone()))
                            .is_ok()
                });
                if delivered_to_active_run {
                    return;
                }
                let Some(previous) = self.current.as_ref() else {
                    return;
                };
                let mut request = previous.request.clone();
                request.action = Some(conversation_action);
                request.conversation_state = None;
                request.pre_fetched_blobs.clear();
                let goal = previous.goal.clone();
                self.waiting_for_action = false;
                self.start_generation(request, Some(goal)).await;
            }
            Some(pb::conversation_action::Action::CancelAction(_)) => {
                if let Some(generation) = self.current.as_ref() {
                    if let Some(run) = generation.run.lock().clone() {
                        run.cancel();
                    }
                    for id in generation.tool_runtime.drain_running().await {
                        let _ = self.handle.emit(&codec::abort(id));
                    }
                }
            }
            Some(pb::conversation_action::Action::InjectContextAction(action)) => {
                let Some(generation) = self.current.as_ref() else {
                    return;
                };
                if generation
                    .runtime_actions
                    .send(compile::RuntimeAction::Inject(action))
                    .is_err()
                {
                    generation.results.send_error(crate::Error::Protocol(
                        "InjectContextAction arrived without an active Run".into(),
                    ));
                }
            }
            Some(pb::conversation_action::Action::CancelSubagentAction(action)) => {
                if let Some(generation) = self.current.as_ref() {
                    if let Some(id) = generation
                        .tool_runtime
                        .running_task_exec_id(&action.subagent_id)
                        .await
                    {
                        let _ = self.handle.emit(&codec::abort(id));
                    }
                }
            }
            Some(pb::conversation_action::Action::GoalContinuationAction(_)) => {
                let Some(previous) = self.current.as_ref() else {
                    return;
                };
                // Cursor schedules a continuation once it observes
                // the turn end, but the Run loop already continues
                // an active goal. Restarting here would abort the
                // live turn and count the same continuation twice.
                let continuing = previous
                    .goal
                    .snapshot()
                    .is_some_and(|goal| goal.status == STATUS_ACTIVE)
                    && previous
                        .run
                        .lock()
                        .as_ref()
                        .is_some_and(|run| run.phase() == RunPhase::Running);
                if continuing {
                    return;
                }
                let goal = previous.goal.clone();
                self.waiting_for_action = false;
                self.start_goal_continuation(conversation_action, goal)
                    .await;
            }
            Some(action) => {
                tracing::warn!(
                    request_id = self.handle.request_id(),
                    action = runtime_action_name(&action),
                    "ignoring unsupported runtime ConversationAction"
                );
            }
            None => {
                if let Some(generation) = self.current.as_ref() {
                    generation.results.send_error(crate::Error::Protocol(
                        "runtime ConversationAction has no action".into(),
                    ));
                }
            }
        }
    }

    fn finish_pending(&mut self) {
        let Some((generation, finish)) = self.pending_finish.take() else {
            return;
        };
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.id == generation)
        {
            finish_transport(&self.handle, finish);
        }
    }
}

fn finish_transport(handle: &TransportHandle, finish: TransportFinish) {
    match finish {
        TransportFinish::Success => super::finish_success(handle),
        TransportFinish::Failed(error) => {
            let _ = super::finish_failed(handle, &error);
        }
        TransportFinish::Cancelled => {
            let _ = super::finish_cancelled(handle);
        }
    }
}

fn runtime_action_name(action: &pb::conversation_action::Action) -> &'static str {
    use pb::conversation_action::Action;

    match action {
        Action::UserMessageAction(_) => "UserMessageAction",
        Action::ResumeAction(_) => "ResumeAction",
        Action::CancelAction(_) => "CancelAction",
        Action::SummarizeAction(_) => "SummarizeAction",
        Action::ShellCommandAction(_) => "ShellCommandAction",
        Action::StartPlanAction(_) => "StartPlanAction",
        Action::ExecutePlanAction(_) => "ExecutePlanAction",
        Action::AsyncAskQuestionCompletionAction(_) => "AsyncAskQuestionCompletionAction",
        Action::CancelSubagentAction(_) => "CancelSubagentAction",
        Action::BackgroundTaskCompletionAction(_) => "BackgroundTaskCompletionAction",
        Action::BackgroundShellAction(_) => "BackgroundShellAction",
        Action::BackgroundSubagentAction(_) => "BackgroundSubagentAction",
        Action::SubscriptionNotificationAction(_) => "SubscriptionNotificationAction",
        Action::GoalContinuationAction(_) => "GoalContinuationAction",
        Action::InjectContextAction(_) => "InjectContextAction",
    }
}
