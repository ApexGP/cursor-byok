//! Verifies registry shutdown, client heartbeats, runtime cancellation, and subagent cancellation.

use std::time::Duration;

use cursor_server::cursor::protocol::proto::agent::v1 as pb;

use crate::support::{text_response_with_call_id, tool_call_response, ServerFrame, TestHarness};

use super::{client_run_for, runtime_cancel_action, runtime_cancel_subagent, subagent_aborted};

#[tokio::test]
async fn registry_shutdown_cancels_runs_and_closes_run_sse_outputs() {
    let harness = TestHarness::new().await;
    let mut driver = harness.open_stream("active-run").await;

    harness.shutdown().await;

    let Some(ServerFrame::EndStream(payload)) = driver.next_frame().await else {
        panic!("expected canceled EndStream");
    };
    let payload: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(payload["error"]["code"], "canceled");
    assert!(driver.next_frame().await.is_none());
}

#[tokio::test]
async fn client_heartbeat_returns_a_server_protocol_heartbeat() {
    let harness = TestHarness::new().await;
    let mut driver = harness
        .open_stream("heartbeat-run")
        .await
        .with_timeout(Duration::from_secs(1));

    cursor_server::api::cursor::bidi::append(
        &harness.registry,
        cursor_server::api::cursor::bidi::DecodedAppend {
            request_id: "heartbeat-run".into(),
            // A transport heartbeat must not wait for missing application messages.
            seqno: 1,
            payload_len: 0,
            message: pb::AgentClientMessage {
                message: Some(pb::agent_client_message::Message::ClientHeartbeat(
                    pb::ClientHeartbeat {},
                )),
            },
        },
        None,
    )
    .await
    .unwrap();

    let message = driver.next_message().await;
    assert!(matches!(
        message.message,
        Some(pb::agent_server_message::Message::InteractionUpdate(
            pb::InteractionUpdate {
                message: Some(pb::interaction_update::Message::Heartbeat(_)),
            }
        ))
    ));

    harness.shutdown().await;
}

#[tokio::test]
async fn runtime_cancel_action_aborts_active_exec_before_canceled_end_stream() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "call-1",
        "Read",
        "{\"path\":\"/tmp/a\"}",
    ));
    let mut driver = harness
        .start_run(
            "cancel-request",
            client_run_for("cancel-request", "cancel-conversation"),
        )
        .await;

    let exec_id = driver.wait_for_exec(|_| true).await.id;
    driver.send(runtime_cancel_action()).await;

    let run = driver.collect_until_end().await;
    let json = run.end_json();
    assert_eq!(json["error"]["code"], "canceled");

    let mut saw_abort = false;
    for message in &run.messages {
        if let Some(pb::agent_server_message::Message::ExecServerControlMessage(control)) =
            &message.message
        {
            let Some(pb::exec_server_control_message::Message::Abort(abort)) = &control.message
            else {
                panic!("expected ExecServerAbort");
            };
            assert_eq!(abort.id, exec_id);
            saw_abort = true;
        }
    }
    assert!(saw_abort, "ExecServerAbort must precede canceled EndStream");
    assert!(driver.next_frame().await.is_none());
}

#[tokio::test]
async fn cancel_subagent_action_aborts_the_target_task_and_keeps_the_parent_running() {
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
    harness.provider.push(text_response_with_call_id(
        "continued",
        "continued after subagent cancellation",
    ));
    let mut driver = harness
        .start_run(
            "cancel-subagent-request",
            client_run_for("cancel-subagent-request", "cancel-subagent-conversation"),
        )
        .await;

    let exec = driver
        .wait_for_exec(|exec| {
            matches!(
                exec.message,
                Some(pb::exec_server_message::Message::SubagentArgs(_))
            )
        })
        .await;
    let exec_id = exec.id;
    let Some(pb::exec_server_message::Message::SubagentArgs(args)) = exec.message else {
        unreachable!();
    };
    assert_eq!(args.tool_call_id, "task-call");

    driver.send(runtime_cancel_subagent("task-call")).await;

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

    driver.send(subagent_aborted(exec_id)).await;

    let run = driver.collect_until_end().await;
    run.assert_ok();
    assert!(run.text.contains("continued after subagent cancellation"));
    assert_eq!(harness.provider.requests().len(), 2);
}
