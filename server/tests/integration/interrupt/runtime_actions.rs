//! Verifies queued user messages, runtime user interruptions, empty tool arguments, and ignored actions.

use std::time::Duration;

use cursor_server::cursor::{protocol::proto::agent::v1 as pb, TransportCommand};

use crate::support::{kv_ack, text_response, tool_call_response, ServerFrame, TestHarness};

use super::{client_run_for, runtime_unsupported_action, runtime_user_message};

#[tokio::test]
async fn queued_user_message_after_turn_ended_starts_the_next_turn() {
    let harness = TestHarness::new().await;
    harness.provider.push(text_response("first turn"));
    harness.provider.push(text_response("queued turn"));
    let mut driver = harness
        .start_run(
            "queued-after-turn",
            client_run_for("queued-after-turn", "queued-after-turn-conversation"),
        )
        .await;

    driver.wait_for_turn_ended().await;
    driver.assert_stays_open(Duration::from_millis(100)).await;

    let mut seqno = driver.next_seqno();
    cursor_server::api::cursor::bidi::append(
        &harness.registry,
        cursor_server::api::cursor::bidi::DecodedAppend {
            request_id: "queued-after-turn".into(),
            seqno,
            payload_len: 0,
            message: runtime_user_message(),
        },
        None,
    )
    .await
    .unwrap();
    seqno += 1;

    let mut text = String::new();
    let handle = driver.handle().clone();
    loop {
        match driver
            .next_frame()
            .await
            .expect("queued turn closed without EndStream")
        {
            ServerFrame::EndStream(payload) => {
                assert_eq!(payload.as_ref(), b"{}");
                break;
            }
            ServerFrame::Message(message) => match message.message {
                Some(pb::agent_server_message::Message::InteractionUpdate(
                    pb::InteractionUpdate {
                        message: Some(pb::interaction_update::Message::TextDelta(delta)),
                    },
                )) => {
                    text.push_str(&delta.text);
                }
                Some(pb::agent_server_message::Message::KvServerMessage(pb::KvServerMessage {
                    id,
                    message: Some(pb::kv_server_message::Message::SetBlobArgs(_)),
                    ..
                })) => {
                    handle
                        .command(TransportCommand::Append {
                            seqno,
                            message: Box::new(kv_ack(id)),
                        })
                        .await
                        .unwrap();
                    seqno += 1;
                }
                _ => {}
            },
        }
    }

    assert!(text.contains("queued turn"));
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        &requests[1].history[..requests[0].history.len()],
        requests[0].history.as_slice(),
        "queued continuation must preserve the first provider request as a prefix"
    );
    let history = serde_json::to_string(&requests[1].history).unwrap();
    assert!(history.contains("queued follow-up"));
}

#[tokio::test]
async fn runtime_user_message_action_interrupts_and_continues_with_new_message() {
    let harness = TestHarness::new().await;
    harness.provider.push_pending();
    harness
        .provider
        .push(text_response("continued after user interruption"));
    let mut driver = harness
        .start_run(
            "user-message-request",
            client_run_for("user-message-request", "user-message-conversation"),
        )
        .await;

    driver.pump_until_requests(&harness.provider, 1).await;
    driver.send(runtime_user_message()).await;

    let run = driver.collect_until_end().await;
    run.assert_ok();
    assert!(run.text.contains("continued after user interruption"));
    assert_eq!(harness.provider.requests().len(), 2);
    let history = serde_json::to_string(&harness.provider.requests()[1].history).unwrap();
    assert!(history.contains("queued follow-up"));
}

#[tokio::test]
async fn runtime_user_message_reports_delivered_and_appended() {
    // A runtime user message is queued into `pending_injections` under a
    // `user-message:{id}` key, but the commit correlation only handled the
    // `inject-context:` prefix, so the entry was never cleared: the client
    // never saw Delivered/UserMessageAppended and every later tool round was
    // detached (a hang). This asserts the full delivery sequence.
    let harness = TestHarness::new().await;
    harness.provider.push_pending();
    harness
        .provider
        .push(text_response("continued after user interruption"));
    let mut driver = harness
        .start_run(
            "user-message-events-request",
            client_run_for(
                "user-message-events-request",
                "user-message-events-conversation",
            ),
        )
        .await;

    driver.pump_until_requests(&harness.provider, 1).await;
    driver.send(runtime_user_message()).await;

    let run = driver.collect_until_end().await;
    run.assert_ok();

    let mut protocol_events = Vec::new();
    for interaction in &run.interactions {
        match interaction {
            pb::interaction_update::Message::ContextInjectionState(update) => {
                assert_eq!(update.injection_id, "user-message:queued-user");
                match update.state.as_ref().and_then(|state| state.state.as_ref()) {
                    Some(pb::context_injection_state::State::Queued(_)) => {
                        protocol_events.push("queued");
                    }
                    Some(pb::context_injection_state::State::Delivered(delivered)) => {
                        assert!(!delivered.delivery_batch_id.is_empty());
                        assert!(delivered.delivered_at_ms > 0);
                        protocol_events.push("delivered");
                    }
                    _ => {}
                }
            }
            pb::interaction_update::Message::UserMessageAppended(update) => {
                let user = update.user_message.as_ref().expect("appended user message");
                assert_eq!(user.message_id, "queued-user");
                assert_eq!(user.text, "queued follow-up");
                protocol_events.push("user_message_appended");
            }
            pb::interaction_update::Message::TextDelta(update)
                if update.text.contains("continued after user interruption") =>
            {
                protocol_events.push("continued_output");
            }
            _ => {}
        }
    }

    assert_eq!(
        protocol_events,
        [
            "queued",
            "delivered",
            "user_message_appended",
            "continued_output"
        ]
    );
}

#[tokio::test]
async fn tool_call_with_empty_arguments_does_not_fail_the_run() {
    // A tool call that carries no arguments streams no argument text. Parsing it
    // as JSON must yield an empty object (as the model cycle already does), not
    // fail the run with `EOF while parsing a value`.
    let harness = TestHarness::new().await;
    harness
        .provider
        .push(tool_call_response("call-1", "UpdateCurrentStep", ""));
    harness
        .provider
        .push(text_response("done after empty-argument tool"));
    let mut driver = harness
        .start_run(
            "empty-args-request",
            client_run_for("empty-args-request", "empty-args-conversation"),
        )
        .await;

    let run = driver.collect_until_end().await;
    run.assert_ok();
    assert!(run.text.contains("done after empty-argument tool"));
    assert_eq!(harness.provider.requests().len(), 2);
}

#[tokio::test]
async fn unsupported_runtime_action_is_ignored_without_failing_the_active_run() {
    let harness = TestHarness::new().await;
    let release = harness
        .provider
        .push_gated(text_response("active run completed"));
    let mut driver = harness
        .start_run(
            "unsupported-action-request",
            client_run_for(
                "unsupported-action-request",
                "unsupported-action-conversation",
            ),
        )
        .await;

    driver.pump_until_requests(&harness.provider, 1).await;
    driver.send(runtime_unsupported_action()).await;
    driver.assert_stays_open(Duration::from_millis(20)).await;
    release.notify_one();

    driver.drain_success().await;
    assert_eq!(harness.provider.requests().len(), 1);
}
