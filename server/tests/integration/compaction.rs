//! Verifies explicit and automatic context compaction behavior.

use std::collections::HashMap;

use cursor_server::{
    cursor::protocol::proto::agent::v1 as pb,
    model::{ContentPart, ConversationId, MessageContent, Origin, ProjectedContent, Role},
    provider::{FinishReason, ModelEvent},
};
use prost::Message;

use crate::support::{
    text_response_with_usage, usage_event, ModelFixtureBuilder, RunRequestBuilder, TestHarness,
};

#[tokio::test]
async fn summarize_replaces_model_history_and_preserves_cursor_history() {
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(
            compaction_model("test-model")
                .display_name("Test Model")
                .build(),
        )
        .await;
    harness
        .provider
        .push(text_response_with_usage("old answer", 4_000, 12));
    harness.provider.push(vec![
        ModelEvent::Start {
            model_call_id: "summary-call".into(),
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta("Durable ".into()),
        ModelEvent::TextDelta("summary".into()),
        ModelEvent::TextEnd,
        usage_event(4_012, 9),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    harness
        .provider
        .push(text_response_with_usage("new answer", 900, 5));

    let first = run(
        &harness,
        "first",
        user_request(
            "conversation",
            "user-1",
            "remember alpha",
            &model.model_hash,
            None,
        ),
    )
    .await;
    let first_state = first.checkpoints.last().unwrap().clone();
    let old_turns = first_state.turns.clone();
    let old_roots = first_state.root_prompt_messages_json.clone();
    assert!(old_roots.len() >= 3);

    let compacted = run(
        &harness,
        "compact",
        summary_request("conversation", &model.model_hash, first_state),
    )
    .await;
    assert_eq!(compacted.summary_started, 1);
    assert_eq!(compacted.summary, "Durable summary");
    assert_eq!(compacted.summary_completed, 1);
    assert_eq!(compacted.turn_ended, 1);
    assert_eq!(compacted.token_delta, 0);
    assert_eq!(compacted.checkpoints.len(), 3);
    assert!(compacted
        .checkpoints
        .windows(2)
        .all(|pair| pair[0] == pair[1]));

    let compacted_state = compacted.checkpoints.last().unwrap();
    assert_eq!(compacted_state.root_prompt_messages_json.len(), 2);
    assert!(compacted_state.turns.starts_with(&old_turns));
    assert_eq!(compacted_state.turns.len(), old_turns.len() + 1);
    assert_eq!(compacted_state.self_summary_count, 1);
    let summary_id = compacted_state.summary.as_ref().unwrap();
    let summary = pb::ConversationSummary::decode(compacted.blobs[summary_id].as_slice()).unwrap();
    assert_eq!(summary.summary, "Durable summary");
    let archive_id = compacted_state.summary_archive.as_ref().unwrap();
    let archive =
        pb::ConversationSummaryArchive::decode(compacted.blobs[archive_id].as_slice()).unwrap();
    assert_eq!(archive.summary, "Durable summary");
    assert_eq!(archive.window_tail, 0);
    assert_eq!(archive.summarized_messages, old_roots[1..]);
    assert_eq!(
        archive.summary_message,
        *compacted_state.root_prompt_messages_json.last().unwrap()
    );

    let stored = harness
        .store
        .load_current_messages(&ConversationId::new("conversation"))
        .await
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].origin, Origin::Runtime);
    assert_eq!(stored[0].role, Role::User);
    assert!(matches!(
        &stored[0].content,
        MessageContent::Parts { parts }
            if matches!(parts.as_slice(), [ContentPart::Text { text }]
                if text == "<conversation_summary>\nDurable summary\n</conversation_summary>")
    ));

    let after = run(
        &harness,
        "after",
        user_request(
            "conversation",
            "user-2",
            "what remains?",
            &model.model_hash,
            Some(compacted_state.clone()),
        ),
    )
    .await;
    assert!(after
        .checkpoints
        .last()
        .unwrap()
        .root_prompt_messages_json
        .starts_with(&compacted_state.root_prompt_messages_json));
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].prompt.tools.is_empty());
    assert!(requests[1]
        .prompt
        .instructions
        .contains("compacting conversation history"));
    assert_eq!(requests[1].history.len(), 4);
    assert_eq!(
        requests[1].history[3].message_id, "compaction:instruction",
        "an assistant-terminated history gets the summarize instruction as its user tail"
    );
    assert_eq!(requests[2].history.len(), 3);
    let ProjectedContent::Parts(summary_parts) = &requests[2].history[0].content else {
        panic!("first post-compaction message must be the summary")
    };
    assert!(
        matches!(summary_parts.as_slice(), [ContentPart::Text { text }]
        if text.contains("Durable summary"))
    );
    assert!(
        requests[2].history[1]
            .message_id
            .starts_with("request-context:"),
        "the request context is recomputed before the new user turn"
    );
    let ProjectedContent::Parts(context_parts) = &requests[2].history[1].content else {
        panic!("request context must be textual")
    };
    assert!(
        matches!(context_parts.as_slice(), [ContentPart::Text { text }]
        if text.contains("<available_subagent_models>") && text.contains("- Test Model")),
        "configured models must reach the request context"
    );
    let ProjectedContent::Parts(new_user_parts) = &requests[2].history[2].content else {
        panic!("third post-compaction message must be the new runtime user")
    };
    assert!(
        matches!(new_user_parts.as_slice(), [ContentPart::Text { text }]
        if text.contains("what remains?") && !text.contains("remember alpha"))
    );
}

#[tokio::test]
async fn automatic_compaction_preflights_provider_input_and_records_rebuilt_tokens() {
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(
            compaction_model("auto-compact-model")
                .display_name("Auto Compact Model")
                .context_window(100_000)
                .build(),
        )
        .await;
    harness.provider.push(text_response_with_usage(
        &"x".repeat(400_000),
        150_000,
        1_000,
    ));
    harness.provider.push(text_response_with_usage(
        "automatic durable summary",
        120_000,
        20,
    ));
    harness.provider.push(text_response_with_usage(
        "continued after compaction",
        20_000,
        20,
    ));

    let first = run(
        &harness,
        "auto-first",
        user_request(
            "auto-conversation",
            "auto-user-1",
            "start",
            &model.model_hash,
            None,
        ),
    )
    .await;
    let first_state = first.checkpoints.last().unwrap().clone();
    assert!(first_state.token_details.as_ref().unwrap().used_tokens > 100_000);

    let second = run(
        &harness,
        "auto-second",
        user_request(
            "auto-conversation",
            "auto-user-2",
            "continue",
            &model.model_hash,
            Some(first_state),
        ),
    )
    .await;
    assert_eq!(second.summary_started, 1);
    assert_eq!(second.summary_completed, 1);
    assert_eq!(
        &second.interaction_events[..4],
        &[
            "token_delta:0",
            "summary_started",
            "summary_completed",
            "token_delta:0",
        ],
        "automatic compaction must publish estimated usage before summarizing and zero usage after"
    );
    let compacted_tokens = second
        .checkpoints
        .iter()
        .filter_map(|state| state.token_details.as_ref())
        .map(|details| details.used_tokens)
        .find(|tokens| *tokens > 0 && *tokens < 100_000)
        .expect("compacted checkpoint must record rebuilt context tokens");
    assert!(compacted_tokens < 90_000);

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(!requests[0].prompt.tools.is_empty());
    assert!(requests[1].prompt.tools.is_empty());
    assert!(!requests[2].prompt.tools.is_empty());
    assert!(requests[1]
        .history
        .iter()
        .any(|message| match &message.content {
            ProjectedContent::Assistant { text, .. } => text.len() == 400_000,
            _ => false,
        }));
    assert!(requests[2]
        .history
        .iter()
        .all(|message| match &message.content {
            ProjectedContent::Assistant { text, .. } => text.len() != 400_000,
            _ => true,
        }));
}

#[tokio::test]
async fn incremental_preflight_uses_conversation_anchor_across_model_switch() {
    let harness = TestHarness::new().await;
    let model_a = harness
        .create_model(
            compaction_model("anchor-model-a")
                .display_name("Anchor Model A")
                .build(),
        )
        .await;
    let model_b = harness
        .create_model(
            compaction_model("anchor-model-b")
                .display_name("Anchor Model B")
                .sort_order(1)
                .context_window(200_000)
                .build(),
        )
        .await;
    harness
        .provider
        .push(text_response_with_usage("old answer", 103_904, 12));
    harness
        .provider
        .push(text_response_with_usage("new answer", 104_000, 12));

    let first = run(
        &harness,
        "anchor-first",
        user_request(
            "anchor-conversation",
            "anchor-user-1",
            &"x".repeat(400_000),
            &model_a.model_hash,
            None,
        ),
    )
    .await;
    let second = run(
        &harness,
        "anchor-second",
        user_request(
            "anchor-conversation",
            "anchor-user-2",
            "short follow-up",
            &model_b.model_hash,
            first.checkpoints.last().cloned(),
        ),
    )
    .await;

    assert_eq!(second.summary_started, 0);
    assert_eq!(second.summary_completed, 0);
    assert_eq!(harness.provider.request_count(), 2);
}

#[tokio::test]
async fn irreducibly_oversized_current_input_fails_before_provider_dispatch() {
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(
            compaction_model("overflow-model")
                .display_name("Overflow Model")
                .context_window(100_000)
                .build(),
        )
        .await;

    let output = run(
        &harness,
        "overflow-request",
        user_request(
            "overflow-conversation",
            "overflow-user",
            &"x".repeat(400_000),
            &model.model_hash,
            None,
        ),
    )
    .await;

    assert!(harness.provider.requests().is_empty());
    assert_eq!(output.summary_started, 0);
    assert_eq!(output.summary_completed, 0);
}

#[tokio::test]
async fn provider_overflow_refusal_compacts_and_retries_once() {
    // The estimate cleared the compaction check, but the provider counted
    // more and refused. The refusal is the trigger the estimate missed.
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(
            compaction_model("refusal-model")
                .context_window(1_000_000)
                .build(),
        )
        .await;
    harness
        .provider
        .push(text_response_with_usage("first answer", 4_000, 12));
    harness
        .provider
        .push_error(cursor_server::Error::provider_with_status(
            400,
            "Anthropic 400 Bad Request: {\"type\":\"error\",\"error\":{\"type\":\
             \"invalid_request_error\",\"message\":\"prompt is too long: 1002148 tokens > \
             1000000 maximum\"}}",
        ));
    harness
        .provider
        .push(text_response_with_usage("durable summary", 3_000, 20));
    harness
        .provider
        .push(text_response_with_usage("answer after compaction", 500, 20));

    let first = run(
        &harness,
        "refusal-first",
        user_request(
            "refusal-conversation",
            "refusal-user-1",
            "start",
            &model.model_hash,
            None,
        ),
    )
    .await;
    let second = run(
        &harness,
        "refusal-second",
        user_request(
            "refusal-conversation",
            "refusal-user-2",
            "continue",
            &model.model_hash,
            first.checkpoints.last().cloned(),
        ),
    )
    .await;

    assert_eq!(second.summary_started, 1);
    assert_eq!(second.summary_completed, 1);
    assert_eq!(second.turn_ended, 1);
    let requests = harness.provider.requests();
    assert_eq!(
        requests.len(),
        4,
        "refused call, summary call, retried call"
    );
    assert!(requests[2].prompt.tools.is_empty());
    assert_eq!(
        requests[2].history.last().unwrap().role,
        Role::User,
        "the summarizer history must end with a user message"
    );
    assert!(!requests[3].prompt.tools.is_empty());
    assert!(requests[3]
        .history
        .iter()
        .any(|message| match &message.content {
            ProjectedContent::Parts(parts) =>
                matches!(parts.as_slice(), [ContentPart::Text { text }]
            if text.contains("durable summary")),
            _ => false,
        }));
}

#[tokio::test]
async fn assistant_terminated_history_is_sent_with_a_user_tail() {
    // Cursor can resume a conversation whose committed history already ends
    // with the assistant. Anthropic refuses that as a prefill, so the run
    // appends a provider-visible continuation without persisting it.
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(compaction_model("tail-model").build())
        .await;
    harness
        .provider
        .push(text_response_with_usage("first answer", 400, 12));
    harness
        .provider
        .push(text_response_with_usage("resumed answer", 450, 12));

    let first = run(
        &harness,
        "tail-first",
        user_request(
            "tail-conversation",
            "tail-user-1",
            "start",
            &model.model_hash,
            None,
        ),
    )
    .await;
    let resumed = run(
        &harness,
        "tail-resume",
        RunRequestBuilder::with_action(
            "tail-conversation",
            "reusable-wire-run-id",
            pb::conversation_action::Action::ResumeAction(pb::ResumeAction::default()),
        )
        .model_id(model.model_hash.as_str())
        .conversation_state_opt(first.checkpoints.last().cloned())
        .build_client_message(),
    )
    .await;
    assert_eq!(resumed.turn_ended, 1);

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    let tail = requests[1].history.last().unwrap();
    assert_eq!(tail.role, Role::User);
    assert_eq!(tail.message_id, "runtime:continue");
    assert_eq!(
        requests[1].history[..requests[1].history.len() - 1]
            .iter()
            .map(|message| message.message_id.as_str())
            .collect::<Vec<_>>()
            .len(),
        requests[0].history.len() + 1,
        "committed history plus the first answer, then the transient tail"
    );
    let stored = harness
        .store
        .load_current_messages(&ConversationId::new("tail-conversation"))
        .await
        .unwrap();
    assert!(
        stored
            .iter()
            .all(|message| message.message_id != "runtime:continue"),
        "the continuation tail is provider-visible only and never persisted"
    );
}

struct CompactionRun {
    checkpoints: Vec<pb::ConversationStateStructure>,
    blobs: HashMap<Vec<u8>, Vec<u8>>,
    summary: String,
    summary_started: usize,
    summary_completed: usize,
    turn_ended: usize,
    token_delta: usize,
    interaction_events: Vec<String>,
}

async fn run(
    harness: &TestHarness,
    request_id: &str,
    request: pb::AgentClientMessage,
) -> CompactionRun {
    let collected = harness
        .start_run(request_id, request)
        .await
        .collect_until_end()
        .await;
    let mut output = CompactionRun {
        checkpoints: collected.checkpoints,
        blobs: collected.blobs,
        summary: String::new(),
        summary_started: 0,
        summary_completed: 0,
        turn_ended: 0,
        token_delta: 0,
        interaction_events: Vec::new(),
    };
    for interaction in collected.interactions {
        match interaction {
            pb::interaction_update::Message::SummaryStarted(_) => {
                output.summary_started += 1;
                output.interaction_events.push("summary_started".into());
            }
            pb::interaction_update::Message::Summary(delta) => {
                output.summary.push_str(&delta.summary);
            }
            pb::interaction_update::Message::SummaryCompleted(_) => {
                output.summary_completed += 1;
                output.interaction_events.push("summary_completed".into());
            }
            pb::interaction_update::Message::TurnEnded(_) => output.turn_ended += 1,
            pb::interaction_update::Message::TokenDelta(delta) => {
                output.token_delta += 1;
                output
                    .interaction_events
                    .push(format!("token_delta:{}", delta.tokens));
            }
            _ => {}
        }
    }
    output
}

fn compaction_model(model_id: &str) -> ModelFixtureBuilder {
    ModelFixtureBuilder::new(model_id)
        .base_url("https://example.com/v1/chat/completions")
        .use_full_url(true)
}

fn user_request(
    conversation_id: &str,
    message_id: &str,
    text: &str,
    model_id: &str,
    state: Option<pb::ConversationStateStructure>,
) -> pb::AgentClientMessage {
    RunRequestBuilder::user(conversation_id, "reusable-wire-run-id", message_id, text)
        .model_id(model_id)
        .default_request_context()
        .conversation_state_opt(state)
        .build_client_message()
}

fn summary_request(
    conversation_id: &str,
    model_id: &str,
    state: pb::ConversationStateStructure,
) -> pb::AgentClientMessage {
    user_request(
        conversation_id,
        "summary-command",
        "/summarize",
        model_id,
        Some(state),
    )
}
