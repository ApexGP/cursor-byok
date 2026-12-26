//! Verifies message delivery before, during, and after a Run.

use std::{collections::HashMap, time::Duration};

use bytes::Bytes;
use cursor_server::{
    cursor::protocol::proto::agent::v1 as pb,
    model::{ContentPart, ConversationId, MessageContent, ProjectedContent, Role},
};
use prost::Message;

use crate::support::{
    text_response_with_call_id, CursorStreamDriver, RunRequestBuilder, ServerFrame, TestHarness,
};

const FOLLOW_UP: &str = "Perform any necessary follow-up actions in response to the subagent completion above. If no follow-up work is needed, no further action is required. If you mention an agent or subagent in your response, link it with the `[Name](id)` Don't use generic label such as `[agent]`, `[worker]`, or `[subagent]`.";
const SHELL_FOLLOW_UP: &str = "Briefly inform the user about the task result and perform any follow-up actions (if needed). If there's no follow-ups needed, don't explicitly say that.";

#[tokio::test]
async fn background_subagent_completion_starts_a_simulated_parent_turn() {
    let harness = TestHarness::new().await;
    harness
        .provider
        .push(text_response_with_call_id("model-call", "followed up"));
    let driver = harness.open_stream("completion-request").await;
    let (checkpoint, blobs) = drive_completion(
        driver,
        completion_run(
            "child-id",
            "reusable-parent-run",
            pb::ConversationStateStructure {
                mode: Some(pb::AgentMode::Multitask as i32),
                ..Default::default()
            },
        ),
    )
    .await;

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    let [runtime] = requests[0].history.as_slice() else {
        panic!("completion Run must add exactly one runtime message")
    };
    assert_eq!(runtime.role, Role::User);
    let ProjectedContent::Parts(parts) = &runtime.content else {
        panic!("completion context must be text")
    };
    let [ContentPart::Text { text }] = parts.as_slice() else {
        panic!("completion context must have one text part")
    };
    assert!(text.contains("kind: subagent"));
    assert!(text.contains("agent_id: child-id"));
    assert!(text.contains("child result"));
    assert!(text.contains(FOLLOW_UP));

    let messages = harness
        .store
        .load_current_messages(&ConversationId::new("parent-conversation"))
        .await
        .unwrap();
    assert!(messages.iter().any(|message| {
        message.runtime_event_id.as_deref()
            == Some("background-completed:BACKGROUND_TASK_KIND_SUBAGENT:child-id:task-call")
            && matches!(&message.content, MessageContent::Parts { parts } if !parts.is_empty())
    }));

    let turn = pb::ConversationTurnStructure::decode(
        blobs
            .get(checkpoint.turns.last().expect("completion Turn"))
            .expect("completion Turn Blob")
            .as_slice(),
    )
    .unwrap();
    let pb::conversation_turn_structure::Turn::AgentConversationTurn(turn) = turn.turn.unwrap()
    else {
        panic!("expected agent conversation Turn")
    };
    let user = pb::UserMessage::decode(
        blobs
            .get(&turn.user_message)
            .expect("simulated UserMessage Blob")
            .as_slice(),
    )
    .unwrap();
    assert!(user.text.contains(FOLLOW_UP));
    assert_eq!(user.is_simulated_msg, Some(true));
    assert_eq!(
        user.simulated_msg_reason,
        Some(pb::SimulatedMsgReason::BackgroundTaskCompletion as i32)
    );
    assert_eq!(
        user.simulated_message_metadata.unwrap().task_id.as_deref(),
        Some("child-id")
    );

    harness.provider.push(text_response_with_call_id(
        "model-call-2",
        "followed up again",
    ));
    let second = harness.open_stream("completion-request-2").await;
    drive_completion(
        second,
        completion_run("child-id-2", "reusable-parent-run-2", checkpoint),
    )
    .await;

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    let runtime_ids = requests[1]
        .history
        .iter()
        .map(|message| message.message_id.as_str())
        .filter(|id| id.starts_with("runtime:"))
        .collect::<Vec<_>>();
    assert_eq!(
        runtime_ids,
        [
            "runtime:background-completed:BACKGROUND_TASK_KIND_SUBAGENT:child-id:task-call",
            "runtime:background-completed:BACKGROUND_TASK_KIND_SUBAGENT:child-id-2:task-call"
        ]
    );
}

#[tokio::test]
async fn background_completion_joins_the_active_run_instead_of_replacing_it() {
    let harness = TestHarness::new().await;
    let first_ready = harness
        .provider
        .push_gated(text_response_with_call_id("model-call-1", "first response"));
    harness.provider.push(text_response_with_call_id(
        "model-call-2",
        "processed both completions",
    ));
    let first = harness.open_stream("active-completion-1").await;
    let first_run = tokio::spawn(async move {
        drive_completion(
            first,
            completion_run(
                "child-1",
                "parent-run-1",
                pb::ConversationStateStructure::default(),
            ),
        )
        .await
    });
    harness.provider.wait_for_requests(1).await;

    let second = harness.open_stream("active-completion-2").await;
    let second_run = tokio::spawn(async move {
        drive_forwarded_completion(
            second,
            completion_run(
                "child-2",
                "parent-run-2",
                pb::ConversationStateStructure::default(),
            ),
        )
        .await
    });
    // Allow `second_run` to deliver its forwarded `InsertMessages` into the active
    // run before releasing the gated first provider stream.
    tokio::time::sleep(Duration::from_millis(50)).await;
    first_ready.notify_one();

    second_run.await.unwrap();
    first_run.await.unwrap();
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    let history = serde_json::to_string(&requests[1].history).unwrap();
    assert!(history.contains("child-1"));
    assert!(history.contains("first response"));
    assert!(history.contains("child-2"));
    let statuses: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM runs WHERE conversation_id = 'parent-conversation' ORDER BY created_at_ms",
    )
    .fetch_all(harness.store.pool())
    .await
    .unwrap();
    assert_eq!(statuses, ["completed"]);
}

#[tokio::test]
async fn retrying_one_background_completion_reuses_its_runtime_message() {
    let harness = TestHarness::new().await;
    harness
        .provider
        .push(text_response_with_call_id("model-call", "followed up"));
    let first = harness.open_stream("completion-retry-1").await;
    let (checkpoint, _) = drive_completion(
        first,
        completion_run(
            "retry-child",
            "completion-retry-run-1",
            pb::ConversationStateStructure {
                mode: Some(pb::AgentMode::Multitask as i32),
                ..Default::default()
            },
        ),
    )
    .await;

    harness.provider.push(text_response_with_call_id(
        "model-call-2",
        "followed up again",
    ));
    let second = harness.open_stream("completion-retry-2").await;
    drive_completion(
        second,
        completion_run("retry-child", "completion-retry-run-2", checkpoint),
    )
    .await;

    let messages = harness
        .store
        .load_current_messages(&ConversationId::new("parent-conversation"))
        .await
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|message| {
                message.runtime_event_id.as_deref()
                    == Some(
                        "background-completed:BACKGROUND_TASK_KIND_SUBAGENT:retry-child:task-call",
                    )
            })
            .count(),
        1
    );
}

#[tokio::test]
async fn background_shell_completion_wakes_the_parent_with_the_captured_notification() {
    let harness = TestHarness::new().await;
    harness.provider.push(text_response_with_call_id(
        "shell-wakeup",
        "The background server was stopped.",
    ));
    let driver = harness.open_stream("shell-completion-request").await;
    let (checkpoint, blobs) = drive_completion(
        driver,
        shell_completion_run(pb::ConversationStateStructure {
            mode: Some(pb::AgentMode::Agent as i32),
            ..Default::default()
        }),
    )
    .await;

    let requests = harness.provider.requests();
    let [runtime] = requests[0].history.as_slice() else {
        panic!("Shell completion Run must add exactly one runtime message")
    };
    let ProjectedContent::Parts(parts) = &runtime.content else {
        panic!("Shell completion context must be text")
    };
    let [ContentPart::Text { text }] = parts.as_slice() else {
        panic!("Shell completion context must have one text part")
    };
    assert!(text.contains("<system_notification>"));
    assert!(text.contains("kind: shell"));
    assert!(text.contains("status: aborted"));
    assert!(text.contains("task_id: 977679"));
    assert!(text.contains("detail: terminated_by_user"));
    assert!(text.contains("output_path: /tmp/977679.txt"));
    assert!(text.contains(SHELL_FOLLOW_UP));
    assert!(text.starts_with("<timestamp>"));
    assert!(!text.contains("You are still in **Agent Mode**"));
    assert!(text.find("<system_notification>").unwrap() < text.find("<user_query>").unwrap());

    let turn = pb::ConversationTurnStructure::decode(
        blobs
            .get(checkpoint.turns.last().expect("Shell completion Turn"))
            .expect("Shell completion Turn Blob")
            .as_slice(),
    )
    .unwrap();
    let pb::conversation_turn_structure::Turn::AgentConversationTurn(turn) = turn.turn.unwrap()
    else {
        panic!("expected agent conversation Turn")
    };
    let user = pb::UserMessage::decode(
        blobs
            .get(&turn.user_message)
            .expect("simulated Shell UserMessage Blob")
            .as_slice(),
    )
    .unwrap();
    assert_eq!(user.text, *text);
    assert_eq!(user.is_simulated_msg, Some(true));
    assert_eq!(
        user.simulated_msg_reason,
        Some(pb::SimulatedMsgReason::BackgroundTaskCompletion as i32)
    );
    let metadata = user.simulated_message_metadata.unwrap();
    assert_eq!(
        metadata.title.as_deref(),
        Some("Start Python HTTP server on 9000")
    );
    assert_eq!(metadata.task_id.as_deref(), Some("977679"));
}

#[tokio::test]
async fn concurrent_background_completions_coalesce_without_superseding_each_other() {
    let harness = TestHarness::new().await;
    harness.provider.push(text_response_with_call_id(
        "bg-call-1",
        "handled first batch",
    ));
    harness.provider.push(text_response_with_call_id(
        "bg-call-2",
        "handled second batch",
    ));

    let first = harness.open_stream("concurrent-bg-1").await;
    let second = harness.open_stream("concurrent-bg-2").await;
    let first_task = tokio::spawn(async move {
        drive_forwarded_completion(
            first,
            completion_run(
                "bg-child-1",
                "concurrent-bg-run-1",
                pb::ConversationStateStructure::default(),
            ),
        )
        .await
    });
    let second_task = tokio::spawn(async move {
        drive_forwarded_completion(
            second,
            completion_run(
                "bg-child-2",
                "concurrent-bg-run-2",
                pb::ConversationStateStructure::default(),
            ),
        )
        .await
    });

    first_task.await.unwrap();
    second_task.await.unwrap();

    let statuses: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT status, failure_summary FROM runs
         WHERE conversation_id = 'parent-conversation'
         ORDER BY created_at_ms",
    )
    .fetch_all(harness.store.pool())
    .await
    .unwrap();
    assert!(!statuses.is_empty());
    assert!(
        statuses
            .iter()
            .all(|(status, summary)| status == "completed" && summary.is_none()),
        "concurrent background completions must never cancel or fail each other: {statuses:?}"
    );

    let messages = harness
        .store
        .load_current_messages(&ConversationId::new("parent-conversation"))
        .await
        .unwrap();
    let event_ids: Vec<&str> = messages
        .iter()
        .filter_map(|message| message.runtime_event_id.as_deref())
        .collect();
    assert!(
        event_ids
            .contains(&"background-completed:BACKGROUND_TASK_KIND_SUBAGENT:bg-child-1:task-call"),
        "missing bg-child-1 in {event_ids:?}"
    );
    assert!(
        event_ids
            .contains(&"background-completed:BACKGROUND_TASK_KIND_SUBAGENT:bg-child-2:task-call"),
        "missing bg-child-2 in {event_ids:?}"
    );
}

async fn drive_completion_stream(
    mut driver: CursorStreamDriver,
    message: pb::AgentClientMessage,
) -> (
    Bytes,
    Option<pb::ConversationStateStructure>,
    HashMap<Vec<u8>, Vec<u8>>,
) {
    driver.send(message).await;
    let mut blobs = HashMap::new();
    let mut final_checkpoint = None;
    let end_payload = loop {
        match driver
            .next_frame()
            .await
            .expect("RunSSE closed before EndStream")
        {
            ServerFrame::EndStream(payload) => break payload,
            ServerFrame::Message(server) => match server.message {
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    assert_eq!(exec.id, 0);
                    assert!(matches!(
                        exec.message,
                        Some(pb::exec_server_message::Message::RequestContextArgs(_))
                    ));
                    driver.send(exec_stream_close(0)).await;
                    driver.send(request_context_success(0)).await;
                }
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    if let Some(pb::kv_server_message::Message::SetBlobArgs(set)) = &kv.message {
                        blobs.insert(set.blob_id.clone(), set.blob_data.clone());
                    }
                    driver.ack_kv(kv.id).await;
                }
                Some(pb::agent_server_message::Message::ConversationCheckpointUpdate(state))
                    if state.pending_tool_calls.is_empty() =>
                {
                    final_checkpoint = Some(state);
                }
                _ => {}
            },
        }
    };
    (end_payload, final_checkpoint, blobs)
}

async fn drive_completion(
    driver: CursorStreamDriver,
    message: pb::AgentClientMessage,
) -> (pb::ConversationStateStructure, HashMap<Vec<u8>, Vec<u8>>) {
    let (_, final_checkpoint, blobs) = drive_completion_stream(driver, message).await;
    (
        final_checkpoint.expect("settled completion checkpoint"),
        blobs,
    )
}

async fn drive_forwarded_completion(driver: CursorStreamDriver, message: pb::AgentClientMessage) {
    let (end_payload, _, _) = drive_completion_stream(driver, message).await;
    assert_eq!(end_payload.as_ref(), b"{}");
}

fn exec_stream_close(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientControlMessage(
            pb::ExecClientControlMessage {
                message: Some(pb::exec_client_control_message::Message::StreamClose(
                    pb::ExecClientStreamClose { id },
                )),
            },
        )),
    }
}

fn request_context_success(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id,
                message: Some(pb::exec_client_message::Message::RequestContextResult(
                    pb::RequestContextResult {
                        result: Some(pb::request_context_result::Result::Success(
                            pb::RequestContextSuccess {
                                request_context: Some(pb::RequestContext::default()),
                                ..Default::default()
                            },
                        )),
                    },
                )),
                ..Default::default()
            },
        )),
    }
}

fn completion_run(
    child_id: &str,
    run_id: &str,
    conversation_state: pb::ConversationStateStructure,
) -> pb::AgentClientMessage {
    RunRequestBuilder::with_action(
        "parent-conversation",
        run_id,
        pb::conversation_action::Action::BackgroundTaskCompletionAction(
            pb::BackgroundTaskCompletionAction {
                completions: vec![pb::BackgroundTaskCompletion {
                    task_id: child_id.into(),
                    kind: pb::BackgroundTaskKind::Subagent as i32,
                    status: pb::BackgroundTaskStatus::Success as i32,
                    title: "Inspect protocol".into(),
                    detail: Some("child result".into()),
                    output_path: Some("/tmp/child.jsonl".into()),
                    reason: pb::BackgroundTaskCompletionReason::TaskFinished as i32,
                    subagent_id: Some(child_id.into()),
                    tool_call_id: Some("task-call".into()),
                    ..Default::default()
                }],
            },
        ),
    )
    .conversation_state(conversation_state)
    .build_client_message()
}

fn shell_completion_run(
    conversation_state: pb::ConversationStateStructure,
) -> pb::AgentClientMessage {
    RunRequestBuilder::with_action(
        "parent-conversation",
        "shell-parent-run",
        pb::conversation_action::Action::BackgroundTaskCompletionAction(
            pb::BackgroundTaskCompletionAction {
                completions: vec![pb::BackgroundTaskCompletion {
                    task_id: "977679".into(),
                    kind: pb::BackgroundTaskKind::Shell as i32,
                    status: pb::BackgroundTaskStatus::Aborted as i32,
                    title: "Start Python HTTP server on 9000".into(),
                    detail: Some("terminated_by_user".into()),
                    output_path: Some("/tmp/977679.txt".into()),
                    reason: pb::BackgroundTaskCompletionReason::TaskFinished as i32,
                    tool_call_id: Some("shell-call".into()),
                    ..Default::default()
                }],
            },
        ),
    )
    .conversation_state(conversation_state)
    .build_client_message()
}
