//! Abort handling, provider retry/failure outcomes, and unknown tool reply resilience.

use std::time::Duration;

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use cursor_server::{
    cursor::{
        protocol::proto::{agent::v1 as pb, aiserver::v1 as ai},
        TransportCommand,
    },
    model::{ConversationId, MessageContent, Role},
    provider::{FinishReason, ModelEvent},
    Error,
};
use prost::Message;

use crate::support::{
    read_success, text_response_with_call_id, tool_call_response, RunRequestBuilder, ServerFrame,
    TestHarness,
};

#[tokio::test]
async fn abort_command_cancels_the_run_and_closes_output() {
    let harness = TestHarness::new().await;
    let mut stream = harness
        .open_stream("abort-request")
        .await
        .with_timeout(Duration::from_secs(1));

    stream
        .handle()
        .command(TransportCommand::Disconnect)
        .await
        .unwrap();

    let frame = stream
        .next_frame()
        .await
        .expect("Abort must emit a terminal frame");
    let ServerFrame::EndStream(payload) = frame else {
        panic!("expected EndStream frame after Disconnect, got {frame:?}");
    };
    let payload: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(payload["error"]["code"], "canceled");
    assert!(stream.next_frame().await.is_none());
}

#[tokio::test]
async fn provider_failure_retries_from_the_current_checkpoint_without_hiding_partial_output() {
    let harness = TestHarness::new().await;
    harness.provider.push_results(vec![
        Ok(ModelEvent::Start {
            model_call_id: "attempt-0".into(),
        }),
        Ok(ModelEvent::TextStart),
        Ok(ModelEvent::TextDelta("partial ".into())),
        Ok(ModelEvent::ToolCallStart {
            index: 0,
            call_id: "failed-tool".into(),
            name: "Read".into(),
        }),
        Ok(ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"path\":".into(),
        }),
        Err(Error::provider("stream disconnected")),
    ]);
    harness
        .provider
        .push(text_response_with_call_id("attempt-1", "completed"));

    let mut stream = harness
        .start_run(
            "retry-request",
            RunRequestBuilder::user(
                "protocol-failed-conversation",
                "protocol-failed-request",
                "retry-user",
                "retry",
            )
            .build_client_message(),
        )
        .await
        .with_timeout(Duration::from_secs(60));

    let run = stream.collect_until_end().await;
    run.assert_ok();

    let failed_tool_completed = run.interactions.iter().any(|interaction| {
        matches!(
            interaction,
            pb::interaction_update::Message::ToolCallCompleted(completed)
                if completed.call_id == "failed-tool"
                    && completed
                        .tool_call
                        .as_ref()
                        .expect("failed tool completion")
                        .completed_at_ms
                        .is_some()
        )
    });

    assert_eq!(run.text, "partial completed");
    assert!(
        failed_tool_completed,
        "failed attempt must terminate its partial tool card"
    );
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
    let messages = harness
        .store
        .load_current_messages(&ConversationId::new("protocol-failed-conversation"))
        .await
        .unwrap();
    assert!(messages.iter().any(|message| {
        matches!(&message.content, MessageContent::Assistant { text, .. } if text == "completed")
    }));
    assert!(!messages.iter().any(|message| {
        matches!(&message.content, MessageContent::Assistant { text, .. } if text.contains("partial"))
    }));
}

#[tokio::test]
async fn provider_failure_keeps_the_initial_checkpoint_then_returns_structured_error() {
    let harness = TestHarness::new().await;
    harness.provider.push(vec![
        ModelEvent::Start {
            model_call_id: "length-limited".into(),
        },
        ModelEvent::Done(FinishReason::Length),
    ]);

    let mut stream = harness
        .start_run(
            "failed-request",
            RunRequestBuilder::user(
                "failed-conversation",
                "failed-request",
                "failed-user",
                "hello",
            )
            .build_client_message(),
        )
        .await;

    let run = stream.collect_until_end().await;
    let error_json = run.end_json();
    let saw_turn_ended = run
        .interactions
        .iter()
        .any(|interaction| matches!(interaction, pb::interaction_update::Message::TurnEnded(_)));

    assert!(!run.text.contains("Cursor server error"));
    assert_eq!(
        run.checkpoints.len(),
        1,
        "the initial user state is checkpointed"
    );
    assert!(run.checkpoints[0].pending_tool_calls.is_empty());
    assert!(!saw_turn_ended);
    assert_eq!(error_json["error"]["code"], "unavailable");
    let detail = &error_json["error"]["details"][0];
    assert_eq!(detail["type"], "aiserver.v1.ErrorDetails");
    let encoded = detail["value"].as_str().unwrap();
    assert!(!encoded.ends_with('='));
    let decoded = STANDARD_NO_PAD.decode(encoded).unwrap();
    let decoded = ai::ErrorDetails::decode(decoded.as_slice()).unwrap();
    assert_eq!(
        decoded.error,
        ai::error_details::Error::ProviderError as i32
    );
    assert_eq!(decoded.is_expected, Some(true));
    let custom = decoded.details.unwrap();
    assert_eq!(custom.title, "Provider Error");
    assert_eq!(custom.is_retryable, Some(true));
    assert_eq!(custom.should_show_immediate_error, Some(false));
    assert!(stream
        .next_frame_timeout(Duration::from_secs(1))
        .await
        .is_none());

    assert_eq!(
        harness.provider.requests().len(),
        1,
        "Length must not retry"
    );
    let messages = harness
        .store
        .load_current_messages(&ConversationId::new("failed-conversation"))
        .await
        .unwrap();
    assert!(messages.iter().any(|message| message.role == Role::User));
    assert!(!messages.iter().any(|message| {
        matches!(
            &message.content,
            MessageContent::Assistant { text, .. } if text.contains("Cursor server error")
        )
    }));
}

#[tokio::test]
async fn unknown_tool_response_id_is_ignored_and_the_run_continues() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "call-1",
        "Read",
        "{\"path\":\"/tmp/a\"}",
    ));
    harness
        .provider
        .push(text_response_with_call_id("model-call-2", "done"));

    let mut stream = harness
        .start_run(
            "protocol-failed-request",
            RunRequestBuilder::user(
                "protocol-failed-conversation",
                "protocol-failed-request",
                "protocol-failed-user",
                "read it",
            )
            .build_client_message(),
        )
        .await;

    let exec = stream.wait_for_exec(|_| true).await;
    // Unknown bridge ids are ignored; the valid response still completes the tool.
    stream
        .send(pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::ExecClientMessage(
                pb::ExecClientMessage {
                    id: exec.id + 1_000,
                    exec_id: String::new(),
                    message: None,
                    ..Default::default()
                },
            )),
        })
        .await;
    stream.send(read_success(exec.id, "/tmp/a", "value")).await;

    let run = stream.collect_until_end().await;
    let saw_turn_ended = run
        .interactions
        .iter()
        .any(|interaction| matches!(interaction, pb::interaction_update::Message::TurnEnded(_)));

    assert!(saw_turn_ended);
    assert!(!run.text.contains("unknown tool result"));
    assert!(!run.text.contains("protocol error"));
    run.assert_ok();
    assert!(stream
        .next_frame_timeout(Duration::from_secs(1))
        .await
        .is_none());

    let (status, failure_summary): (String, Option<String>) =
        sqlx::query_as("SELECT status, failure_summary FROM runs WHERE cursor_request_id = ?")
            .bind("protocol-failed-request")
            .fetch_one(harness.store.pool())
            .await
            .unwrap();
    assert_eq!(status, "completed");
    assert_eq!(failure_summary, None);
}
