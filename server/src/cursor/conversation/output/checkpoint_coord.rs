//! Coordinates CheckpointWorker jobs, commit barriers, and terminal publishing.

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        checkpoint::{
            worker::{CheckpointJob, CheckpointKind, CheckpointWorker},
            CheckpointBuilder,
        },
        protocol::{events, proto::agent::v1 as pb},
        tools::runtime::CursorToolRuntime,
        transport::TransportHandle,
    },
    run::{CommitCause, MessagesCommitted},
    store::Store,
    Error, Result,
};

use super::super::RunFinish;
use super::state::OutputState;

pub(super) enum CommitDisposition {
    Continue,
    Cancelled,
}

pub(super) struct CheckpointCoordinator {
    worker: CheckpointWorker,
    worker_open: bool,
    checkpoint: CheckpointBuilder,
    handle: TransportHandle,
    superseded: CancellationToken,
}

impl CheckpointCoordinator {
    pub(super) fn spawn(
        store: Store,
        checkpoint: CheckpointBuilder,
        handle: TransportHandle,
        mode: i32,
        superseded: CancellationToken,
    ) -> Self {
        let worker = CheckpointWorker::spawn(store, checkpoint.clone(), handle.clone(), mode);
        Self {
            worker,
            worker_open: true,
            checkpoint,
            handle,
            superseded,
        }
    }

    pub(super) fn is_worker_open(&self) -> bool {
        self.worker_open
    }

    pub(super) async fn recv_failure(&mut self) -> Option<Error> {
        match self.worker.failures.recv().await {
            Some(error) => Some(error),
            None => {
                self.worker_open = false;
                None
            }
        }
    }

    pub(super) fn abort(&self) {
        self.worker.abort();
    }

    async fn send_job(&self, job: CheckpointJob) -> Result<()> {
        self.worker
            .jobs
            .send(job)
            .await
            .map_err(|_| Error::Protocol("checkpoint worker closed".into()))
    }

    async fn wait_worker<T>(&self, receiver: oneshot::Receiver<T>) -> Result<Option<T>> {
        tokio::select! {
            biased;
            _ = self.superseded.cancelled() => Ok(None),
            result = receiver => result
                .map(Some)
                .map_err(|_| Error::Protocol("checkpoint worker stopped".into())),
        }
    }

    pub(super) async fn coordinate_commit(
        &self,
        committed: MessagesCommitted,
        tool_round_settled: bool,
        state: &mut OutputState,
        tool_runtime: &CursorToolRuntime,
    ) -> Result<CommitDisposition> {
        let final_turn = committed.cause == CommitCause::FinalTurn;
        if let CommitCause::Compaction { summary } = &committed.cause {
            if !committed.barrier.is_required() {
                return Err(Error::Protocol(
                    "compaction state has no completion barrier".into(),
                ));
            }
            let (sender, receiver) = oneshot::channel();
            self.send_job(CheckpointJob {
                kind: CheckpointKind::Compaction {
                    checkpoint_id: committed.checkpoint_id,
                    summary: summary.clone(),
                    result: sender,
                },
                presentation: state.presentation.take(),
                context_tokens: None,
                ready: None,
            })
            .await?;
            let Some(result) = self.wait_worker(receiver).await? else {
                self.worker.abort();
                return Ok(CommitDisposition::Cancelled);
            };
            match result {
                Ok(checkpoint) => {
                    state.context_tokens = checkpoint_context_tokens(&checkpoint);
                    state.compaction_checkpoint = Some(checkpoint);
                    committed.barrier.complete(Ok(()));
                }
                Err(error) => {
                    committed.barrier.complete(Err(error.to_string()));
                    return Err(error);
                }
            }
            return Ok(CommitDisposition::Continue);
        }
        if final_turn {
            if !committed.barrier.is_required() {
                return Err(Error::Protocol(
                    "final state has no completion barrier".into(),
                ));
            }
            let (sender, receiver) = oneshot::channel();
            self.send_job(CheckpointJob {
                kind: CheckpointKind::Final {
                    checkpoint_id: committed.checkpoint_id,
                    result: sender,
                },
                presentation: state.presentation.take(),
                context_tokens: state.context_tokens,
                ready: None,
            })
            .await?;
            let Some(result) = self.wait_worker(receiver).await? else {
                self.worker.abort();
                return Ok(CommitDisposition::Cancelled);
            };
            match result {
                Ok(checkpoints) => {
                    state.final_checkpoint = Some(checkpoints);
                    committed.barrier.complete(Ok(()));
                }
                Err(error) => {
                    committed.barrier.complete(Err(error.to_string()));
                    return Err(error);
                }
            }
        } else if let CommitCause::ToolRoundStarted(round_id) = &committed.cause {
            self.send_job(CheckpointJob {
                kind: CheckpointKind::ToolStarted {
                    round_id: round_id.clone(),
                    stable_checkpoint_id: committed.checkpoint_id,
                },
                presentation: state.presentation.take(),
                context_tokens: state.context_tokens,
                ready: None,
            })
            .await?;
        } else if tool_round_settled {
            if !committed.barrier.is_required() {
                return Err(Error::Protocol(
                    "settled tool round has no completion barrier".into(),
                ));
            }
            let (ready, published) = oneshot::channel();
            self.send_job(CheckpointJob {
                kind: CheckpointKind::ToolSettled(committed.checkpoint_id),
                presentation: state.presentation.take(),
                context_tokens: state.context_tokens,
                ready: Some(ready),
            })
            .await?;
            let Some(result) = self.wait_worker(published).await? else {
                self.worker.abort();
                return Ok(CommitDisposition::Cancelled);
            };
            let result = result.map_err(Error::Protocol);
            match result {
                Ok(()) => committed.barrier.complete(Ok(())),
                Err(error) => {
                    committed.barrier.complete(Err(error.to_string()));
                    return Err(error);
                }
            }
            state.settle_active_round();
            tool_runtime.clear_completed().await;
        } else if !matches!(&committed.cause, CommitCause::ToolResult { .. })
            && state.active_round.is_some()
        {
            let round_id = state
                .active_round
                .clone()
                .ok_or_else(|| Error::Protocol("active tool round disappeared".into()))?;
            self.send_job(CheckpointJob {
                kind: CheckpointKind::ToolStarted {
                    round_id,
                    stable_checkpoint_id: committed.checkpoint_id,
                },
                presentation: state.presentation.take(),
                context_tokens: state.context_tokens,
                ready: None,
            })
            .await?;
        } else if !matches!(&committed.cause, CommitCause::ToolResult { .. }) {
            let requires_ready = committed.barrier.is_required();
            let (ready, published) = oneshot::channel();
            self.send_job(CheckpointJob {
                kind: CheckpointKind::Settled(committed.checkpoint_id),
                presentation: state.presentation.take(),
                context_tokens: state.context_tokens,
                ready: requires_ready.then_some(ready),
            })
            .await?;
            if requires_ready {
                let Some(result) = self.wait_worker(published).await? else {
                    self.worker.abort();
                    return Ok(CommitDisposition::Cancelled);
                };
                let result = result.map_err(Error::Protocol);
                match result {
                    Ok(()) => committed.barrier.complete(Ok(())),
                    Err(error) => {
                        committed.barrier.complete(Err(error.to_string()));
                        return Err(error);
                    }
                }
            }
        }
        Ok(CommitDisposition::Continue)
    }

    pub(super) async fn publish_completed(
        &self,
        state: &mut OutputState,
        compacting: bool,
    ) -> Result<RunFinish> {
        if compacting {
            let checkpoint = state
                .compaction_checkpoint
                .take()
                .ok_or_else(|| Error::Protocol("Completed compaction without checkpoint".into()))?;
            self.handle.emit(&events::summary_completed())?;
            self.handle.emit(&events::turn_ended(state.turn_usage))?;
            for _ in 0..3 {
                self.checkpoint.publish(&self.handle, &checkpoint).await?;
            }
            return Ok(RunFinish::TurnCompleted);
        }
        let checkpoints = state
            .final_checkpoint
            .take()
            .ok_or_else(|| Error::Protocol("Completed without final state".into()))?;
        self.handle.emit(&events::turn_ended(state.turn_usage))?;
        self.checkpoint
            .publish(&self.handle, &checkpoints.staged)
            .await?;
        self.checkpoint
            .publish(&self.handle, &checkpoints.settled)
            .await?;
        self.handle.emit(&pb::AgentServerMessage {
            ttft_breakdown: None,
            message: Some(
                pb::agent_server_message::Message::ConversationCheckpointUpdate(
                    checkpoints.settled,
                ),
            ),
        })?;
        Ok(RunFinish::TurnCompleted)
    }
}

pub(super) fn checkpoint_context_tokens(
    checkpoint: &pb::ConversationStateStructure,
) -> Option<u64> {
    checkpoint
        .token_details
        .as_ref()
        .map(|details| u64::from(details.used_tokens))
}
