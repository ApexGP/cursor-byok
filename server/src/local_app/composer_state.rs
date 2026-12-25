//! Reads Cursor's persisted composer goal state and plans repairs for
//! interrupted generations.
//!
//! Cursor sets `chatGenerationUUID` when a run starts and clears it when the
//! run settles. A dropped stream or a shutdown mid-run leaves the sentinel
//! persisted next to a non-generating status, and Cursor's idle goal
//! reconciliation refuses to continue an active goal while the sentinel is
//! set. `plan_interrupted_generation_repairs` computes the `cursorDiskKV`
//! updates so `catalog_sync` can commit them inside the same backup and
//! transaction as catalog/config sync while Cursor is stopped.

use std::{future::Future, path::Path, pin::Pin, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use prost::Message;
use serde_json::Value;

use crate::cursor::{
    goal::{ClientGoal, ComposerGoalReader},
    protocol::proto::agent::v1 as pb,
};

use super::state_db::{CursorStateDb, COMPOSER_PREFIX};

/// Goal read-back happens inside a Run, so it must never stall the turn.
const READ_BUSY_TIMEOUT: Duration = Duration::from_millis(250);

/// Local `ComposerGoalReader` backed by a read-only `CursorStateDb` connection.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalComposerGoalReader;

impl ComposerGoalReader for LocalComposerGoalReader {
    fn read_goal(
        &self,
        conversation_id: &str,
        goal_since_ms: u64,
    ) -> Pin<Box<dyn Future<Output = ClientGoal> + Send + '_>> {
        let conversation_id = conversation_id.to_owned();
        Box::pin(async move { read_goal(&conversation_id, goal_since_ms).await })
    }
}

/// Reads the goal Cursor persisted for `conversation_id`. Cursor flushes goal
/// mutations (edit, pause, resume, clear) immediately, so this is how the Run
/// loop learns about them while a goal turn stays open. `goal_since_ms` is the
/// goal's creation time: a cache older than that has not seen this goal yet.
pub(crate) async fn read_goal(conversation_id: &str, goal_since_ms: u64) -> ClientGoal {
    let Ok(path) = super::paths::state_db_path() else {
        return ClientGoal::Unknown;
    };
    read_goal_at(&path, conversation_id, goal_since_ms).await
}

pub(crate) async fn read_goal_at(
    path: &Path,
    conversation_id: &str,
    goal_since_ms: u64,
) -> ClientGoal {
    let Ok(mut db) = CursorStateDb::open_read_only(path, READ_BUSY_TIMEOUT).await else {
        return ClientGoal::Unknown;
    };
    let key = format!("{COMPOSER_PREFIX}{conversation_id}");
    let Ok(Some(text)) = db.get_cursor_disk_kv(&key).await else {
        return ClientGoal::Unknown;
    };
    parse_goal(&text, goal_since_ms)
}

/// Decodes `composerData` JSON into the goal it caches.
fn parse_goal(text: &str, goal_since_ms: u64) -> ClientGoal {
    let Ok(composer) = serde_json::from_str::<Value>(text) else {
        return ClientGoal::Unknown;
    };
    let applied_at = composer
        .get("conversationCheckpointLastUpdatedAt")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    if applied_at == 0 || applied_at < goal_since_ms {
        return ClientGoal::Unknown;
    }
    let Some(state) = composer.get("conversationState").and_then(Value::as_str) else {
        return ClientGoal::Unknown;
    };
    let Some(encoded) = state.strip_prefix('~') else {
        return ClientGoal::Unknown;
    };
    let Ok(bytes) = STANDARD.decode(encoded) else {
        return ClientGoal::Unknown;
    };
    let Ok(state) = pb::ConversationStateStructure::decode(bytes.as_slice()) else {
        return ClientGoal::Unknown;
    };
    match state.goal_state {
        Some(goal) => ClientGoal::Present(goal),
        None => ClientGoal::Cleared,
    }
}

/// Pure planner that clears `chatGenerationUUID` from every finished composer
/// row in `rows`. Returns `(key, updated_json)` pairs ready to stage on a
/// `StateDbWriteSession`.
pub(crate) fn plan_interrupted_generation_repairs(
    rows: &[(String, String)],
) -> Vec<(String, String)> {
    let mut pending = Vec::new();
    for (key, text) in rows {
        let Ok(mut composer) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let Some(composer) = composer.as_object_mut() else {
            continue;
        };
        if !generation_finished(composer) {
            continue;
        }
        if composer.remove("chatGenerationUUID").is_none() {
            continue;
        }
        if let Ok(serialized) = serde_json::to_string(&*composer) {
            pending.push((key.clone(), serialized));
        }
    }
    pending
}

/// Mirrors Cursor's own invariant: a run is over once the composer stopped
/// generating and no conversation action manager still owns the stream.
fn generation_finished(composer: &serde_json::Map<String, Value>) -> bool {
    composer.get("status").and_then(Value::as_str) != Some("generating")
        && composer
            .get("conversationActionManager")
            .is_none_or(Value::is_null)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::Result;

    use super::{
        super::state_db::{
            backup_path,
            test_helpers::{create_empty_db, read_cursor_disk_kv, seed_cursor_disk_kv},
            BACKUP_EXTENSION,
        },
        *,
    };

    async fn seed(path: &Path, composers: &[(&str, Value)]) {
        let serialized = composers
            .iter()
            .map(|(key, value)| (*key, value.to_string()))
            .collect::<Vec<_>>();
        let borrowed = serialized
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect::<Vec<_>>();
        seed_cursor_disk_kv(path, &borrowed).await;
    }

    async fn read(path: &Path, key: &str) -> Value {
        serde_json::from_str(&read_cursor_disk_kv(path, key).await).unwrap()
    }

    async fn repair_interrupted_generations(path: &Path) -> Result<usize> {
        let mut session = CursorStateDb::write_session(path, false).await?;
        let rows = session
            .list_cursor_disk_kv_by_prefix(COMPOSER_PREFIX)
            .await?;
        let pending = plan_interrupted_generation_repairs(&rows);
        let count = pending.len();
        for (key, value) in pending {
            session.stage_cursor_disk_kv_update(key, value);
        }
        session.commit().await?;
        Ok(count)
    }

    #[tokio::test]
    async fn clears_the_sentinel_only_for_finished_composers() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            &[
                (
                    "composerData:finished",
                    serde_json::json!({
                        "status": "completed",
                        "chatGenerationUUID": "run-1",
                        "title": "keep me"
                    }),
                ),
                (
                    "composerData:aborted",
                    serde_json::json!({"status": "aborted", "chatGenerationUUID": "run-2"}),
                ),
                (
                    "composerData:running",
                    serde_json::json!({"status": "generating", "chatGenerationUUID": "run-3"}),
                ),
                (
                    "composerData:managed",
                    serde_json::json!({
                        "status": "completed",
                        "chatGenerationUUID": "run-4",
                        "conversationActionManager": {"generationUUID": "run-4"}
                    }),
                ),
                (
                    "composerData:clean",
                    serde_json::json!({"status": "completed"}),
                ),
            ],
        )
        .await;

        assert_eq!(repair_interrupted_generations(&path).await.unwrap(), 2);

        for key in ["composerData:finished", "composerData:aborted"] {
            assert!(read(&path, key).await.get("chatGenerationUUID").is_none());
        }
        assert_eq!(
            read(&path, "composerData:running").await["chatGenerationUUID"],
            "run-3"
        );
        assert_eq!(
            read(&path, "composerData:managed").await["chatGenerationUUID"],
            "run-4"
        );
        assert!(read(&path, "composerData:clean")
            .await
            .get("chatGenerationUUID")
            .is_none());

        let backup = path.with_extension(BACKUP_EXTENSION);
        assert!(backup.exists(), "the pre-repair store must be backed up");
        let original = read(&backup, "composerData:finished").await;
        assert_eq!(original["chatGenerationUUID"], "run-1");
        assert_eq!(
            read(&path, "composerData:finished").await["title"],
            "keep me",
            "unknown composer fields survive the JSON round-trip"
        );
    }

    #[tokio::test]
    async fn skips_stores_without_the_composer_table() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        create_empty_db(&path).await;

        assert_eq!(repair_interrupted_generations(&path).await.unwrap(), 0);
        assert!(!backup_path(&path).exists());
    }

    #[tokio::test]
    async fn a_clean_store_is_not_backed_up() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            &[(
                "composerData:clean",
                serde_json::json!({"status": "completed"}),
            )],
        )
        .await;

        assert_eq!(repair_interrupted_generations(&path).await.unwrap(), 0);
        assert!(!backup_path(&path).exists());
    }

    #[tokio::test]
    async fn a_failed_backup_leaves_the_store_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            &[(
                "composerData:finished",
                serde_json::json!({"status": "completed", "chatGenerationUUID": "run-1"}),
            )],
        )
        .await;
        std::fs::create_dir(backup_path(&path)).unwrap();

        assert!(repair_interrupted_generations(&path).await.is_err());
        assert_eq!(
            read(&path, "composerData:finished").await["chatGenerationUUID"],
            "run-1"
        );
    }

    fn composer(goal: Option<pb::GoalState>, applied_at: u64) -> Value {
        let state = pb::ConversationStateStructure {
            goal_state: goal,
            ..Default::default()
        };
        let encoded = STANDARD.encode(state.encode_to_vec());
        serde_json::json!({
            "status": "generating",
            "conversationState": format!("~{encoded}"),
            "conversationCheckpointLastUpdatedAt": applied_at,
        })
    }

    fn goal() -> pb::GoalState {
        pb::GoalState {
            conversation_id: "conversation".into(),
            goal_id: "60ace89a-3eab-525f-8875-7551b64829e3".into(),
            objective: "Ship the feature".into(),
            status: 1,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn reads_the_goal_cursor_persisted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            &[("composerData:conversation", composer(Some(goal()), 2_000))],
        )
        .await;

        match read_goal_at(&path, "conversation", 1_000).await {
            ClientGoal::Present(state) => assert_eq!(state.objective, "Ship the feature"),
            other => panic!("expected a goal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn reports_a_cleared_goal_only_after_the_cache_caught_up() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            &[("composerData:conversation", composer(None, 2_000))],
        )
        .await;

        assert!(matches!(
            read_goal_at(&path, "conversation", 1_000).await,
            ClientGoal::Cleared
        ));
        // The goal is newer than anything Cursor applied: nothing to conclude.
        assert!(matches!(
            read_goal_at(&path, "conversation", 3_000).await,
            ClientGoal::Unknown
        ));
    }

    #[tokio::test]
    async fn unknown_when_the_composer_is_missing_or_unreadable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            &[
                ("composerData:other", composer(Some(goal()), 2_000)),
                (
                    "composerData:broken",
                    serde_json::json!({"conversationState": "not-base64"}),
                ),
            ],
        )
        .await;

        assert!(matches!(
            read_goal_at(&path, "conversation", 1_000).await,
            ClientGoal::Unknown
        ));
        assert!(matches!(
            read_goal_at(&path, "broken", 1_000).await,
            ClientGoal::Unknown
        ));
    }

    #[test]
    fn local_composer_goal_reader_is_object_safe() {
        let reader: Arc<dyn ComposerGoalReader> = Arc::new(LocalComposerGoalReader);
        let _ = reader;
    }
}
