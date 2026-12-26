//! Verifies user context injection across model cycles, tools, subagents, compaction, and stale targets.

use cursor_server::cursor::protocol::proto::agent::v1 as pb;

use crate::support::{
    read_success, text_response, text_response_with_call_id, text_response_with_usage,
    tool_call_response, ModelFixtureBuilder, RunRequestBuilder, ServerFrame, TestHarness,
};

use super::{client_run_for, runtime_injection_for, subagent_success};

#[tokio::test]
async fn injected_user_context_restarts_only_the_active_model_cycle() {
    let harness = TestHarness::new().await;
    harness.provider.push_pending();
    harness.provider.push(text_response_with_call_id(
        "continued",
        "continued after injection",
    ));
    let mut driver = harness
        .start_run(
            "inject-request",
            client_run_for("inject-request", "inject-conversation"),
        )
        .await;

    driver.pump_until_requests(&harness.provider, 1).await;
    driver
        .send(runtime_injection_for("injection-1", "inject-request"))
        .await;

    let run = driver.collect_until_end().await;
    run.assert_ok();

    let mut protocol_events = Vec::new();
    for interaction in &run.interactions {
        match interaction {
            pb::interaction_update::Message::ContextInjectionState(update) => {
                assert_eq!(update.injection_id, "injection-1");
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
                assert_eq!(user.message_id, "injected-user");
                assert_eq!(user.text, "injected follow-up");
                protocol_events.push("user_message_appended");
            }
            pb::interaction_update::Message::TextDelta(update)
                if update.text.contains("continued after injection") =>
            {
                protocol_events.push("continued_output");
            }
            _ => {}
        }
    }

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    let continued_history = serde_json::to_string(&requests[1].history).unwrap();
    assert!(continued_history.contains("injected follow-up"));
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
async fn injected_user_context_aborts_pending_tools_and_ignores_late_results() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "call-1",
        "Read",
        "{\"path\":\"/tmp/a\"}",
    ));
    let release = harness
        .provider
        .push_gated(text_response("continued after tool interruption"));
    let mut driver = harness
        .start_run(
            "interrupt-tool-request",
            client_run_for("interrupt-tool-request", "interrupt-tool-conversation"),
        )
        .await;

    let exec_id = driver
        .wait_for_exec(|exec| {
            matches!(
                exec.message,
                Some(pb::exec_server_message::Message::ReadArgs(_))
            )
        })
        .await
        .id;
    driver
        .send(runtime_injection_for(
            "tool-injection",
            "interrupt-tool-request",
        ))
        .await;

    loop {
        let message = driver.next_message().await;
        if let Some(pb::agent_server_message::Message::ExecServerControlMessage(
            pb::ExecServerControlMessage {
                message: Some(pb::exec_server_control_message::Message::Abort(abort)),
            },
        )) = message.message
        {
            assert_eq!(abort.id, exec_id);
            break;
        }
    }
    driver.pump_until_requests(&harness.provider, 2).await;

    driver.send(read_success(exec_id, "/tmp/a", "late")).await;
    release.notify_one();

    driver.drain_success().await;

    let requests = harness.provider.requests();
    assert_eq!(
        requests[0].history,
        requests[1].history[..requests[0].history.len()]
    );
    let history = serde_json::to_string(&requests[1].history).unwrap();
    let interrupted = history
        .find("Tool execution was interrupted by a newer user message.")
        .expect("interrupted tool result missing from provider history");
    let injected = history
        .find("injected follow-up")
        .expect("injected message missing from provider history");
    assert!(interrupted < injected);
}

#[tokio::test]
async fn injected_user_context_detaches_subagents_without_cancelling_them() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "task-call",
        "Task",
        &serde_json::json!({
            "description": "Inspect protocol",
            "prompt": "Inspect the protocol",
            "subagent_type": "generalPurpose",
            "run_in_background": false
        })
        .to_string(),
    ));
    let release = harness
        .provider
        .push_gated(text_response("continued while subagent runs"));
    let mut driver = harness
        .start_run(
            "detach-subagent-request",
            client_run_for("detach-subagent-request", "detach-subagent-conversation"),
        )
        .await;

    let exec_id = driver
        .wait_for_exec(|exec| {
            matches!(
                exec.message,
                Some(pb::exec_server_message::Message::SubagentArgs(_))
            )
        })
        .await
        .id;
    driver
        .send(runtime_injection_for(
            "subagent-injection",
            "detach-subagent-request",
        ))
        .await;

    let wait = harness.provider.wait_for_requests(2);
    tokio::pin!(wait);
    loop {
        if harness.provider.request_count() >= 2 {
            break;
        }
        tokio::select! {
            biased;
            () = &mut wait => break,
            frame = driver.next_frame() => {
                match frame.expect("RunSSE closed before root model restarted") {
                    ServerFrame::EndStream(payload) => panic!(
                        "unexpected EndStream before root model restarted: {}",
                        String::from_utf8_lossy(&payload)
                    ),
                    ServerFrame::Message(message) => {
                        assert_task_not_aborted(&message, exec_id);
                        if let Some(pb::agent_server_message::Message::KvServerMessage(
                            pb::KvServerMessage {
                                id,
                                message: Some(pb::kv_server_message::Message::SetBlobArgs(_)),
                                ..
                            },
                        )) = &message.message
                        {
                            driver.ack_kv(*id).await;
                        }
                    }
                }
            }
        }
    }

    driver.send(subagent_success(exec_id)).await;
    release.notify_one();

    let run = driver.collect_until_end().await;
    run.assert_ok();
    for message in &run.messages {
        assert_task_not_aborted(message, exec_id);
    }

    let history = serde_json::to_string(&harness.provider.requests()[1].history).unwrap();
    assert!(history.contains("Tool execution was interrupted by a newer user message."));
    assert!(history.contains("injected follow-up"));
}

#[tokio::test]
async fn injected_user_context_interrupts_automatic_compaction() {
    let harness = TestHarness::new().await;
    let model = harness
        .create_model(
            ModelFixtureBuilder::new("test-model")
                .display_name("Test Model")
                .base_url("https://example.com/v1/chat/completions")
                .use_full_url(true)
                .context_window(100_000)
                .build(),
        )
        .await;
    let seed_answer = "x".repeat(400_000);
    harness
        .provider
        .push(text_response_with_usage(&seed_answer, 1, 1));
    harness.provider.push_pending();
    harness
        .provider
        .push(text_response("continued after compacting injection"));

    let mut seed_driver = harness
        .start_run(
            "seed-request",
            RunRequestBuilder::user(
                "compaction-injection-conversation",
                "seed-request",
                "cancel-user",
                "read",
            )
            .model_id(model.model_hash.as_str())
            .build_client_message(),
        )
        .await;
    let seed_run = seed_driver.collect_until_end().await;
    seed_run.assert_ok();
    assert!(
        seed_run.last_checkpoint().is_some(),
        "Run ended without a checkpoint"
    );

    let mut driver = harness
        .start_run(
            "inject-during-compaction",
            RunRequestBuilder::user(
                "compaction-injection-conversation",
                "inject-during-compaction",
                "compaction-user",
                "read",
            )
            .model_id(model.model_hash.as_str())
            .model_parameter("context", "100000")
            .build_client_message(),
        )
        .await;

    driver.pump_until_requests(&harness.provider, 2).await;
    driver
        .send(runtime_injection_for(
            "compaction-injection",
            "inject-during-compaction",
        ))
        .await;

    let run = driver.collect_until_end().await;
    run.assert_ok();

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[1]
            .prompt
            .instructions
            .starts_with("Summarize the conversation for the next model turn."),
        "second request was not compaction: instructions={:?}, history={:?}",
        requests[1].prompt.instructions,
        requests[1].history
    );
    assert!(!serde_json::to_string(&requests[1].history)
        .unwrap()
        .contains("injected follow-up"));
    assert!(serde_json::to_string(&requests[2].history)
        .unwrap()
        .contains("injected follow-up"));
    assert!(run.text.contains("continued after compacting injection"));
}

#[tokio::test]
async fn stale_context_injection_is_rejected_without_failing_the_active_run() {
    let harness = TestHarness::new().await;
    let release = harness.provider.push_gated(text_response_with_call_id(
        "active-cycle",
        "active run completed",
    ));
    let mut driver = harness
        .start_run(
            "active-request",
            client_run_for("active-request", "stale-injection-conversation"),
        )
        .await;

    driver.pump_until_requests(&harness.provider, 1).await;
    driver
        .send(runtime_injection_for("stale-injection", "replaced-request"))
        .await;
    driver
        .send(runtime_injection_for("stale-injection", "replaced-request"))
        .await;

    let mut rejection_count = 0;
    loop {
        let message = driver.next_message().await;
        if let Some(pb::agent_server_message::Message::InteractionUpdate(pb::InteractionUpdate {
            message: Some(interaction),
        })) = message.message
        {
            if is_stale_injection_rejection(&interaction) {
                rejection_count += 1;
                release.notify_one();
                break;
            }
        }
    }

    let run = driver.collect_until_end().await;
    run.assert_ok();
    for interaction in &run.interactions {
        if is_stale_injection_rejection(interaction) {
            rejection_count += 1;
        }
    }

    assert_eq!(rejection_count, 1);
    assert_eq!(harness.provider.requests().len(), 1);
}

fn assert_task_not_aborted(message: &pb::AgentServerMessage, exec_id: u32) {
    if let Some(pb::agent_server_message::Message::ExecServerControlMessage(
        pb::ExecServerControlMessage {
            message: Some(pb::exec_server_control_message::Message::Abort(abort)),
        },
    )) = &message.message
    {
        assert_ne!(abort.id, exec_id, "Task must not be aborted by injection");
    }
}

fn is_stale_injection_rejection(interaction: &pb::interaction_update::Message) -> bool {
    match interaction {
        pb::interaction_update::Message::ContextInjectionState(
            pb::ContextInjectionStateUpdate {
                injection_id,
                state:
                    Some(pb::ContextInjectionState {
                        state: Some(pb::context_injection_state::State::Rejected(rejected)),
                    }),
            },
        ) if injection_id == "stale-injection" => {
            assert_eq!(
                rejected.reason,
                "InjectContextAction expected run replaced-request, active run is active-request"
            );
            true
        }
        _ => false,
    }
}
