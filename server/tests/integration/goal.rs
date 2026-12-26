//! Verifies CreateGoal/UpdateGoal Tools and goal continuation turns.

use std::time::Duration;

use cursor_server::{
    cursor::{
        goal::{goal_id, STATUS_ACTIVE, STATUS_PAUSED},
        protocol::proto::agent::v1 as pb,
    },
    model::{ContentPart, ProjectedContent},
};

use crate::support::{
    text_response_with_call_id, tool_call_response, CollectedRun, RunRequestBuilder, TestHarness,
};

fn user_request(conversation_id: &str) -> pb::AgentClientMessage {
    RunRequestBuilder::user(
        conversation_id,
        "goal-run",
        "user-message",
        "Create a goal to ship the feature",
    )
    .build_client_message()
}

fn goal_state(conversation_id: &str, idle: u32, continuations: u32) -> pb::GoalState {
    pb::GoalState {
        conversation_id: conversation_id.into(),
        goal_id: goal_id(conversation_id, "goal-call"),
        objective: "Ship the feature".into(),
        status: STATUS_ACTIVE,
        idle_continuations_without_tool_calls: idle,
        active_duration_ms: Some(0),
        last_accrued_at_ms: Some(1_000),
        continuation_count: continuations,
        agent_session_id: None,
        context_tokens_added: None,
    }
}

fn user_request_with_goal(conversation_id: &str, goal: pb::GoalState) -> pb::AgentClientMessage {
    RunRequestBuilder::user(conversation_id, "goal-run", "user-message", "Keep going")
        .conversation_state(pb::ConversationStateStructure {
            mode: Some(pb::AgentMode::Agent as i32),
            goal_state: Some(goal),
            ..Default::default()
        })
        .build_client_message()
}

fn continuation_request(conversation_id: &str, goal: pb::GoalState) -> pb::AgentClientMessage {
    RunRequestBuilder::with_action(
        conversation_id,
        "goal-run",
        pb::conversation_action::Action::GoalContinuationAction(pb::GoalContinuationAction {}),
    )
    .conversation_state(pb::ConversationStateStructure {
        mode: Some(pb::AgentMode::Agent as i32),
        goal_state: Some(goal),
        ..Default::default()
    })
    .build_client_message()
}

async fn run_goal(
    harness: &TestHarness,
    request_id: &str,
    request: pb::AgentClientMessage,
    timeout: Duration,
) -> CollectedRun {
    harness
        .start_run(request_id, request)
        .await
        .with_timeout(timeout)
        .collect_until_end()
        .await
}

#[tokio::test]
async fn a_resumed_goal_keeps_its_counters_and_pauses_on_the_idle_streak() {
    let harness = TestHarness::new().await;
    for _ in 0..3 {
        harness
            .provider
            .push(text_response_with_call_id("model-1", "Working on it."));
    }
    let run = run_goal(
        &harness,
        "goal-restart-request",
        user_request_with_goal("conversation", goal_state("conversation", 1, 5)),
        Duration::from_secs(10),
    )
    .await;
    let goal = run
        .checkpoints
        .into_iter()
        .filter_map(|state| state.goal_state)
        .next_back()
        .expect("checkpoint must contain the resumed goal");

    assert_eq!(goal.status, STATUS_PAUSED);
    assert_eq!(goal.continuation_count, 7);
    assert_eq!(goal.idle_continuations_without_tool_calls, 3);
    assert_eq!(harness.provider.request_count(), 3);
}

#[tokio::test]
async fn create_goal_tool_persists_goal_state_and_renders_its_card() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "goal-call",
        "CreateGoal",
        "{\"objective\":\"Ship the feature\"}",
    ));
    harness
        .provider
        .push(text_response_with_call_id("model-2", "Goal created."));
    // The goal keeps the turn open; three idle continuations pause it.
    for _ in 0..3 {
        harness
            .provider
            .push(text_response_with_call_id("model-1", "Continuing."));
    }
    let run = run_goal(
        &harness,
        "create-goal-request",
        user_request("conversation"),
        Duration::from_secs(10),
    )
    .await;
    let first_goal = run
        .checkpoints
        .into_iter()
        .find_map(|state| state.goal_state);
    let mut rendered_success = false;
    for interaction in run.interactions {
        if let pb::interaction_update::Message::ToolCallCompleted(completed) = interaction {
            if let Some(pb::tool_call::Tool::CreateGoalToolCall(tool)) =
                completed.tool_call.and_then(|call| call.tool)
            {
                rendered_success = matches!(
                    tool.result.and_then(|result| result.result),
                    Some(pb::create_goal_result::Result::Success(_))
                );
            }
        }
    }
    let goal = first_goal.expect("checkpoint must contain the created goal");
    assert_eq!(goal.objective, "Ship the feature");
    assert_eq!(goal.status, STATUS_ACTIVE);
    assert!(rendered_success, "CreateGoal must render a success card");
}

#[tokio::test]
async fn goal_continuation_dispatches_a_simulated_user_turn() {
    let harness = TestHarness::new().await;
    for _ in 0..3 {
        harness
            .provider
            .push(text_response_with_call_id("model-1", "Working on it."));
    }
    let run = run_goal(
        &harness,
        "goal-continuation-request",
        continuation_request("conversation", goal_state("conversation", 0, 0)),
        Duration::from_secs(20),
    )
    .await;
    let goals: Vec<_> = run
        .checkpoints
        .into_iter()
        .filter_map(|state| state.goal_state)
        .collect();
    let requests = harness.provider.requests();
    let continuation_text = requests
        .first()
        .expect("continuation must call the provider")
        .history
        .iter()
        .flat_map(|message| match &message.content {
            ProjectedContent::Parts(parts) => parts.clone(),
            _ => Vec::new(),
        })
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text),
            ContentPart::Image { .. } => None,
        })
        .find(|text| text.contains("<system_notification source=\"goal\">"))
        .expect("provider must see the goal continuation prompt");
    assert!(continuation_text.contains("<objective>\nShip the feature\n</objective>"));
    let first = goals
        .iter()
        .find(|goal| goal.continuation_count == 1)
        .expect("checkpoint must contain the continuation state");
    assert_eq!(first.idle_continuations_without_tool_calls, 1);
    assert_eq!(
        goals.last().expect("final goal state").status,
        STATUS_PAUSED,
        "the loop keeps continuing until the idle streak pauses the goal"
    );
}

#[tokio::test]
async fn three_idle_continuations_pause_the_goal_without_calling_the_model() {
    let harness = TestHarness::new().await;
    let run = run_goal(
        &harness,
        "goal-pause-request",
        continuation_request("conversation", goal_state("conversation", 3, 3)),
        Duration::from_secs(10),
    )
    .await;
    let goal = run
        .checkpoints
        .into_iter()
        .filter_map(|state| state.goal_state)
        .next_back();
    assert!(
        harness.provider.requests().is_empty(),
        "anti-spin pause must not call the model"
    );
    assert_eq!(
        goal.expect("checkpoint must contain the paused goal")
            .status,
        STATUS_PAUSED
    );
}

#[tokio::test]
async fn an_active_goal_continues_without_a_client_action() {
    let harness = TestHarness::new().await;
    harness
        .provider
        .push(text_response_with_call_id("model-1", "Working on it."));
    harness.provider.push(text_response_with_call_id(
        "model-1",
        "Still working on it.",
    ));
    // One user turn carrying an active goal two continuations into its idle
    // streak: the loop continues once, then pauses on the third idle turn.
    let run = run_goal(
        &harness,
        "goal-loop-request",
        user_request_with_goal("conversation", goal_state("conversation", 2, 0)),
        Duration::from_secs(20),
    )
    .await;
    let turns_ended = run
        .interactions
        .iter()
        .filter(|interaction| matches!(interaction, pb::interaction_update::Message::TurnEnded(_)))
        .count();
    let goal = run
        .checkpoints
        .into_iter()
        .filter_map(|state| state.goal_state)
        .next_back();

    let requests = harness.provider.requests();
    assert_eq!(
        requests.len(),
        2,
        "the goal must call the model again without a client continuation action"
    );
    let continuation_prompt = requests[1]
        .history
        .iter()
        .flat_map(|message| match &message.content {
            ProjectedContent::Parts(parts) => parts.clone(),
            _ => Vec::new(),
        })
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text),
            ContentPart::Image { .. } => None,
        })
        .find(|text| text.contains("<system_notification source=\"goal\">"))
        .expect("the second turn must be the goal continuation");
    assert!(continuation_prompt.contains("<objective>\nShip the feature\n</objective>"));
    let second_history = requests[1]
        .history
        .iter()
        .flat_map(|message| match &message.content {
            ProjectedContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Text { text } => Some(text.clone()),
                    ContentPart::Image { .. } => None,
                })
                .collect::<Vec<_>>(),
            ProjectedContent::Assistant { text, .. } => vec![text.clone()],
            ProjectedContent::ToolResult(_) => Vec::new(),
        })
        .collect::<Vec<_>>();
    assert!(
        second_history
            .iter()
            .any(|text| text.contains("Working on it.")),
        "the continuation must keep the previous turn's messages: {second_history:?}"
    );
    assert_eq!(
        turns_ended, 2,
        "each goal turn still reports its own turn end"
    );
    let goal = goal.expect("checkpoint must contain the goal state");
    assert_eq!(goal.status, STATUS_PAUSED);
    assert_eq!(goal.continuation_count, 1);
}
