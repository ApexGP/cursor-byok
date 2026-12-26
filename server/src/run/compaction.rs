//! Decides when to compact provider-visible context and builds a stable fallback summary.

use std::collections::HashSet;

use tokio_util::sync::CancellationToken;

use crate::{
    model::{
        estimate_context_tokens, estimate_projected_messages_tokens, project_messages,
        CanonicalMessage, CheckpointId, ContentPart, MessageContent, ModelInvocation, ModelRequest,
        Origin, PreparedRun, ProjectedContent, ProjectedMessage, PromptSpec, Role, Usage,
    },
    provider::Provider,
    store::{ContextUsageAnchor, Store},
};

use super::{
    commit, consume_model_cycle, messages, CommitCause, MessageBatch, ModelCycleResult, RunCommand,
    RunEvent, RunFailure, RunOutcome, RunPort,
};

const FALLBACK_CHARS: usize = 12_000;

/// Fraction of the context window kept free, as a divisor: 10 = 10%.
///
/// The estimate runs behind the provider: the anchor is what the provider
/// charged for the *previous* call, and the next request re-sends request
/// context and carries provider-side overhead the message-tail estimate does
/// not model. A real conversation measured 948K estimated against 1,017,628
/// actual, a 7% shortfall that landed it over a 1M window while the check said
/// there was room. A proportional reserve absorbs that drift and scales with
/// the model: a 200K window keeps 20K free and a 1M window keeps 100K.
const CONTEXT_RESERVE_DIVISOR: u64 = 10;
const OUTPUT_TOKENS: u64 = 4_096;
pub(super) const INSTRUCTIONS: &str = "Summarize the conversation for the next model turn. Preserve goals, constraints, decisions, files, commands, errors, results, and unfinished work. Do not call tools. Return only the concise durable summary.";

/// Usable prompt budget: the window minus the proportional reserve.
fn context_budget(context_window: u64) -> u64 {
    context_window.saturating_sub(context_window / CONTEXT_RESERVE_DIVISOR)
}

fn input_budget(prepared: &PreparedRun) -> Option<u64> {
    prepared.model.context_window_tokens.map(context_budget)
}

/// Whether a provider failure means the prompt did not fit.
///
/// Providers report this as a plain 400 with prose, so there is nothing
/// structured to match on. Anthropic says "prompt is too long"; OpenAI-style
/// gateways use `context_length_exceeded` or "maximum context length".
pub(super) fn is_context_overflow(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    lowered.contains("prompt is too long")
        || lowered.contains("context window exceeded")
        || lowered.contains("model_context_window_exceeded")
        || lowered.contains("context_length_exceeded")
        || (lowered.contains("maximum context length") && lowered.contains("token"))
}

/// Builds the history for a compaction call.
///
/// Two properties matter, and replaying the raw history guarantees neither:
///
/// 1. The history must end with a user message. Otherwise providers read the
///    request as an assistant prefill and refuse it outright: Anthropic answers
///    "This model does not support assistant message prefill. The conversation
///    must end with a user message."
/// 2. The history must fit the context window. Compaction runs precisely
///    because the conversation is too large, so replaying all of it asks the
///    summarizer to accept a prompt that is already over the limit and the
///    call fails with "prompt is too long".
///
/// Either failure falls back to the truncated summary, which is usually still
/// too large, so the conversation stays over its window and cannot recover.
///
/// Trimming keeps the most recent turns and only ever cuts at a user-message
/// boundary, so an assistant tool call is never separated from its results.
fn compaction_history(
    history: Vec<ProjectedMessage>,
    context_window: Option<u64>,
) -> Vec<ProjectedMessage> {
    super::history::user_terminated(
        trim_to_context(history, context_window),
        "compaction:instruction",
        INSTRUCTIONS,
    )
}

fn trim_to_context(
    mut history: Vec<ProjectedMessage>,
    context_window: Option<u64>,
) -> Vec<ProjectedMessage> {
    let Some(budget) = context_window
        .filter(|window| *window > 0)
        .map(context_budget)
        .map(|budget| budget.saturating_sub(OUTPUT_TOKENS))
        .filter(|budget| *budget > 0)
    else {
        return history;
    };
    if estimate_projected_messages_tokens(&history) <= budget {
        return history;
    }
    // Walk back from the newest turn, keeping whole user-delimited turns.
    let mut kept = 0;
    let mut newest_turn = None;
    for (index, message) in history.iter().enumerate().rev() {
        if !is_turn_boundary(message) {
            continue;
        }
        newest_turn.get_or_insert(index);
        if estimate_projected_messages_tokens(&history[index..]) > budget {
            break;
        }
        kept = history.len() - index;
    }
    if kept == 0 {
        // Not even the newest turn fits. Keep it anyway rather than sending an
        // empty history: an empty summarize call returns a summary of nothing
        // that would then replace the whole conversation.
        let start = newest_turn.unwrap_or(0);
        return history.split_off(start);
    }
    history.split_off(history.len() - kept)
}

fn is_turn_boundary(message: &ProjectedMessage) -> bool {
    message.role == Role::User && matches!(message.content, ProjectedContent::Parts(_))
}

fn estimated_tokens(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
    anchor: Option<ContextUsageAnchor>,
) -> u64 {
    anchor
        .filter(|anchor| anchor.message_count <= projected_messages.len())
        .map(|anchor| {
            anchor
                .context_input_tokens
                .saturating_add(estimate_projected_messages_tokens(
                    &projected_messages[anchor.message_count..],
                ))
        })
        .unwrap_or_else(|| estimate_context_tokens(&prepared.prompt, projected_messages))
}

pub(super) fn compaction_estimate(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
    anchor: Option<ContextUsageAnchor>,
) -> Option<u64> {
    let budget = input_budget(prepared)?;
    let estimated = estimated_tokens(prepared, projected_messages, anchor);
    (estimated > budget).then_some(estimated)
}

#[cfg(test)]
fn should_compact(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
    anchor: Option<ContextUsageAnchor>,
) -> bool {
    compaction_estimate(prepared, projected_messages, anchor).is_some()
}

fn validate_compacted(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
) -> std::result::Result<u64, String> {
    let estimated = estimate_context_tokens(&prepared.prompt, projected_messages);
    let Some(budget) = input_budget(prepared) else {
        return Ok(estimated);
    };
    if estimated <= budget {
        return Ok(estimated);
    }
    Err(format!(
        "context overflow after compaction: estimated input {estimated} tokens exceeds budget {budget} tokens"
    ))
}

fn partition(
    messages: &[CanonicalMessage],
    current_ids: &HashSet<&str>,
) -> (Vec<CanonicalMessage>, Option<CanonicalMessage>) {
    let latest_request_context = messages
        .iter()
        .rposition(|message| message.message_id.starts_with("request-context:"));
    let compactable = messages
        .iter()
        .enumerate()
        .filter(|(index, message)| {
            Some(*index) != latest_request_context
                && !current_ids.contains(message.message_id.as_str())
        })
        .map(|(_, message)| message.clone())
        .collect();
    let retained = latest_request_context
        .and_then(|index| messages.get(index))
        .filter(|message| !current_ids.contains(message.message_id.as_str()))
        .cloned();
    (compactable, retained)
}

fn fallback_summary(messages: &[CanonicalMessage]) -> String {
    let serialized = serde_json::to_string(messages).unwrap_or_default();
    let start = serialized
        .char_indices()
        .rev()
        .nth(FALLBACK_CHARS.saturating_sub(1))
        .map_or(0, |(index, _)| index);
    format!(
        "Durable recent conversation state:\n{}",
        &serialized[start..]
    )
}

pub(super) fn context_usage_snapshot(tokens: u64) -> Usage {
    Usage {
        input_tokens: Some(tokens),
        context_input_tokens: Some(tokens),
        output_tokens: Some(0),
        total_tokens: Some(tokens),
        cache_read_tokens: Some(0),
        cache_write_tokens: Some(0),
        reasoning_tokens: Some(0),
    }
}

fn summary_message(event_id: String, summary: &str) -> CanonicalMessage {
    CanonicalMessage {
        message_id: format!("runtime:{event_id}"),
        role: Role::User,
        origin: Origin::Runtime,
        content: MessageContent::Parts {
            parts: vec![ContentPart::Text {
                text: format!("<conversation_summary>\n{summary}\n</conversation_summary>"),
            }],
        },
        runtime_event_id: Some(event_id),
    }
}

pub(super) async fn finish_explicit_compaction(
    store: &Store,
    prepared: &PreparedRun,
    mut checkpoint: CheckpointId,
    cycle: ModelCycleResult,
    pending_insertions: Vec<MessageBatch>,
    client: &mut RunPort,
    cancellation: &CancellationToken,
) -> std::result::Result<CheckpointId, RunOutcome> {
    if !cycle.calls.is_empty() {
        return Err(RunOutcome::Failed(RunFailure::Protocol(
            "compaction model returned tool calls".into(),
        )));
    }
    let summary = cycle.text.trim().to_string();
    if summary.is_empty() {
        return Err(RunOutcome::Failed(RunFailure::Protocol(
            "compaction model returned an empty summary".into(),
        )));
    }
    let summary_entry = summary_message(format!("summary:{}", prepared.run_id), &summary);
    checkpoint = store
        .replace_checkpoint(
            &prepared.conversation_id,
            &prepared.run_id,
            checkpoint,
            &[summary_entry],
        )
        .await
        .map_err(|error| RunOutcome::Failed(error.into()))?;
    if !pending_insertions.is_empty() {
        checkpoint = messages::append_batches(
            store,
            prepared,
            client,
            cancellation,
            checkpoint,
            pending_insertions,
        )
        .await?
        .0;
    }
    client.phase.begin_finalizing();
    let closing_insertions = messages::drain_accepted(client)?;
    if !closing_insertions.is_empty() {
        checkpoint = messages::append_batches(
            store,
            prepared,
            client,
            cancellation,
            checkpoint,
            closing_insertions,
        )
        .await?
        .0;
    }
    commit::commit_with_barrier(
        client,
        cancellation,
        checkpoint,
        CommitCause::Compaction { summary },
    )
    .await?;
    Ok(checkpoint)
}

pub(super) async fn execute_auto_compaction(
    store: &Store,
    provider: &dyn Provider,
    prepared: &PreparedRun,
    checkpoint: CheckpointId,
    checkpoint_messages: &[CanonicalMessage],
    client: &mut RunPort,
    cancellation: &CancellationToken,
) -> std::result::Result<(CheckpointId, Option<Usage>), RunOutcome> {
    let current_ids = prepared
        .initial_messages
        .iter()
        .map(|message| message.message_id.as_str())
        .collect::<HashSet<_>>();
    let (compactable, retained_request_context) = partition(checkpoint_messages, &current_ids);
    if compactable.is_empty() {
        let projected = project_messages(checkpoint_messages)
            .map_err(|error| RunOutcome::Failed(error.into()))?;
        let message = validate_compacted(prepared, &projected)
            .err()
            .unwrap_or_else(|| {
                "context overflow after compaction: no conversation history can be compacted".into()
            });
        return Err(RunOutcome::Failed(RunFailure::Protocol(message)));
    }

    commit::emit(client, RunEvent::AutoCompactionStarted).await?;
    let provider_call_index = store
        .begin_provider_call(&prepared.run_id)
        .await
        .map_err(|error| RunOutcome::Failed(error.into()))?;
    let history = project_messages(&compactable)
        .map(|history| compaction_history(history, prepared.model.context_window_tokens))
        .map_err(|error| RunOutcome::Failed(error.into()))?;
    let mut model = prepared.model.clone();
    model.max_output_tokens = Some(OUTPUT_TOKENS);
    model.reasoning.enabled = false;
    model.reasoning.effort = None;
    let invocation = ModelInvocation {
        call_id: format!("{}:{provider_call_index}", prepared.run_id),
        run_id: prepared.run_id.to_string(),
        conversation_id: prepared.conversation_id.to_string(),
        provider_call_index,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: INSTRUCTIONS.into(),
                tools: Vec::new(),
            },
            model,
            history,
        },
    };
    let cycle_cancellation = cancellation.child_token();
    let mut pending_insertions = Vec::new();
    let mut break_messages = None;
    let cycle = {
        let cycle = consume_model_cycle(
            provider.stream(invocation, cycle_cancellation.clone()),
            None,
            &cycle_cancellation,
        );
        tokio::pin!(cycle);
        loop {
            tokio::select! {
                biased;
                command = client.commands.recv() => match command {
                    Some(RunCommand::InsertMessages(insertion)) => {
                        pending_insertions.push(insertion);
                    }
                    Some(RunCommand::BreakMessages(batch)) => {
                        cycle_cancellation.cancel();
                        break_messages = Some(batch);
                        break cycle.await;
                    }
                    Some(RunCommand::Cancel) => {
                        cycle_cancellation.cancel();
                        let _ = cycle.await;
                        return Err(RunOutcome::Cancelled);
                    }
                    Some(RunCommand::ToolResult(_)) => {
                        cycle_cancellation.cancel();
                        let _ = cycle.await;
                        return Err(RunOutcome::Failed(RunFailure::Protocol(
                            "received a tool result while automatic compaction was running".into(),
                        )));
                    }
                    None => {
                        cycle_cancellation.cancel();
                        let _ = cycle.await;
                        return Err(commit::client_failure());
                    }
                },
                result = &mut cycle => break result,
            }
        }
    };
    if cancellation.is_cancelled() {
        return Err(RunOutcome::Cancelled);
    }
    let (summary, compaction_usage) = match (break_messages.is_some(), cycle) {
        (true, Ok(cycle)) => (fallback_summary(&compactable), cycle.usage),
        (true, Err(failure)) => (fallback_summary(&compactable), failure.usage),
        (false, Ok(cycle)) if cycle.calls.is_empty() && !cycle.text.trim().is_empty() => {
            (cycle.text.trim().to_string(), cycle.usage)
        }
        (false, Ok(cycle)) => {
            tracing::warn!("automatic compaction returned no usable summary; using fallback");
            (fallback_summary(&compactable), cycle.usage)
        }
        (false, Err(failure)) => {
            tracing::warn!(
                error = ?failure.failure,
                "automatic compaction model failed; using fallback"
            );
            (fallback_summary(&compactable), failure.usage)
        }
    };
    let summary_entry = summary_message(
        format!("summary:auto:{}:{provider_call_index}", prepared.run_id),
        &summary,
    );
    let mut replacement = retained_request_context.into_iter().collect::<Vec<_>>();
    replacement.push(summary_entry);
    replacement.extend(prepared.initial_messages.iter().cloned());
    let projected_replacement =
        project_messages(&replacement).map_err(|error| RunOutcome::Failed(error.into()))?;
    validate_compacted(prepared, &projected_replacement)
        .map_err(|message| RunOutcome::Failed(RunFailure::Protocol(message)))?;
    let mut checkpoint = store
        .replace_checkpoint(
            &prepared.conversation_id,
            &prepared.run_id,
            checkpoint,
            &replacement,
        )
        .await
        .map_err(|error| RunOutcome::Failed(error.into()))?;
    commit::commit_with_barrier(
        client,
        cancellation,
        checkpoint,
        CommitCause::Compaction { summary },
    )
    .await?;
    commit::emit(client, RunEvent::AutoCompactionCompleted).await?;
    commit::emit(client, RunEvent::UsageSnapshot(context_usage_snapshot(0))).await?;
    checkpoint = messages::append_batches(
        store,
        prepared,
        client,
        cancellation,
        checkpoint,
        pending_insertions,
    )
    .await?
    .0;
    if let Some(batch) = break_messages {
        checkpoint = messages::append_batches(
            store,
            prepared,
            client,
            cancellation,
            checkpoint,
            vec![batch],
        )
        .await?
        .0;
    }
    Ok((checkpoint, compaction_usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ConversationId, ModelSpec, RunAction, RunId, RunKind};

    fn prepared(context_window_tokens: u64) -> PreparedRun {
        let mut model = ModelSpec::new("model");
        model.context_window_tokens = Some(context_window_tokens);
        PreparedRun {
            run_id: RunId::new("run"),
            cursor_request_id: None,
            conversation_id: ConversationId::new("conversation"),
            kind: RunKind::Root,
            model,
            prompt: PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            initial_messages: Vec::new(),
            action: RunAction::Start,
            base_checkpoint_id: CheckpointId(1),
        }
    }

    #[test]
    fn automatic_compaction_uses_proportional_reserve_for_every_action() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let estimated = estimate_context_tokens(&prepared(1).prompt, &projected);
        // Smallest multiple-of-ten window whose 90% budget covers the estimate.
        let window = estimated.div_ceil(9) * 10;
        let mut prepared = prepared(window);
        assert!(context_budget(window) >= estimated);
        assert!(context_budget(window - 10) < estimated);

        assert!(!should_compact(&prepared, &projected, None));
        prepared.model.context_window_tokens = Some(window - 10);
        assert!(should_compact(&prepared, &projected, None));

        prepared.action = RunAction::Resume {
            pending_tool_round: None,
        };
        assert!(should_compact(&prepared, &projected, None));
    }

    #[test]
    fn the_reserve_leaves_room_for_the_estimate_to_run_behind() {
        // Reproduces a conversation that wedged itself against a 1M window.
        // The anchor said 947,797 tokens, so a fixed 10K reserve found room
        // and let the request through. Anthropic counted 1,017,628 and
        // refused it, and every retry repeated the same arithmetic.
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "hello",
        )];
        let projected = project_messages(&messages).unwrap();
        let anchor = ContextUsageAnchor {
            context_input_tokens: 947_797,
            message_count: 1,
        };
        assert!(should_compact(
            &prepared(1_000_000),
            &projected,
            Some(anchor)
        ));
    }

    #[test]
    fn the_reserve_scales_with_the_window() {
        assert_eq!(context_budget(200_000), 180_000);
        assert_eq!(context_budget(1_000_000), 900_000);
        assert_eq!(context_budget(0), 0);
        assert_eq!(context_budget(1), 1);
    }

    #[test]
    fn provider_refusals_that_mean_the_prompt_did_not_fit_are_recognized() {
        assert!(is_context_overflow(
            "provider error: Anthropic 400 Bad Request: {\"type\":\"error\",\"error\":\
             {\"type\":\"invalid_request_error\",\"message\":\"prompt is too long: \
             1017628 tokens > 1000000 maximum\"}}"
        ));
        assert!(is_context_overflow("model_context_window_exceeded"));
        assert!(is_context_overflow("context_length_exceeded"));
        assert!(is_context_overflow(
            "This model's maximum context length is 128000 tokens"
        ));

        // Unrelated failures must not trigger a compaction, which would
        // destroy history to fix something compaction cannot fix.
        assert!(!is_context_overflow("401 Unauthorized: invalid api key"));
        assert!(!is_context_overflow("429 Too Many Requests"));
        assert!(!is_context_overflow(
            "This model does not support assistant message prefill"
        ));
    }

    fn user(id: &str, text: &str) -> ProjectedMessage {
        ProjectedMessage {
            message_id: id.into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: text.into() }]),
        }
    }

    fn assistant(id: &str, text: &str) -> ProjectedMessage {
        ProjectedMessage {
            message_id: id.into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: text.into(),
                thinking: String::new(),
                replay_state: None,
                calls: Vec::new(),
            },
        }
    }

    #[test]
    fn compaction_history_always_ends_with_a_user_message() {
        // Providers reject an assistant-terminated history as a prefill, which
        // made every automatic compaction fall back to the truncated summary.
        let history = vec![user("u1", "question"), assistant("a1", "answer")];
        let prepared = compaction_history(history, Some(200_000));
        assert_eq!(prepared.last().unwrap().role, Role::User);
        assert_eq!(
            prepared.last().unwrap().message_id,
            "compaction:instruction"
        );

        // An already user-terminated history is left alone.
        let history = vec![assistant("a1", "answer"), user("u2", "next")];
        let prepared = compaction_history(history.clone(), Some(200_000));
        assert_eq!(prepared, history);
    }

    #[test]
    fn compaction_history_is_trimmed_to_fit_the_context_window() {
        // Compaction runs because the conversation is too large, so the
        // summarize call must not replay a prompt that is over the window.
        let big = "x".repeat(400_000);
        let history = vec![
            user("u1", &big),
            assistant("a1", &big),
            user("u2", &big),
            assistant("a2", "recent answer"),
        ];
        let window = 200_000;
        let prepared = compaction_history(history, Some(window));

        let budget = context_budget(window) - OUTPUT_TOKENS;
        assert!(estimate_projected_messages_tokens(&prepared) <= budget);
        assert_eq!(prepared.last().unwrap().role, Role::User);
        // The newest turn survives the trim and is never split.
        assert!(prepared.iter().any(|message| message.message_id == "u2"));
        assert!(prepared.iter().any(|message| message.message_id == "a2"));
        assert!(!prepared.iter().any(|message| message.message_id == "u1"));
    }

    #[test]
    fn compaction_history_keeps_the_newest_turn_even_when_it_is_over_budget() {
        // A history whose newest turn alone exceeds the budget is still sent
        // rather than trimmed to nothing: a summary of nothing would replace
        // the whole conversation.
        let history = vec![
            user("u1", "old"),
            assistant("a1", "old answer"),
            user("u2", &"x".repeat(400_000)),
            assistant("a2", "answer"),
        ];
        let prepared = compaction_history(history, Some(50_000));
        assert_eq!(prepared[0].message_id, "u2");
        assert_eq!(prepared.last().unwrap().role, Role::User);
    }

    #[test]
    fn compaction_history_without_a_context_window_is_untouched_apart_from_termination() {
        let history = vec![user("u1", "question"), assistant("a1", "answer")];
        let prepared = compaction_history(history.clone(), None);
        assert_eq!(prepared[..2], history[..]);
        assert_eq!(prepared.last().unwrap().role, Role::User);
    }

    #[test]
    fn provider_usage_anchor_only_estimates_messages_added_after_last_request() {
        let messages = vec![
            CanonicalMessage::text("old", Role::User, Origin::Runtime, "x".repeat(400_000)),
            CanonicalMessage::text("new", Role::User, Origin::Runtime, "short follow-up"),
        ];
        let projected = project_messages(&messages).unwrap();
        let anchor = ContextUsageAnchor {
            context_input_tokens: 103_904,
            message_count: 1,
        };
        let expected = 103_904 + estimate_projected_messages_tokens(&projected[1..]);

        assert_eq!(
            estimated_tokens(&prepared(200_000), &projected, Some(anchor)),
            expected
        );
        assert!(!should_compact(
            &prepared(200_000),
            &projected,
            Some(anchor)
        ));
    }

    #[test]
    fn provider_usage_anchor_triggers_after_new_messages_cross_budget() {
        let messages = vec![
            CanonicalMessage::text("old", Role::User, Origin::Runtime, "old"),
            CanonicalMessage::text("new", Role::User, Origin::Runtime, "x".repeat(80_000)),
        ];
        let projected = project_messages(&messages).unwrap();

        assert!(should_compact(
            &prepared(200_000),
            &projected,
            Some(ContextUsageAnchor {
                context_input_tokens: 180_000,
                message_count: 1,
            })
        ));
    }

    #[test]
    fn missing_anchor_uses_full_fallback() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let prepared = prepared(200_000);

        assert_eq!(
            estimated_tokens(&prepared, &projected, None),
            estimate_context_tokens(&prepared.prompt, &projected)
        );
    }

    #[test]
    fn invalid_anchor_message_count_uses_full_fallback() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let expected = estimate_context_tokens(&prepared(200_000).prompt, &projected);

        assert_eq!(
            estimated_tokens(
                &prepared(200_000),
                &projected,
                Some(ContextUsageAnchor {
                    context_input_tokens: 1,
                    message_count: 2,
                })
            ),
            expected
        );
    }

    #[test]
    fn compacted_history_is_validated_against_the_same_budget() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let estimated = estimate_context_tokens(&prepared(1).prompt, &projected);
        let window = estimated.div_ceil(9) * 10;
        assert!(context_budget(window) >= estimated);
        assert!(context_budget(window - 10) < estimated);

        assert_eq!(
            validate_compacted(&prepared(window), &projected),
            Ok(estimated)
        );
        assert!(validate_compacted(&prepared(window - 10), &projected)
            .unwrap_err()
            .contains("context overflow after compaction"));
    }
}
