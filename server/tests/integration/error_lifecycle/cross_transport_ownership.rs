//! Cross-transport run replacement and conversation ownership regressions (Issue #21).

use std::time::Duration;

use cursor_server::{cursor::protocol::proto::agent::v1 as pb, model::ConversationId};

use crate::support::{kv_error, text_response_with_call_id, RunRequestBuilder, TestHarness};

#[tokio::test]
async fn cross_transport_run_request_replaces_active_run_without_ownership_error() {
    let harness = TestHarness::new().await;
    harness.provider.push_pending();
    harness.provider.push(text_response_with_call_id(
        "replacement-call",
        "replacement ok",
    ));

    // Start Run A on transport 1 and wait until it owns the conversation and
    // is blocked in its provider call (having already committed initial messages).
    let mut first = harness
        .start_run(
            "cross-req-1",
            RunRequestBuilder::user("cross-conv", "cross-req-1", "shared-user-msg", "same turn")
                .build_client_message(),
        )
        .await;
    let first_task = tokio::spawn(async move { first.collect_until_end().await });

    harness.provider.wait_for_requests(1).await;

    // Start Run B on a DIFFERENT transport for the SAME conversation and same
    // user message id (reproducing a reconnect/retry while Run A is still live).
    let mut second = harness
        .start_run(
            "cross-req-2",
            RunRequestBuilder::user("cross-conv", "cross-req-2", "shared-user-msg", "same turn")
                .build_client_message(),
        )
        .await;
    let second_task = tokio::spawn(async move { second.collect_until_end().await });

    let first_run = first_task.await.unwrap();
    let second_run = second_task.await.unwrap();
    let first_end = first_run.end_json();
    let second_end = second_run.end_json();

    assert_eq!(
        first_end["error"]["code"].as_str(),
        Some("canceled"),
        "superseded transport must close as canceled, not internal/store error: {first_end}"
    );
    assert!(second_end.get("error").is_none(), "{second_end}");
    assert_eq!(second_run.text, "replacement ok");

    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT cursor_request_id, status, failure_summary
         FROM runs
         WHERE conversation_id = 'cross-conv'
         ORDER BY created_at_ms, run_id",
    )
    .fetch_all(harness.store.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("cross-req-1".into(), "cancelled".into(), None),
            ("cross-req-2".into(), "completed".into(), None),
        ]
    );
}

#[tokio::test]
async fn cross_transport_replacement_unblocks_stalled_kv_checkpoint_worker() {
    let harness = TestHarness::new().await;
    harness.provider.push(text_response_with_call_id(
        "replacement-after-kv-stall",
        "recovered after stall",
    ));

    // Transport 1 never ACKs KV SetBlobArgs so its CheckpointWorker is stalled
    // at InitialMessages CommitBarrier.
    let mut first = harness
        .start_run(
            "stall-req-1",
            RunRequestBuilder::user(
                "stall-conv",
                "stall-req-1",
                "stall-user-msg",
                "stalled turn",
            )
            .build_client_message(),
        )
        .await;
    // Wait until transport 1 emits its first KvServerMessage (proving worker is waiting for ACK).
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let server = first.next_message_with_kv_hook(|_| None).await;
            if matches!(
                server.message,
                Some(pb::agent_server_message::Message::KvServerMessage(_))
            ) {
                break;
            }
        }
    })
    .await
    .expect("first transport should stall on KV SET");

    // Transport 2 supersedes transport 1 for the same conversation and ACKs its own KV messages.
    let mut second = harness
        .start_run(
            "stall-req-2",
            RunRequestBuilder::user(
                "stall-conv",
                "stall-req-2",
                "stall-user-msg",
                "stalled turn",
            )
            .build_client_message(),
        )
        .await;

    let second_run = second.collect_until_end().await;
    let second_end = second_run.end_json();
    assert!(second_end.get("error").is_none(), "{second_end}");
    assert_eq!(second_run.text, "recovered after stall");

    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT cursor_request_id, status, failure_summary
         FROM runs
         WHERE conversation_id = 'stall-conv'
         ORDER BY created_at_ms, run_id",
    )
    .fetch_all(harness.store.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("stall-req-1".into(), "cancelled".into(), None),
            ("stall-req-2".into(), "completed".into(), None),
        ]
    );
}

#[tokio::test]
async fn output_session_failure_records_real_error_without_ownership_race() {
    let harness = TestHarness::new().await;
    harness.provider.push(text_response_with_call_id(
        "kv-fail-call",
        "should not finish",
    ));

    let mut stream = harness
        .start_run(
            "kv-reject-req",
            RunRequestBuilder::user("kv-reject-conv", "kv-reject-req", "kv-reject-user", "hello")
                .build_client_message(),
        )
        .await;

    let run = stream
        .collect_until_end_with_kv_hook(|kv| Some(kv_error(kv.id, "disk full")))
        .await;
    let end = run.end_json();
    assert!(end.get("error").is_some(), "expected stream error: {end}");

    let (status, failure_category, failure_summary): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, failure_category, failure_summary
             FROM runs
             WHERE cursor_request_id = 'kv-reject-req'",
        )
        .fetch_one(harness.store.pool())
        .await
        .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(failure_category.as_deref(), Some("protocol"));
    let summary = failure_summary.expect("failure summary must be recorded");
    assert!(
        summary.contains("disk full"),
        "expected real KV error summary, got: {summary}"
    );
    assert!(
        !summary.contains("no longer owns conversation"),
        "output failure must not race RunEngine into ownership error: {summary}"
    );
    let conversation = harness
        .store
        .conversation(&ConversationId::new("kv-reject-conv"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(conversation.active_run_id, None);
}

#[tokio::test]
async fn chained_cross_transport_replacements_serialize_ownership() {
    let harness = TestHarness::new().await;
    harness.provider.push_pending();
    harness
        .provider
        .push(text_response_with_call_id("chain-next-1", "next 1"));
    harness
        .provider
        .push(text_response_with_call_id("chain-next-2", "next 2"));

    // Run A starts and blocks in provider call.
    let mut first = harness
        .start_run(
            "chain-req-1",
            RunRequestBuilder::user("chain-conv", "chain-req-1", "msg-a", "turn a")
                .build_client_message(),
        )
        .await;
    let first_task = tokio::spawn(async move { first.collect_until_end().await });
    harness.provider.wait_for_requests(1).await;

    // Run B and Run C arrive back-to-back on separate transports for the same conversation.
    let mut second = harness.open_stream("chain-req-2").await;
    let mut third = harness.open_stream("chain-req-3").await;

    second
        .send(
            RunRequestBuilder::user("chain-conv", "chain-req-2", "msg-b", "turn b")
                .build_client_message(),
        )
        .await;
    third
        .send(
            RunRequestBuilder::user("chain-conv", "chain-req-3", "msg-c", "turn c")
                .build_client_message(),
        )
        .await;

    let second_task = tokio::spawn(async move { second.collect_until_end().await });
    let third_task = tokio::spawn(async move { third.collect_until_end().await });

    let first_end = first_task.await.unwrap().end_json();
    let second_end = second_task.await.unwrap().end_json();
    let third_end = third_task.await.unwrap().end_json();

    assert_eq!(
        first_end["error"]["code"].as_str(),
        Some("canceled"),
        "Run A must be canceled cleanly: {first_end}"
    );
    let mut completed = 0;
    for end in [second_end, third_end] {
        if end.get("error").is_none() {
            completed += 1;
        } else {
            assert_eq!(
                end["error"]["code"].as_str(),
                Some("canceled"),
                "superseded run must cancel cleanly: {end}"
            );
        }
    }
    assert!(
        completed >= 1,
        "at least one replacement run must complete cleanly"
    );

    let failed_runs: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT run_id, failure_summary FROM runs
         WHERE conversation_id = 'chain-conv' AND status = 'failed'",
    )
    .fetch_all(harness.store.pool())
    .await
    .unwrap();
    assert!(
        failed_runs.is_empty(),
        "no run may fail with ownership errors during chained replacements: {failed_runs:?}"
    );
}
