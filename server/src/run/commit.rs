//! Centralizes RunEvent emission and checkpoint commit barrier synchronization.

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::model::CheckpointId;

use super::{
    CommitBarrier, CommitCause, MessagesCommitted, RunEvent, RunFailure, RunOutcome, RunPort,
};

pub(super) async fn emit(client: &RunPort, event: RunEvent) -> std::result::Result<(), RunOutcome> {
    client
        .events
        .send(event)
        .await
        .map_err(|_| client_failure())
}

pub(super) async fn commit_with_barrier(
    client: &RunPort,
    cancellation: &CancellationToken,
    checkpoint_id: CheckpointId,
    cause: CommitCause,
) -> std::result::Result<(), RunOutcome> {
    emit_committed(client, cancellation, checkpoint_id, 0, cause, true).await
}

pub(super) async fn emit_committed(
    client: &RunPort,
    cancellation: &CancellationToken,
    checkpoint_id: CheckpointId,
    tool_round_version: u64,
    cause: CommitCause,
    wait_barrier: bool,
) -> std::result::Result<(), RunOutcome> {
    let (barrier, ready) = if wait_barrier {
        let (barrier, ready) = CommitBarrier::before_continue();
        (barrier, Some(ready))
    } else {
        (CommitBarrier::None, None)
    };
    emit(
        client,
        RunEvent::MessagesCommitted(MessagesCommitted {
            checkpoint_id,
            tool_round_version,
            cause,
            barrier,
        }),
    )
    .await?;
    if let Some(ready) = ready {
        wait_for_state_ready(ready, cancellation).await?;
    }
    Ok(())
}

async fn wait_for_state_ready(
    ready: oneshot::Receiver<std::result::Result<(), String>>,
    cancellation: &CancellationToken,
) -> std::result::Result<(), RunOutcome> {
    let result = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(RunOutcome::Cancelled),
        result = ready => result,
    };
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(RunOutcome::Failed(RunFailure::Client(error))),
        Err(_) if cancellation.is_cancelled() => Err(RunOutcome::Cancelled),
        Err(_) => Err(client_failure()),
    }
}

pub(super) fn client_failure() -> RunOutcome {
    RunOutcome::Failed(RunFailure::Client("client event channel closed".into()))
}

pub(super) fn failure_message(failure: &RunFailure) -> String {
    match failure {
        RunFailure::Protocol(message)
        | RunFailure::Provider { message, .. }
        | RunFailure::Store(message)
        | RunFailure::Client(message) => message.clone(),
    }
}
