//! Owns durable goal state transitions and continuation prompting.
pub mod continuation;
mod handle;

use std::{future::Future, pin::Pin};

use crate::cursor::protocol::proto::agent::v1 as pb;

pub use handle::{
    goal_id, Continuation, GoalHandle, STATUS_ACTIVE, STATUS_CLEARED, STATUS_COMPLETE,
    STATUS_PAUSED,
};

/// What Cursor's composer cache says about the goal of a conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientGoal {
    /// The cache is missing, unreadable, or older than the goal we hold.
    Unknown,
    /// The composer applied a newer checkpoint and no longer carries a goal.
    Cleared,
    Present(pb::GoalState),
}

/// Reads the persisted goal state for a conversation from Cursor's composer
/// cache without coupling `cursor` to `local_app`.
pub trait ComposerGoalReader: Send + Sync {
    fn read_goal(
        &self,
        conversation_id: &str,
        goal_since_ms: u64,
    ) -> Pin<Box<dyn Future<Output = ClientGoal> + Send + '_>>;
}

/// Default reader used when no local Cursor application integration is wired.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopComposerGoalReader;

impl ComposerGoalReader for NoopComposerGoalReader {
    fn read_goal(
        &self,
        _conversation_id: &str,
        _goal_since_ms: u64,
    ) -> Pin<Box<dyn Future<Output = ClientGoal> + Send + '_>> {
        Box::pin(async { ClientGoal::Unknown })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn noop_reader_always_returns_unknown_behind_trait_object() {
        let reader: Arc<dyn ComposerGoalReader> = Arc::new(NoopComposerGoalReader);
        assert_eq!(
            reader.read_goal("conversation-1", 0).await,
            ClientGoal::Unknown
        );
        assert_eq!(
            reader.read_goal("conversation-2", 1_700_000_000_000).await,
            ClientGoal::Unknown
        );
    }
}
