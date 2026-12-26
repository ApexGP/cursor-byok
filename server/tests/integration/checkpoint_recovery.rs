//! Verifies Conversation recovery and resumable checkpoint state.

use std::collections::HashSet;

use cursor_server::{
    cursor::protocol::proto::agent::v1 as pb,
    model::ToolRoundId,
    store::{BlobEdge, BlobId},
};
use prost::Message;

use crate::support::{
    kv_get_blob, read_success, temp_store, text_response, tool_call_response, RunRequestBuilder,
    ServerFrame, TestHarness,
};

#[tokio::test]
async fn v0_1_5_beta_1_schema_upgrades_to_checkpoints_without_losing_rows() {
    use std::borrow::Cow;

    use sqlx::{
        migrate::Migrator,
        sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };

    static ALL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

    let directory = tempfile::tempdir().unwrap();
    let database_path = directory.path().join("upgrade.db");
    let database_url = format!("sqlite://{}", database_path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&database_path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
    // v0.1.5-beta.1 shipped migrations 0001 through 0004.
    let v0_1_5_beta_1 = Migrator {
        migrations: Cow::Owned(ALL_MIGRATIONS.iter().take(4).cloned().collect()),
        ..Migrator::DEFAULT
    };
    v0_1_5_beta_1.run(&pool).await.unwrap();

    sqlx::query(
        "INSERT INTO conversations(conversation_id, updated_at_ms)
         VALUES ('upgrade-conversation', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO conversation_revisions(
            conversation_id, parent_revision_id, state_digest, created_at_ms
         ) VALUES ('upgrade-conversation', NULL, zeroblob(32), 2)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let revision_id: i64 = sqlx::query_scalar("SELECT last_insert_rowid()")
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE conversations SET current_revision_id = ? WHERE conversation_id = 'upgrade-conversation'",
    )
    .bind(revision_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO messages(
            conversation_id, message_id, role, origin, payload_json, created_at_ms
         ) VALUES ('upgrade-conversation', 'message-1', 'user', 'user', '{}', 3)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revision_messages(revision_id, ordinal, conversation_id, message_id)
         VALUES (?, 0, 'upgrade-conversation', 'message-1')",
    )
    .bind(revision_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO runs(
            run_id, conversation_id, base_revision_id, head_revision_id, run_kind, status,
            created_at_ms, updated_at_ms
         ) VALUES ('upgrade-run', 'upgrade-conversation', ?, ?, 'root', 'completed', 4, 4)",
    )
    .bind(revision_id)
    .bind(revision_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tool_rounds(
            round_id, run_id, base_revision_id, assistant_json, status, created_at_ms, updated_at_ms
         ) VALUES ('upgrade-round', 'upgrade-run', ?, '{}', 'settled', 5, 5)",
    )
    .bind(revision_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tool_round_calls(
            round_id, call_index, call_id, model_call_id, name, arguments_json, status,
            committed_revision_id
         ) VALUES ('upgrade-round', 0, 'upgrade-call', 'model-call', 'Read', '{}', 'completed', ?)",
    )
    .bind(revision_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO input_anchors(conversation_id, input_id, base_revision_id, created_at_ms)
         VALUES ('upgrade-conversation', 'input-1', ?, 6)",
    )
    .bind(revision_id)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let upgraded = cursor_server::store::Store::connect(&database_url)
        .await
        .unwrap();
    let current: i64 = sqlx::query_scalar(
        "SELECT current_checkpoint_id FROM conversations
         WHERE conversation_id = 'upgrade-conversation'",
    )
    .fetch_one(upgraded.pool())
    .await
    .unwrap();
    let linked_messages: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM checkpoint_messages WHERE checkpoint_id = ?")
            .bind(revision_id)
            .fetch_one(upgraded.pool())
            .await
            .unwrap();
    let run_checkpoints: (i64, i64) = sqlx::query_as(
        "SELECT base_checkpoint_id, head_checkpoint_id FROM runs WHERE run_id = 'upgrade-run'",
    )
    .fetch_one(upgraded.pool())
    .await
    .unwrap();
    let round_checkpoint: i64 = sqlx::query_scalar(
        "SELECT base_checkpoint_id FROM tool_rounds WHERE round_id = 'upgrade-round'",
    )
    .fetch_one(upgraded.pool())
    .await
    .unwrap();
    let committed_checkpoint: i64 = sqlx::query_scalar(
        "SELECT committed_checkpoint_id FROM tool_round_calls WHERE call_id = 'upgrade-call'",
    )
    .fetch_one(upgraded.pool())
    .await
    .unwrap();
    let anchor_checkpoint: i64 = sqlx::query_scalar(
        "SELECT base_checkpoint_id FROM input_anchors WHERE input_id = 'input-1'",
    )
    .fetch_one(upgraded.pool())
    .await
    .unwrap();

    assert_eq!(current, revision_id);
    assert_eq!(linked_messages, 1);
    assert_eq!(run_checkpoints, (revision_id, revision_id));
    assert_eq!(round_checkpoint, revision_id);
    assert_eq!(committed_checkpoint, revision_id);
    assert_eq!(anchor_checkpoint, revision_id);
}

#[tokio::test]
async fn checkpoint_dependencies_are_content_addressed_without_a_persistent_stream_outbox() {
    let (_directory, store) = temp_store().await;
    let child = store.put_blob(b"message", &[]).await.unwrap();
    let root = store
        .put_blob(
            b"checkpoint",
            &[BlobEdge {
                child: child.clone(),
                field_name: "turns[0]".into(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(root, BlobId::digest(b"checkpoint"));
    assert_eq!(store.get_blob(&child).await.unwrap().unwrap(), b"message");
    let closure = store
        .blob_closure(std::slice::from_ref(&root))
        .await
        .unwrap();
    assert!(closure.contains(&root));
    assert!(closure.contains(&child));

    let outbox: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'outbox'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(outbox, 0);
}

#[tokio::test]
async fn eligible_pending_checkpoint_resumes_tools_before_the_next_model_call() {
    let harness = TestHarness::new().await;
    harness.provider.push(tool_call_response(
        "read-1",
        "Read",
        "{\"path\":\"/tmp/a\"}",
    ));
    harness.provider.push(text_response("resumed"));

    let mut first = harness
        .start_run(
            "first-run",
            RunRequestBuilder::user("conversation", "first-run", "user-1", "read")
                .build_client_message(),
        )
        .await;
    let mut sent_blob_ids = HashSet::new();
    let staged = loop {
        let server = first.next_message().await;
        match server.message {
            Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                if let Some(pb::kv_server_message::Message::SetBlobArgs(args)) = kv.message {
                    sent_blob_ids.insert(args.blob_id);
                }
            }
            Some(pb::agent_server_message::Message::ConversationCheckpointUpdate(state))
                if state.pending_tool_calls.len() == 1 =>
            {
                break state;
            }
            _ => {}
        }
    };
    assert!(
        !sent_blob_ids.contains(
            BlobId::digest(&staged.encode_to_vec())
                .as_bytes()
                .as_slice()
        ),
        "ConversationStateStructure is inline and must not be sent as a Blob"
    );
    let staged_started_at_ms =
        serde_json::from_str::<serde_json::Value>(staged.pending_tool_calls.first().unwrap())
            .unwrap()["providerOptions"]["cursor"]["pendingToolCallStartedAtMs"]
            .as_u64()
            .unwrap();
    assert_eq!(harness.provider.request_count(), 1);
    first.handle().disconnect().await;

    let mut resumed = harness
        .start_run("resumed-run", resume_request(staged.clone()))
        .await;
    let mut resumed_checkpoints = Vec::new();
    let mut resumed_set_blob_ids = HashSet::new();
    let exec_id = loop {
        let server = resumed.next_message().await;
        match server.message {
            Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                if let Some(pb::kv_server_message::Message::SetBlobArgs(args)) = kv.message {
                    resumed_set_blob_ids.insert(args.blob_id);
                }
            }
            Some(pb::agent_server_message::Message::ConversationCheckpointUpdate(state)) => {
                resumed_checkpoints.push(state);
            }
            Some(pb::agent_server_message::Message::ExecServerMessage(exec)) => break exec.id,
            _ => {}
        }
    };
    assert_eq!(
        harness.provider.request_count(),
        1,
        "resume must execute the pending batch before calling the model"
    );
    let resumed_run_id = harness
        .store
        .active_run_for_cursor_request("resumed-run")
        .await
        .unwrap()
        .unwrap();
    let resumed_round = harness
        .store
        .tool_round(&ToolRoundId::new(format!(
            "{}:round:resume",
            resumed_run_id.as_str()
        )))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed_round.created_at_ms, staged_started_at_ms);
    resumed.send(read_success(exec_id, "/tmp/a", "value")).await;

    let mut saw_settled_barrier_blob = false;
    let mut saw_settled_checkpoint = false;
    loop {
        match resumed
            .next_frame()
            .await
            .expect("RunSSE closed before EndStream")
        {
            ServerFrame::EndStream(_) => break,
            ServerFrame::Message(server) => match server.message {
                Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                    if let Some(pb::kv_server_message::Message::SetBlobArgs(args)) = &kv.message {
                        resumed_set_blob_ids.insert(args.blob_id.clone());
                    }
                    if !saw_settled_barrier_blob {
                        assert_eq!(
                            harness.provider.request_count(),
                            1,
                            "the next model call must wait for the settled Blob barrier"
                        );
                        saw_settled_barrier_blob = true;
                    }
                    resumed.ack_kv(kv.id).await;
                }
                Some(pb::agent_server_message::Message::ConversationCheckpointUpdate(state)) => {
                    if state.pending_tool_calls.is_empty() {
                        saw_settled_checkpoint = true;
                    }
                    resumed_checkpoints.push(state);
                }
                Some(pb::agent_server_message::Message::InteractionUpdate(update))
                    if matches!(
                        update.message,
                        Some(pb::interaction_update::Message::TextDelta(_))
                    ) =>
                {
                    assert!(
                        saw_settled_checkpoint,
                        "the next model round must not become visible before settled checkpoint"
                    );
                }
                _ => {}
            },
        }
    }
    assert!(saw_settled_barrier_blob);
    assert!(saw_settled_checkpoint);
    assert!(staged
        .root_prompt_messages_json
        .iter()
        .all(|id| !resumed_set_blob_ids.contains(id)));
    assert_eq!(harness.provider.request_count(), 2);
    assert!(resumed_checkpoints
        .last()
        .unwrap()
        .read_paths
        .iter()
        .any(|path| path == "/tmp/a"));

    let mut previous_steps = Vec::new();
    let mut saw_completed_read = false;
    for state in resumed_checkpoints {
        let Some(turn_id) = state.turns.last() else {
            continue;
        };
        let turn = pb::ConversationTurnStructure::decode(
            harness
                .store
                .get_blob(&BlobId::from_bytes(turn_id).unwrap())
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
        )
        .unwrap();
        let pb::conversation_turn_structure::Turn::AgentConversationTurn(turn) = turn.turn.unwrap()
        else {
            panic!("expected agent turn");
        };
        assert!(turn.steps.len() >= previous_steps.len());
        assert_eq!(
            previous_steps,
            turn.steps[..previous_steps.len()],
            "published Step BlobIDs must be an immutable prefix"
        );
        previous_steps = turn.steps.clone();
        for step_id in &turn.steps {
            let step = pb::ConversationStep::decode(
                harness
                    .store
                    .get_blob(&BlobId::from_bytes(step_id).unwrap())
                    .await
                    .unwrap()
                    .unwrap()
                    .as_slice(),
            )
            .unwrap();
            if let Some(pb::conversation_step::Message::ToolCall(call)) = step.message {
                if call.tool_call_id.as_deref() == Some("read-1") {
                    assert!(call.started_at_ms.is_some());
                    assert!(call.completed_at_ms.is_some());
                    saw_completed_read = true;
                }
            }
        }
    }
    assert!(
        saw_completed_read,
        "settled Turn must keep the typed result"
    );
}

#[tokio::test]
async fn recovery_rejects_a_kv_get_payload_whose_hash_does_not_match_the_blob_id() {
    let harness = TestHarness::new().await;
    let expected = BlobId::digest(b"expected");
    let mut stream = harness
        .start_run(
            "bad-blob-run",
            resume_request(pb::ConversationStateStructure {
                root_prompt_messages_json: vec![expected.as_bytes().to_vec()],
                mode: Some(pb::AgentMode::Agent as i32),
                ..Default::default()
            }),
        )
        .await;

    let get_id = loop {
        let server = stream.next_message().await;
        if let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = server.message {
            if matches!(
                kv.message,
                Some(pb::kv_server_message::Message::GetBlobArgs(_))
            ) {
                break kv.id;
            }
        }
    };
    stream
        .send(kv_get_blob(get_id, Some(b"corrupt".to_vec())))
        .await;

    let error = stream.drain_end_json().await;
    assert_eq!(error["error"]["code"], "invalid_argument");
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Blob hash mismatch"));
}

fn resume_request(state: pb::ConversationStateStructure) -> pb::AgentClientMessage {
    RunRequestBuilder::with_action(
        "conversation",
        "resumed-run",
        pb::conversation_action::Action::ResumeAction(pb::ResumeAction::default()),
    )
    .conversation_state(state)
    .build_client_message()
}
