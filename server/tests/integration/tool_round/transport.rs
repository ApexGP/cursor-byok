//! End-to-end transport tool-round continuation, compaction, and workspace boundary tests.

use std::{collections::HashMap, time::Duration};

use cursor_server::{
    cursor::protocol::proto::agent::v1 as pb,
    model::{ConversationId, MessageContent, ProjectedContent},
    provider::{FinishReason, ModelEvent},
};
use serde_json::json;

use crate::support::{
    read_success, text_response, tool_call_response, ModelFixtureBuilder, RunRequestBuilder,
    ServerFrame, TestHarness,
};

use super::exec_stream_close;

#[tokio::test]
async fn one_run_can_auto_compact_again_after_more_tool_output() {
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(
            ModelFixtureBuilder::new("repeated-compaction-model")
                .display_name("Repeated compaction")
                .base_url("https://example.com/v1/chat/completions")
                .use_full_url(true)
                .context_window(25_000)
                .build(),
        )
        .await;
    harness.provider.push(tool_call_response(
        "repeat-call-1",
        "Read",
        "{\"path\":\"/tmp/large.txt\"}",
    ));
    harness.provider.push(text_response("first summary"));
    harness.provider.push(tool_call_response(
        "repeat-call-2",
        "Read",
        "{\"path\":\"/tmp/large.txt\"}",
    ));
    harness.provider.push(text_response("second summary"));
    harness.provider.push(text_response("done"));

    let mut driver = harness
        .start_run(
            "repeated-compaction-request",
            RunRequestBuilder::user(
                "repeated-compaction-conversation",
                "repeated-compaction-request",
                "user",
                "read it",
            )
            .model_id(model.model_hash)
            .default_request_context()
            .build_client_message(),
        )
        .await
        .with_timeout(Duration::from_secs(10));

    let oversized = format!("HEAD{}TAIL", "x".repeat(4 * 1024 * 1024));
    loop {
        match driver
            .next_frame()
            .await
            .expect("RunSSE closed before EndStream")
        {
            ServerFrame::EndStream(_) => break,
            ServerFrame::Message(server) => match server.message {
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    driver.ack_kv(kv.id).await;
                }
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    driver
                        .send(read_success(exec.id, "/tmp/large.txt", &oversized))
                        .await;
                    driver.send(exec_stream_close(exec.id)).await;
                }
                _ => {}
            },
        }
    }

    let requests = harness.provider.requests();
    let shapes = requests
        .iter()
        .map(|request| {
            (
                request.prompt.tools.len(),
                request.history.len(),
                request
                    .history
                    .iter()
                    .filter_map(|message| match &message.content {
                        ProjectedContent::ToolResult(result) => Some(result.content.len()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(requests.len(), 5, "provider requests: {shapes:?}");
    assert!(!requests[0].prompt.tools.is_empty());
    assert!(requests[1].prompt.tools.is_empty());
    assert!(!requests[2].prompt.tools.is_empty());
    assert!(requests[3].prompt.tools.is_empty());
    assert!(!requests[4].prompt.tools.is_empty());
}

#[tokio::test]
async fn provider_tool_use_waits_for_client_result_then_calls_provider_again() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "call-1",
        "Read",
        "{\"path\":\"/tmp/a\"}",
    ));
    harness.provider.push(text_response("done"));

    let mut driver = harness
        .start_run(
            "tool-request",
            RunRequestBuilder::user("tool-conversation", "tool-request", "user", "read it")
                .build_client_message(),
        )
        .await;

    let mut saw_exec = false;
    let mut saw_typed_completion = false;
    loop {
        match driver
            .next_frame()
            .await
            .expect("RunSSE closed before EndStream")
        {
            ServerFrame::EndStream(payload) => {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&payload).unwrap(),
                    json!({})
                );
                break;
            }
            ServerFrame::Message(server) => match server.message {
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    driver.ack_kv(kv.id).await;
                }
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    saw_exec = true;
                    driver.send(read_success(exec.id, "/tmp/a", "x")).await;
                    driver.send(exec_stream_close(exec.id)).await;
                }
                Some(pb::agent_server_message::Message::InteractionUpdate(update)) => {
                    if let Some(pb::interaction_update::Message::ToolCallCompleted(completed)) =
                        update.message
                    {
                        let tool_call = completed.tool_call.expect("completed ToolCall");
                        assert!(tool_call.started_at_ms.unwrap_or_default() > 1);
                        assert!(tool_call.completed_at_ms.unwrap_or_default() > 1);
                        assert!(tool_call.completed_at_ms >= tool_call.started_at_ms);
                        let Some(pb::tool_call::Tool::ReadToolCall(read)) = tool_call.tool else {
                            panic!("expected completed ReadToolCall")
                        };
                        let result = read.result.expect("typed ReadToolResult");
                        assert!(matches!(
                            result.result,
                            Some(pb::read_tool_result::Result::Success(_))
                        ));
                        saw_typed_completion = true;
                    }
                }
                _ => {}
            },
        }
    }

    assert!(saw_exec);
    assert!(saw_typed_completion);
    assert_eq!(harness.provider.requests().len(), 2);
    let database = sqlx::SqlitePool::connect(&format!(
        "sqlite://{}",
        harness._dir.path().join("test.db").display()
    ))
    .await
    .unwrap();
    let provider_call_index: i64 =
        sqlx::query_scalar("SELECT provider_call_index FROM runs WHERE cursor_request_id = ?")
            .bind("tool-request")
            .fetch_one(&database)
            .await
            .unwrap();
    assert_eq!(provider_call_index, 1);
    let messages = harness
        .store
        .load_current_messages(&ConversationId::new("tool-conversation"))
        .await
        .unwrap();
    let result_position = messages
        .iter()
        .position(|message| matches!(message.content, MessageContent::ToolResult(_)))
        .expect("tool result persisted");
    let MessageContent::Assistant { tool_calls, .. } = &messages[result_position - 1].content
    else {
        panic!("tool result must immediately follow its assistant tool call")
    };
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].call_id, "call-1");
}

/// A provider that reuses a tool call id across two rounds of the same run
/// must not wedge the run. `ToolDispatcher::start_batch` skips any call whose
/// id is already in `ToolBatchState::completed`, and that set is never cleared
/// for the lifetime of the run, so the skipped call produced no completion and
/// `tool_round::execute` waited forever for a result that could never arrive.
#[tokio::test]
async fn duplicate_tool_call_id_across_rounds_does_not_wedge_the_run() {
    let harness = TestHarness::new().await;
    for _ in 0..2 {
        harness.provider.push(tool_call_response(
            "call-1",
            "Read",
            "{\"path\":\"/tmp/a\"}",
        ));
    }
    harness.provider.push(text_response("done"));

    let mut driver = harness
        .start_run(
            "tool-request",
            RunRequestBuilder::user("tool-conversation", "tool-request", "user", "read it")
                .build_client_message(),
        )
        .await
        .with_timeout(Duration::from_secs(10));

    let mut execs = 0;
    loop {
        match driver
            .next_frame()
            .await
            .expect("run must not hang on a reused tool call id")
        {
            ServerFrame::EndStream(_) => break,
            ServerFrame::Message(server) => match server.message {
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    driver.ack_kv(kv.id).await;
                }
                Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => {
                    execs += 1;
                    driver.send(read_success(exec.id, "/tmp/a", "x")).await;
                    driver.send(exec_stream_close(exec.id)).await;
                }
                _ => {}
            },
        }
    }
    // Both rounds have to reach the client, and the run has to get far enough
    // to ask the provider a third time and finish.
    assert_eq!(execs, 2);
    assert_eq!(harness.provider.requests().len(), 3);
}

#[tokio::test]
async fn semble_search_enforces_request_context_workspace_boundaries_in_a_transport_run() {
    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    let nested = workspace.join("packages/app");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let traversal = nested.join("../../../outside");

    let harness = TestHarness::new().await;
    harness.provider.push(vec![
        ModelEvent::Start {
            model_call_id: "ignored".into(),
        },
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-outside".into(),
            name: "SembleSearch".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: json!({
                "query": "secret",
                "repo": outside.to_string_lossy(),
            })
            .to_string(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::ToolCallStart {
            index: 1,
            call_id: "call-traversal".into(),
            name: "SembleSearch".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 1,
            delta: json!({
                "query": "secret",
                "repo": traversal.to_string_lossy(),
            })
            .to_string(),
        },
        ModelEvent::ToolCallEnd { index: 1 },
        ModelEvent::ToolCallStart {
            index: 2,
            call_id: "call-inside".into(),
            name: "SembleSearch".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 2,
            delta: json!({
                "query": "auth",
                "repo": nested.to_string_lossy(),
                "top_k": 0,
            })
            .to_string(),
        },
        ModelEvent::ToolCallEnd { index: 2 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    harness.provider.push(text_response("done"));

    let context = pb::RequestContext {
        env: Some(pb::RequestContextEnv {
            workspace_paths: vec![format!("  {}  ", workspace.display()), "   ".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut driver = harness
        .start_run(
            "semble-workspace-boundary",
            RunRequestBuilder::user("tool-conversation", "tool-request", "user", "read it")
                .request_context(context)
                .build_client_message(),
        )
        .await;

    let collected = driver.collect_until_end().await;
    let mut errors = HashMap::<String, String>::new();
    for interaction in collected.interactions {
        if let pb::interaction_update::Message::ToolCallCompleted(completed) = interaction {
            let Some(pb::tool_call::Tool::McpToolCall(call)) =
                completed.tool_call.expect("completed ToolCall").tool
            else {
                panic!("expected McpToolCall")
            };
            let call_id = call.args.expect("MCP args").tool_call_id;
            let result = call.result.expect("MCP result");
            let Some(pb::mcp_tool_result::Result::Error(result)) = result.result else {
                panic!("expected MCP error result for {call_id}")
            };
            errors.insert(call_id, result.error);
        }
    }

    assert_eq!(errors.len(), 3);
    assert!(
        errors["call-outside"].contains("escapes the allowed root"),
        "{}",
        errors["call-outside"]
    );
    assert!(
        errors["call-traversal"].contains("escapes the allowed root"),
        "{}",
        errors["call-traversal"]
    );
    assert!(
        errors["call-inside"].contains("top_k must be between 1 and 100"),
        "in-workspace repo must pass boundary validation before query checks: {}",
        errors["call-inside"]
    );
    assert_eq!(harness.provider.requests().len(), 2);
}
