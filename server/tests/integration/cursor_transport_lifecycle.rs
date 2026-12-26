//! Verifies registry ownership follows the transport actor rather than output subscriptions.

use std::time::Duration;

use cursor_server::cursor::TransportCommand;

use crate::support::{wait_until, TestHarness};

#[tokio::test]
async fn actor_exit_removes_the_matching_transport_and_allows_a_new_generation() {
    let harness = TestHarness::new().await;
    let first = harness
        .registry
        .get_or_create("lifecycle-request")
        .await
        .unwrap();
    assert!(harness.registry.local("lifecycle-request").await.is_some());

    first.command(TransportCommand::Disconnect).await.unwrap();
    wait_until(
        Duration::from_secs(2),
        "lifecycle-request transport removal",
        || {
            let registry = harness.registry.clone();
            async move { registry.local("lifecycle-request").await.is_none() }
        },
    )
    .await;

    let second = harness
        .registry
        .get_or_create("lifecycle-request")
        .await
        .unwrap();
    assert_eq!(second.request_id(), "lifecycle-request");
    assert!(harness.registry.local("lifecycle-request").await.is_some());
    second.command(TransportCommand::Disconnect).await.unwrap();
}

#[tokio::test]
async fn dropping_an_output_subscription_does_not_remove_the_transport() {
    let harness = TestHarness::new().await;
    let handle = harness
        .registry
        .get_or_create("subscription-request")
        .await
        .unwrap();
    let subscription = handle.subscribe();
    drop(subscription);

    // Negative-assertion grace window: confirm dropping the output subscription
    // does not tear down the owning transport actor.
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(harness
        .registry
        .local("subscription-request")
        .await
        .is_some());

    handle.command(TransportCommand::Disconnect).await.unwrap();
}
