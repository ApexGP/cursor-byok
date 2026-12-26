//! Implements model connectivity testing and cancellation tracking.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use futures_util::StreamExt;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::{
    model::{
        ContentPart, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        PromptSpec, Role,
    },
    provider::{is_valid_response_event, ModelEvent},
    store::LLM_CALL_STATUS_ERROR,
    Error, Result,
};

use super::ControlService;

#[derive(Clone, Debug, Serialize)]
pub struct ModelConnectivityResult {
    pub duration_ms: u64,
    pub first_valid_response_ms: Option<u64>,
    pub output_tokens: u64,
    pub tokens_per_second: f64,
    pub tokens_estimated: bool,
    pub output: String,
}

impl ControlService {
    pub async fn test_model(
        &self,
        model_hash: &str,
        test_id: &str,
    ) -> Result<ModelConnectivityResult> {
        let cancellation = CancellationToken::new();
        let cancellation = {
            let mut tests = self
                .model_tests
                .lock()
                .expect("model test registry mutex poisoned");
            tests
                .entry(test_id.to_owned())
                .or_insert_with(|| cancellation.clone())
                .clone()
        };
        let _guard = ModelTestGuard {
            tests: self.model_tests.clone(),
            test_id: test_id.to_owned(),
            cancellation: cancellation.clone(),
        };
        self.run_model_test(model_hash, cancellation).await
    }

    pub fn cancel_model_test(&self, test_id: &str) {
        let cancellation = {
            let tests = self
                .model_tests
                .lock()
                .expect("model test registry mutex poisoned");
            tests.get(test_id).cloned()
        };
        if let Some(cancellation) = cancellation {
            cancellation.cancel();
        }
    }

    async fn run_model_test(
        &self,
        model_hash: &str,
        cancellation: CancellationToken,
    ) -> Result<ModelConnectivityResult> {
        const TEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
        const TEST_PROMPT: &str = "Output the numbers 1 through 120 separated by a single space. No commas, no newlines, no explanation.";

        let mut model = ModelSpec::new(model_hash);
        let configured = self
            .store
            .model(model_hash)
            .await?
            .ok_or_else(|| Error::NotFound(format!("model {model_hash}")))?;
        configured.configure(&mut model);
        model.max_output_tokens = Some(configured.max_output_tokens().unwrap_or(65_536));
        let call_id = format!("model-test-{}", uuid::Uuid::new_v4());
        let invocation = ModelInvocation {
            call_id: call_id.clone(),
            run_id: call_id.clone(),
            conversation_id: call_id.clone(),
            provider_call_index: 0,
            request: ModelRequest {
                prompt: PromptSpec {
                    instructions: String::new(),
                    tools: Vec::new(),
                },
                model,
                history: vec![ProjectedMessage {
                    message_id: "connectivity-test".into(),
                    role: Role::User,
                    content: ProjectedContent::Parts(vec![ContentPart::Text {
                        text: TEST_PROMPT.into(),
                    }]),
                }],
            },
        };
        let started = Instant::now();
        let mut first_valid_response_at = None;
        let mut output_tokens = None;
        let mut output = String::new();
        let stream = self.provider.stream(invocation, cancellation.clone());
        let completed = tokio::time::timeout(TEST_TIMEOUT, async {
            futures_util::pin_mut!(stream);
            let mut finished = false;
            while let Some(event) = stream.next().await {
                let event = event?;
                if first_valid_response_at.is_none() && is_valid_response_event(&event) {
                    first_valid_response_at = Some(Instant::now());
                }
                match event {
                    ModelEvent::TextDelta(delta) => {
                        output.push_str(&delta);
                    }
                    ModelEvent::Usage(usage) => {
                        if let Some(tokens) = usage.output_tokens.filter(|tokens| *tokens > 0) {
                            output_tokens = Some(
                                output_tokens.map_or(tokens, |current: u64| current.max(tokens)),
                            );
                        }
                    }
                    ModelEvent::Done(_) => finished = true,
                    _ => {}
                }
            }
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if !finished {
                return Err(Error::Protocol(
                    "provider stream ended without Done during connectivity test".into(),
                ));
            }
            Ok(())
        })
        .await;
        match completed {
            Ok(result) => result?,
            Err(_) => {
                cancellation.cancel();
                self.store
                    .finish_llm_call(
                        &call_id,
                        LLM_CALL_STATUS_ERROR,
                        None,
                        started.elapsed().as_millis().min(i64::MAX as u128) as i64,
                        Some("timeout"),
                        Some("model connectivity test timed out after 45 seconds"),
                    )
                    .await?;
                return Err(Error::provider(
                    "model connectivity test timed out after 45 seconds",
                ));
            }
        }
        let elapsed = started.elapsed();
        let output = output.trim().to_string();
        if first_valid_response_at.is_none() {
            return Err(Error::provider(
                "model connectivity test received no valid response",
            ));
        }
        let tokens_estimated = output_tokens.is_none();
        let output_tokens = output_tokens.unwrap_or_else(|| estimate_output_tokens(&output));
        Ok(ModelConnectivityResult {
            duration_ms: elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
            first_valid_response_ms: first_valid_response_at.map(|first| {
                first
                    .duration_since(started)
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64
            }),
            output_tokens,
            tokens_per_second: if elapsed.is_zero() {
                0.0
            } else {
                output_tokens as f64 / elapsed.as_secs_f64()
            },
            tokens_estimated,
            output,
        })
    }
}

fn estimate_output_tokens(output: &str) -> u64 {
    let words = output.split_whitespace().count() as u64;
    if words > 0 {
        words
    } else if output.is_empty() {
        0
    } else {
        (output.chars().count() as u64).div_ceil(4)
    }
}

struct ModelTestGuard {
    tests: Arc<Mutex<BTreeMap<String, CancellationToken>>>,
    test_id: String,
    cancellation: CancellationToken,
}

impl Drop for ModelTestGuard {
    fn drop(&mut self) {
        self.cancellation.cancel();
        if let Ok(mut tests) = self.tests.lock() {
            tests.remove(&self.test_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        local_app::CursorHarness,
        provider::{Provider, ProviderStream},
        store::Store,
    };

    struct NoopProvider;

    impl Provider for NoopProvider {
        fn stream(
            &self,
            _invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            Box::pin(tokio_stream::empty())
        }
    }

    async fn test_service() -> (ControlService, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let clients = crate::network::NetworkClients::new(store.clone());
        let harness = CursorHarness::with_ca_dir(store.clone(), temp.path().join("ca"));
        let service =
            ControlService::with_harness(store, harness, Arc::new(NoopProvider), clients, None);
        (service, temp)
    }

    #[tokio::test]
    async fn cancel_model_test_ignores_unknown_ids_without_growing_map() {
        let (service, _temp) = test_service().await;

        for index in 0..128 {
            service.cancel_model_test(&format!("unknown-test-{index}"));
        }

        assert!(
            service
                .model_tests
                .lock()
                .expect("model test registry mutex poisoned")
                .is_empty(),
            "cancelling unknown test IDs must not insert entries into model_tests"
        );
    }

    #[tokio::test]
    async fn cancel_model_test_cancels_active_test_entry() {
        let (service, _temp) = test_service().await;
        let token = CancellationToken::new();
        service
            .model_tests
            .lock()
            .expect("model test registry mutex poisoned")
            .insert("active-test".to_owned(), token.clone());

        service.cancel_model_test("active-test");

        assert!(token.is_cancelled());
    }
}
