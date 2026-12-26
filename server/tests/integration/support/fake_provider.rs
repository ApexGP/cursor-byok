//! Deterministic provider streams and event-driven request synchronization for tests.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use cursor_server::{
    model::{ModelInvocation, ModelRequest},
    provider::{ModelEvent, Provider, ProviderStream},
    Error,
};
use futures_util::{stream, StreamExt};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

enum FakeResponse {
    Events(Vec<Result<ModelEvent, Error>>),
    Gated {
        ready: Arc<Notify>,
        events: Vec<Result<ModelEvent, Error>>,
    },
    Pending,
}

#[derive(Clone, Default)]
pub struct FakeProvider {
    responses: Arc<Mutex<VecDeque<FakeResponse>>>,
    requests: Arc<Mutex<Vec<ModelRequest>>>,
    request_notify: Arc<Notify>,
}

impl FakeProvider {
    pub fn push(&self, events: Vec<ModelEvent>) {
        self.push_results(events.into_iter().map(Ok).collect());
    }

    pub fn push_results(&self, events: Vec<Result<ModelEvent, Error>>) {
        self.responses
            .lock()
            .unwrap()
            .push_back(FakeResponse::Events(events));
    }

    pub fn push_error(&self, error: Error) {
        self.responses
            .lock()
            .unwrap()
            .push_back(FakeResponse::Events(vec![Err(error)]));
    }

    pub fn push_pending(&self) {
        self.responses
            .lock()
            .unwrap()
            .push_back(FakeResponse::Pending);
    }

    pub fn push_gated(&self, events: Vec<ModelEvent>) -> Arc<Notify> {
        let ready = Arc::new(Notify::new());
        self.responses
            .lock()
            .unwrap()
            .push_back(FakeResponse::Gated {
                ready: ready.clone(),
                events: events.into_iter().map(Ok).collect(),
            });
        ready
    }

    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub async fn wait_for_requests(&self, expected: usize) {
        self.wait_for_requests_timeout(expected, DEFAULT_WAIT_TIMEOUT)
            .await;
    }

    pub async fn wait_for_requests_timeout(&self, expected: usize, timeout: Duration) {
        let result = tokio::time::timeout(timeout, async {
            loop {
                // Register with `Notify` before reading `requests` so a concurrent
                // `Provider::stream` call cannot race between check and await.
                let notified = self.request_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.requests.lock().unwrap().len() >= expected {
                    return;
                }
                notified.await;
            }
        })
        .await;
        if result.is_err() {
            let actual = self.request_count();
            panic!(
                "timed out after {timeout:?} waiting for {expected} provider request(s); saw {actual}"
            );
        }
    }
}

impl Provider for FakeProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        _cancellation: CancellationToken,
    ) -> ProviderStream {
        self.requests.lock().unwrap().push(invocation.request);
        self.request_notify.notify_waiters();
        let events = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("fake response configured");
        match events {
            FakeResponse::Events(events) => Box::pin(stream::iter(events)),
            FakeResponse::Gated { ready, events } => Box::pin(
                stream::once(async move {
                    ready.notified().await;
                    events
                })
                .flat_map(stream::iter),
            ),
            FakeResponse::Pending => Box::pin(stream::pending()),
        }
    }
}
