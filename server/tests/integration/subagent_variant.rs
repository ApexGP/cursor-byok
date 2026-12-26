//! Verifies a parent-selected subagent variant reaches the child run without
//! leaking to other models or root runs.

use cursor_server::{
    cursor::{protocol::proto::agent::v1 as pb, TransportCommand, TransportParent},
    model::{ModelConfigInput, ModelLatency},
    provider::ModelEvent,
};
use tokio::task::JoinHandle;

use crate::support::{
    model_parameter, spawn_background_acker, text_response, tool_call_response,
    ModelFixtureBuilder, RunRequestBuilder, TestHarness,
};

fn model_input(model_id: &str, context: u64, effort: &str) -> ModelConfigInput {
    ModelFixtureBuilder::new(model_id)
        .display_name(format!("DS {model_id}"))
        .group_name("byok")
        .api_key("upstream")
        .tooltip_data("test")
        .reasoning_effort(effort)
        .context_window(context)
        .build()
}

fn task_events(call_id: &str) -> Vec<ModelEvent> {
    task_events_with_model(call_id, None)
}

fn task_events_with_model(call_id: &str, model: Option<&str>) -> Vec<ModelEvent> {
    let mut arguments = serde_json::json!({
        "prompt": "do work",
        "description": "work",
        "subagent_type": "generalPurpose",
    });
    if let Some(model) = model {
        arguments["model"] = serde_json::Value::String(model.into());
    }
    tool_call_response(call_id, "Task", &arguments.to_string())
}

fn user_request(
    conversation_id: &str,
    run_id: &str,
    message_id: &str,
    model_id: &str,
) -> RunRequestBuilder {
    RunRequestBuilder::user(conversation_id, run_id, message_id, "do the task")
        .model_id(model_id)
        .default_request_context()
}

async fn start_background_run(
    harness: &TestHarness,
    request_id: &str,
    parent: Option<TransportParent>,
    request: pb::AgentClientMessage,
) -> JoinHandle<()> {
    let handle = harness.registry.get_or_create(request_id).await.unwrap();
    if let Some(parent) = parent {
        handle.set_parent(parent).unwrap();
    }
    let acker = spawn_background_acker(handle.clone());
    handle
        .command(TransportCommand::Append {
            seqno: 0,
            message: Box::new(request),
        })
        .await
        .unwrap();
    acker
}

#[tokio::test]
async fn child_run_uses_parent_selected_variant_and_does_not_leak() {
    let harness = TestHarness::new().await;
    let primary = harness
        .create_model(model_input("upstream-model", 256_000, "high"))
        .await;
    let other = harness
        .create_model(model_input("other-upstream", 128_000, "low"))
        .await;
    let primary_hash = primary.model_hash.clone();
    let other_hash = other.model_hash.clone();

    harness.provider.push(task_events("task-call-1"));
    harness.provider.push(text_response("child done"));
    harness.provider.push(text_response("follow up done"));
    harness.provider.push(text_response("other done"));
    harness.provider.push(text_response("root done"));

    // --- Parent run selects 1M/max/fast through the subagent override. ---
    let mut parent = harness
        .start_run(
            "parent-request",
            user_request("parent-conv", "parent-run", "parent-user", &primary_hash)
                .subagent_model_overrides(vec![pb::SubagentModelOverride {
                    subagent_type: "generalPurpose".into(),
                    selection: Some(pb::subagent_model_override::Selection::Model(
                        pb::RequestedModel {
                            model_id: primary_hash.clone(),
                            parameters: vec![
                                model_parameter("context", "1000000"),
                                model_parameter("effort", "max"),
                                model_parameter("fast", "true"),
                            ],
                            ..Default::default()
                        },
                    )),
                }])
                .build_client_message(),
        )
        .await;
    parent.wait_for_exec(|_| true).await;

    let parent_link = || TransportParent {
        request_id: "parent-request".into(),
        tool_call_id: "task-call-1".into(),
    };

    // --- Child run with the parent tool call id and an EMPTY message id. ---
    let child_acker = start_background_run(
        &harness,
        "child-request",
        Some(parent_link()),
        user_request("child-conv", "child-run", "", &primary_hash).build_client_message(),
    )
    .await;
    harness.provider.wait_for_requests(2).await;
    let first_child = harness.provider.requests()[1].model.clone();
    assert_eq!(first_child.model_id, primary_hash);
    assert_eq!(first_child.context_window_tokens, Some(1_000_000));
    assert_eq!(first_child.reasoning.effort.as_deref(), Some("max"));
    assert!(first_child.reasoning.enabled);
    assert_eq!(first_child.latency, ModelLatency::Fast);

    // --- A later subagent run on another transport keeps the variant. ---
    let follow_up_acker = start_background_run(
        &harness,
        "child-followup-request",
        Some(parent_link()),
        user_request(
            "child-followup-conv",
            "child-run-2",
            "child-user-2",
            &primary_hash,
        )
        .build_client_message(),
    )
    .await;
    harness.provider.wait_for_requests(3).await;
    let follow_up = harness.provider.requests()[2].model.clone();
    assert_eq!(follow_up.context_window_tokens, Some(1_000_000));
    assert_eq!(follow_up.reasoning.effort.as_deref(), Some("max"));
    assert_eq!(follow_up.latency, ModelLatency::Fast);

    // --- A child that selects a DIFFERENT model must not inherit the variant. ---
    let mismatch_acker = start_background_run(
        &harness,
        "mismatch-request",
        Some(parent_link()),
        user_request(
            "mismatch-conv",
            "mismatch-run",
            "mismatch-user",
            &other_hash,
        )
        .build_client_message(),
    )
    .await;
    harness.provider.wait_for_requests(4).await;
    let mismatch_model = harness.provider.requests()[3].model.clone();
    assert_eq!(mismatch_model.model_id, other_hash);
    assert_eq!(mismatch_model.context_window_tokens, Some(128_000));
    assert_eq!(mismatch_model.reasoning.effort.as_deref(), Some("low"));
    assert_eq!(mismatch_model.latency, ModelLatency::Standard);

    // --- A root run (no parent headers) must not inherit any variant. ---
    let root_acker = start_background_run(
        &harness,
        "root-request",
        None,
        user_request("root-conv", "root-run", "root-user", &primary_hash).build_client_message(),
    )
    .await;
    harness.provider.wait_for_requests(5).await;
    let root_model = harness.provider.requests()[4].model.clone();
    assert_eq!(root_model.context_window_tokens, Some(256_000));
    assert_eq!(root_model.reasoning.effort.as_deref(), Some("high"));
    assert_eq!(root_model.latency, ModelLatency::Standard);

    child_acker.abort();
    follow_up_acker.abort();
    mismatch_acker.abort();
    root_acker.abort();
}

#[tokio::test]
async fn explicit_task_model_alias_overrides_the_subagent_type_default() {
    let harness = TestHarness::new().await;
    let qwen = harness
        .create_model(model_input("qwen-upstream", 128_000, "high"))
        .await;
    let deepseek = harness
        .create_model(model_input("deepseek-upstream", 256_000, "max"))
        .await;
    let qwen_hash = qwen.model_hash.clone();
    let deepseek_hash = deepseek.model_hash.clone();

    harness.provider.push(task_events_with_model(
        "task-call-1",
        Some(&qwen.display_name),
    ));

    let mut parent = harness
        .start_run(
            "parent-request",
            user_request("parent-conv", "parent-run", "parent-user", &deepseek_hash)
                .subagent_model_overrides(vec![pb::SubagentModelOverride {
                    subagent_type: "generalPurpose".into(),
                    selection: Some(pb::subagent_model_override::Selection::Model(
                        pb::RequestedModel {
                            model_id: deepseek_hash.clone(),
                            parameters: vec![
                                model_parameter("context", "256000"),
                                model_parameter("effort", "max"),
                            ],
                            ..Default::default()
                        },
                    )),
                }])
                .build_client_message(),
        )
        .await;

    let exec = parent
        .wait_for_exec(|exec| {
            matches!(
                exec.message,
                Some(pb::exec_server_message::Message::SubagentArgs(_))
            )
        })
        .await;
    let Some(pb::exec_server_message::Message::SubagentArgs(args)) = exec.message else {
        unreachable!()
    };
    assert_eq!(args.model_id, qwen_hash);
    assert_ne!(
        args.model_id, deepseek_hash,
        "an explicit Task model must override the subagent_type default"
    );
}
