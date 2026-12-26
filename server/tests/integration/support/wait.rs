//! Deterministic polling helpers with bounded timeouts for integration tests.

use std::{future::Future, time::Duration};

const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Polls `cond` every 10ms until it returns `true`, or panics with `description`
/// if `timeout` elapses first.
pub async fn wait_until<F, Fut>(timeout: Duration, description: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    tokio::time::timeout(timeout, async {
        while !cond().await {
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out after {timeout:?} waiting for {description}"));
}

/// Polls `poll` every 10ms until it returns `Some(value)`, or panics with
/// `description` if `timeout` elapses first.
pub async fn wait_for<T, F, Fut>(timeout: Duration, description: &str, mut poll: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    tokio::time::timeout(timeout, async {
        loop {
            if let Some(value) = poll().await {
                return value;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out after {timeout:?} waiting for {description}"))
}
