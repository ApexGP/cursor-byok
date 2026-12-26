//! Same-stream run replacement and parentless/finished-parent startup behavior.

use cursor_server::cursor::{protocol::proto::agent::v1 as pb, TransportParent};

use crate::support::{
    text_response_with_call_id, tool_call_response, RunRequestBuilder, TestHarness,
};

#[tokio::test]
async fn newer_run_request_on_one_bidi_stream_replaces_the_active_run() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "call-1",
        "Read",
        "{\"path\":\"/tmp/a\"}",
    ));
    harness.provider.push(text_response_with_call_id(
        "replacement-model-call",
        "replacement completed",
    ));

    let mut stream = harness
        .start_run(
            "protocol-failed-request",
            RunRequestBuilder::user(
                "protocol-failed-conversation",
                "protocol-failed-request",
                "first-user",
                "read it",
            )
            .build_client_message(),
        )
        .await;

    let mut cropped_state = None;
    let exec = loop {
        let server = stream.next_message().await;
        match server.message {
            Some(pb::agent_server_message::Message::ConversationCheckpointUpdate(mut state)) => {
                state.root_prompt_messages_json.truncate(1);
                state.turns.clear();
                state.pending_tool_calls.clear();
                cropped_state = Some(state);
            }
            Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                break exec;
            }
            _ => {}
        }
    };

    let replacement = RunRequestBuilder::user(
        "protocol-failed-conversation",
        "protocol-failed-request",
        "replacement-user",
        "use the cropped history",
    )
    .conversation_state(cropped_state.expect("first Run must publish a checkpoint before tools"))
    .build_client_message();
    stream.send(replacement).await;
    stream
        .send(pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::ExecClientMessage(
                pb::ExecClientMessage {
                    id: exec.id,
                    message: Some(pb::exec_client_message::Message::ReadResult(
                        pb::ReadResult::default(),
                    )),
                    ..Default::default()
                },
            )),
        })
        .await;

    let run = stream.collect_until_end().await;
    let saw_abort = run.messages.iter().any(|message| {
        matches!(
            &message.message,
            Some(pb::agent_server_message::Message::ExecServerControlMessage(control))
                if matches!(
                    control.message,
                    Some(pb::exec_server_control_message::Message::Abort(_))
                )
        )
    });
    let terminal_json = run.end_json();

    assert!(saw_abort);
    assert!(terminal_json.get("error").is_none(), "{terminal_json}");
    assert_eq!(harness.provider.requests().len(), 2);
    let replacement_history =
        serde_json::to_string(&harness.provider.requests()[1].history).unwrap();
    assert!(replacement_history.contains("use the cropped history"));
    assert!(!replacement_history.contains("read it"));
    let statuses: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM runs WHERE cursor_request_id = ? ORDER BY created_at_ms, run_id",
    )
    .bind("protocol-failed-request")
    .fetch_all(harness.store.pool())
    .await
    .unwrap();
    assert_eq!(statuses, ["cancelled", "completed"]);
}

#[tokio::test]
async fn parent_request_does_not_need_to_resolve_to_an_active_run() {
    assert_run_starts_without_parent_dependency(
        "finished-parent-request",
        Some(TransportParent {
            request_id: "already-finished-parent".into(),
            tool_call_id: "original-tool-call".into(),
        }),
        None,
    )
    .await;
}

#[tokio::test]
async fn subagent_type_does_not_require_parent_metadata() {
    assert_run_starts_without_parent_dependency(
        "parentless-subagent-request",
        None,
        Some("generalPurpose"),
    )
    .await;
}

async fn assert_run_starts_without_parent_dependency(
    request_id: &str,
    parent: Option<TransportParent>,
    subagent_type_name: Option<&str>,
) {
    let harness = TestHarness::new().await;
    harness.provider.push(text_response_with_call_id(
        "independent-model-call",
        "continued independently",
    ));

    let mut stream = harness.open_stream(request_id).await;
    if let Some(parent) = parent {
        stream.handle().set_parent(parent).unwrap();
    }
    let mut request = RunRequestBuilder::user(
        format!("{request_id}-conversation"),
        "protocol-failed-request",
        "independent-user",
        "continue",
    )
    .build_request();
    request.subagent_type_name = subagent_type_name.map(str::to_owned);
    stream
        .send(pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::RunRequest(request)),
        })
        .await;

    let terminal_json = stream.drain_end_json().await;

    assert!(terminal_json.get("error").is_none(), "{terminal_json}");
    assert_eq!(harness.provider.requests().len(), 1);
    let row: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT run_kind, parent_run_id, parent_tool_call_id FROM runs WHERE cursor_request_id = ?",
    )
    .bind(request_id)
    .fetch_one(harness.store.pool())
    .await
    .unwrap();
    assert_eq!(row, ("root".into(), None, None));
}
