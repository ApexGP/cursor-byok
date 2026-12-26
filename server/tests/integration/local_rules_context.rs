//! Verifies local markdown rules are merged into the request-context message.

use cursor_server::model::{ContentPart, ProjectedContent};

use crate::support::{text_response_with_call_id, RunRequestBuilder, TestHarness};

#[tokio::test]
async fn local_markdown_rules_land_in_the_request_context_message() {
    let rules_dir = tempfile::tempdir().unwrap();
    let rules_root = rules_dir.path().join("rules");
    std::fs::create_dir_all(&rules_root).unwrap();
    std::fs::write(rules_root.join("17353272.md"), "Always answer in haiku.").unwrap();

    let harness = TestHarness::with_local_rules(rules_root).await;
    harness
        .provider
        .push(text_response_with_call_id("call-1", "ok"));

    let mut stream = harness
        .start_run(
            "rules-request",
            RunRequestBuilder::user("rules-conversation", "rules-request", "rules-user", "hello")
                .build_client_message(),
        )
        .await;
    stream.drain_success().await;

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    let context_texts = requests[0]
        .history
        .iter()
        .filter(|message| message.message_id.starts_with("request-context:"))
        .map(|message| {
            let ProjectedContent::Parts(parts) = &message.content else {
                panic!("request context message must be parts")
            };
            let [ContentPart::Text { text }] = parts.as_slice() else {
                panic!("request context message must be one text part")
            };
            text.clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        context_texts.len(),
        1,
        "exactly one request-context message is projected"
    );
    assert!(
        context_texts[0].contains("<user_rule>\nAlways answer in haiku.\n</user_rule>"),
        "local markdown rule must appear as a user rule: {}",
        context_texts[0]
    );

    harness.shutdown().await;
}
