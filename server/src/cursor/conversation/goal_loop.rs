//! Drives goal continuations inside an open Cursor turn.

use crate::cursor::{
    goal::{ClientGoal, GoalHandle, STATUS_ACTIVE},
    protocol::proto::agent::v1 as pb,
};

use super::actor::ConversationActor;

pub(super) const CONTINUATION_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

impl ConversationActor {
    /// Keeps an active goal moving inside the turn that is already open. Cursor
    /// only schedules a continuation once it has observed the turn end, so a stale
    /// or lost composer cache used to stall the goal; owning the loop here makes
    /// the goal independent of that cache. Returns whether a generation started.
    pub(super) async fn continue_goal(&mut self) -> bool {
        let Some(previous) = self.current.as_ref() else {
            return false;
        };
        // Goal continuation belongs to the root conversation; a subagent turn ends
        // so it can report its result back to the parent.
        if self.handle.parent().is_some() || !self.handle.accepting_appends() {
            return false;
        }
        let goal = previous.goal.clone();
        let Some(state) = goal.snapshot() else {
            return false;
        };
        if state.status != STATUS_ACTIVE {
            return false;
        }
        let conversation_id = previous
            .request
            .conversation_id
            .clone()
            .filter(|id| !id.is_empty());
        if let Some(conversation_id) = conversation_id.as_deref() {
            // Cursor owns goal edits, pause/resume, and clearing. It flushes them
            // to its cache immediately, so adopt them before extending the turn.
            let client = self
                .dependencies
                .composer_goals
                .read_goal(conversation_id, goal.created_at_ms().unwrap_or(0))
                .await;
            match client {
                ClientGoal::Cleared => {
                    goal.clear(crate::cursor::tools::runtime::now_ms());
                    tracing::info!(
                        conversation_id,
                        goal_id = %state.goal_id,
                        "client cleared the goal; ending the turn"
                    );
                    return false;
                }
                ClientGoal::Present(client)
                    if !goal.adopt(&client, crate::cursor::tools::runtime::now_ms()) =>
                {
                    tracing::info!(
                        conversation_id,
                        goal_id = %client.goal_id,
                        status = client.status,
                        "client goal is no longer active; ending the turn"
                    );
                    return false;
                }
                _ => {}
            }
        }
        let Some(state) = goal.snapshot() else {
            return false;
        };
        tracing::info!(
            conversation_id = conversation_id.as_deref().unwrap_or_default(),
            goal_id = %state.goal_id,
            continuation_count = state.continuation_count,
            "continuing the active goal inside the open turn"
        );
        let conversation_action = pb::ConversationAction {
            action: Some(pb::conversation_action::Action::GoalContinuationAction(
                pb::GoalContinuationAction {},
            )),
            ..Default::default()
        };
        self.start_goal_continuation(conversation_action, goal)
            .await;
        true
    }

    /// Starts a continuation generation on the open transport. Cursor's
    /// `GoalContinuationAction` and the Run loop's own continuation share this so
    /// the two entry points cannot drift.
    pub(super) async fn start_goal_continuation(
        &mut self,
        conversation_action: pb::ConversationAction,
        goal: GoalHandle,
    ) {
        let Some(previous) = self.current.as_ref() else {
            return;
        };
        let published = previous.published.lock().clone();
        let mut request = previous.request.clone();
        request.action = Some(conversation_action);
        // Extend the turn from the state the client last received. Reusing the
        // request that opened the previous turn would hydrate a stale history and
        // import it as the conversation head, dropping the turn's own messages.
        match published.or_else(|| request.conversation_state.clone()) {
            Some(mut state) => {
                state.goal_state = goal.snapshot();
                request.conversation_state = Some(state);
            }
            None => {
                request.conversation_state = Some(pb::ConversationStateStructure {
                    goal_state: goal.snapshot(),
                    ..Default::default()
                });
            }
        }
        request.pre_fetched_blobs.clear();
        self.start_generation(request, Some(goal)).await;
    }
}
