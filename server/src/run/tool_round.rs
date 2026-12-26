//! Executes one logical round of Tool calls and results.
use std::collections::HashSet;

use tokio_util::sync::CancellationToken;

use crate::{
    model::{CheckpointId, PreparedRun, ToolCall, ToolResult, ToolRoundAssistant, ToolRoundId},
    store::Store,
};

use super::{commit, CommitCause, MessageBatch, RunCommand, RunEvent, RunOutcome, RunPort};

pub(super) struct ToolRound {
    pub id: ToolRoundId,
    pub assistant: ToolRoundAssistant,
    pub calls: Vec<ToolCall>,
    pub recovered_started_at_ms: Option<u64>,
}

pub(super) async fn execute(
    store: &Store,
    prepared: &PreparedRun,
    client: &mut RunPort,
    cancellation: &CancellationToken,
    mut checkpoint: CheckpointId,
    round: ToolRound,
    insertions: Vec<MessageBatch>,
) -> std::result::Result<CheckpointId, RunOutcome> {
    let ToolRound {
        id: round_id,
        assistant,
        calls,
        recovered_started_at_ms,
    } = round;
    if cancellation.is_cancelled() {
        return Err(RunOutcome::Cancelled);
    }
    store
        .create_tool_round(
            &round_id,
            &prepared.run_id,
            checkpoint,
            &assistant,
            &calls,
            recovered_started_at_ms,
        )
        .await
        .map_err(failed)?;
    tracing::info!(
        round_id = %round_id,
        checkpoint_id = checkpoint.0,
        calls = calls.len(),
        "tool round started"
    );
    commit::emit_committed(
        client,
        cancellation,
        checkpoint,
        0,
        CommitCause::ToolRoundStarted(round_id.clone()),
        false,
    )
    .await?;
    commit::emit(
        client,
        RunEvent::ExecuteToolRound {
            round_id: round_id.clone(),
            calls: calls.clone(),
        },
    )
    .await?;

    let mut remaining = calls.len();
    let mut completed_call_ids = HashSet::new();
    let mut pending_insertions = insertions;
    while remaining > 0 {
        let command = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(RunOutcome::Cancelled),
            command = client.commands.recv() => command,
        };
        match command {
            Some(RunCommand::ToolResult(result)) => {
                if cancellation.is_cancelled() {
                    return Err(RunOutcome::Cancelled);
                }
                let call_id = result.call_id.clone();
                if completed_call_ids.contains(&call_id) {
                    continue;
                }
                let committed = store
                    .commit_tool_result(
                        &prepared.conversation_id,
                        &prepared.run_id,
                        &round_id,
                        &result,
                    )
                    .await
                    .map_err(failed)?;
                checkpoint = committed.checkpoint_id;
                completed_call_ids.insert(call_id.clone());
                tracing::info!(
                    round_id = %round_id,
                    call_id,
                    checkpoint_id = checkpoint.0,
                    tool_round_version = committed.tool_round_version,
                    completion_seq = committed.completion_seq,
                    settled = committed.settled,
                    "tool result committed"
                );
                remaining -= 1;
                commit::emit_committed(
                    client,
                    cancellation,
                    checkpoint,
                    committed.tool_round_version,
                    CommitCause::ToolResult {
                        call_id,
                        interrupted: false,
                    },
                    committed.settled,
                )
                .await?;
            }
            Some(RunCommand::BreakMessages(messages)) => {
                for call in calls
                    .iter()
                    .filter(|call| !completed_call_ids.contains(&call.call_id))
                {
                    if cancellation.is_cancelled() {
                        return Err(RunOutcome::Cancelled);
                    }
                    let result = ToolResult {
                        call_id: call.call_id.clone(),
                        content: "Tool execution was interrupted by a newer user message.".into(),
                        is_error: true,
                        image: None,
                    };
                    let committed = store
                        .commit_tool_result(
                            &prepared.conversation_id,
                            &prepared.run_id,
                            &round_id,
                            &result,
                        )
                        .await
                        .map_err(failed)?;
                    checkpoint = committed.checkpoint_id;
                    commit::emit_committed(
                        client,
                        cancellation,
                        checkpoint,
                        committed.tool_round_version,
                        CommitCause::ToolResult {
                            call_id: call.call_id.clone(),
                            interrupted: true,
                        },
                        committed.settled,
                    )
                    .await?;
                }
                checkpoint = super::messages::append_batches(
                    store,
                    prepared,
                    client,
                    cancellation,
                    checkpoint,
                    pending_insertions,
                )
                .await?
                .0;
                checkpoint = super::messages::append_batches(
                    store,
                    prepared,
                    client,
                    cancellation,
                    checkpoint,
                    vec![messages],
                )
                .await?
                .0;
                return Ok(checkpoint);
            }
            Some(RunCommand::InsertMessages(insertion)) => pending_insertions.push(insertion),
            Some(RunCommand::Cancel) => return Err(RunOutcome::Cancelled),
            None => return Err(commit::client_failure()),
        }
    }
    checkpoint = super::messages::append_batches(
        store,
        prepared,
        client,
        cancellation,
        checkpoint,
        pending_insertions,
    )
    .await?
    .0;
    Ok(checkpoint)
}

fn failed(error: crate::Error) -> RunOutcome {
    RunOutcome::Failed(error.into())
}
