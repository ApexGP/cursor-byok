//! Records provider requests, responses, usage, and timing.
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};

use parking_lot::Mutex as SyncMutex;
use tokio::sync::Mutex as AsyncMutex;

use crate::{
    model::{NewLlmCall, Usage},
    store::{
        BufferedLlmChunk, Store, LLM_CALL_STATUS_CANCELLED, LLM_CALL_STATUS_COMPLETED,
        LLM_CALL_STATUS_ERROR,
    },
    Result,
};

use super::{is_valid_response_event, FinishReason, ModelEvent};

pub(crate) fn recorded_headers(
    config: &crate::config::ProviderConfig,
    defaults: &[(&str, &str)],
) -> serde_json::Value {
    let mut output = serde_json::Map::new();
    for (name, value) in defaults {
        output.insert((*name).into(), (*value).into());
    }
    for (name, value) in &config.custom_headers {
        if crate::model::is_sensitive_header(name.as_str()) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            output.insert(name.as_str().into(), value.into());
        }
    }
    serde_json::Value::Object(output)
}

#[derive(Clone)]
pub struct CallRecorder {
    inner: Arc<Inner>,
}

pub(crate) struct CancelOnDrop {
    recorder: CallRecorder,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.recorder.is_finished() {
            return;
        }
        let recorder = self.recorder.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                call_id = recorder.call_id(),
                "unfinished LLM call dropped outside Tokio runtime"
            );
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = recorder.cancelled().await {
                tracing::warn!(call_id = recorder.call_id(), %error, "failed to mark dropped LLM call cancelled");
            }
        });
    }
}

struct Inner {
    store: Store,
    call_id: String,
    started: Instant,
    detailed: bool,
    chunks: SyncMutex<ChunkState>,
    flush_gate: AsyncMutex<()>,
    next_generation: AtomicU64,
    first_valid_response_recorded: AtomicBool,
    first_text_recorded: AtomicBool,
    finished: AtomicBool,
}

#[derive(Default)]
struct ChunkState {
    next_chunk: i64,
    buffer: ChunkBuffer,
}

#[derive(Default)]
struct ChunkBuffer {
    chunks: Vec<BufferedLlmChunk>,
    bytes: usize,
    first_chunk_at: Option<Instant>,
    generation: u64,
}

impl ChunkBuffer {
    fn take_batch(&mut self) -> Vec<BufferedLlmChunk> {
        if self.chunks.is_empty() {
            return Vec::new();
        }
        self.bytes = 0;
        self.first_chunk_at = None;
        std::mem::take(&mut self.chunks)
    }

    fn prepend_failed(&mut self, mut failed: Vec<BufferedLlmChunk>) {
        if failed.is_empty() {
            return;
        }
        let restored_bytes: usize = failed.iter().map(|chunk| chunk.byte_count).sum();
        let existing = std::mem::take(&mut self.chunks);
        failed.extend(existing);
        self.chunks = failed;
        self.bytes += restored_bytes;
        self.first_chunk_at.get_or_insert_with(Instant::now);
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.bytes = 0;
        self.first_chunk_at = None;
    }
}

const MAX_BUFFERED_CHUNKS: usize = 32;
const MAX_BUFFERED_BYTES: usize = 256 * 1024;
const MAX_BUFFER_AGE: std::time::Duration = std::time::Duration::from_millis(50);

impl CallRecorder {
    pub async fn start(store: Store, mut call: NewLlmCall) -> Result<Self> {
        call.detailed = store.detailed_logging().await?;
        store.start_llm_call(&call).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                call_id: call.call_id,
                started: Instant::now(),
                detailed: call.detailed,
                chunks: SyncMutex::new(ChunkState::default()),
                flush_gate: AsyncMutex::new(()),
                next_generation: AtomicU64::new(0),
                first_valid_response_recorded: AtomicBool::new(false),
                first_text_recorded: AtomicBool::new(false),
                finished: AtomicBool::new(false),
            }),
        })
    }

    pub fn detailed(&self) -> bool {
        self.inner.detailed
    }

    pub fn is_finished(&self) -> bool {
        self.inner.finished.load(Ordering::Acquire)
    }

    pub(crate) fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop {
            recorder: self.clone(),
        }
    }

    pub async fn request(
        &self,
        headers: serde_json::Value,
        body: &serde_json::Value,
    ) -> Result<()> {
        self.inner
            .store
            .record_llm_request(&self.inner.call_id, &headers, body, self.inner.detailed)
            .await
    }

    pub async fn response_headers(&self, status: u16) -> Result<()> {
        self.inner
            .store
            .record_llm_response_headers(
                &self.inner.call_id,
                elapsed_ms(self.inner.started),
                status,
            )
            .await
    }

    pub async fn response_chunk(&self, data: &[u8]) -> Result<()> {
        if self.is_finished() {
            return Ok(());
        }
        let (should_flush, schedule_flush) = {
            let mut state = self.inner.chunks.lock();
            if self.is_finished() {
                return Ok(());
            }
            let seq = state.next_chunk;
            state.next_chunk += 1;
            let schedule_flush = if state.buffer.chunks.is_empty() {
                let generation = self
                    .inner
                    .next_generation
                    .fetch_add(1, Ordering::Relaxed)
                    .wrapping_add(1);
                state.buffer.generation = generation;
                state.buffer.first_chunk_at = Some(Instant::now());
                Some(generation)
            } else {
                None
            };
            state.buffer.bytes += data.len();
            let elapsed = elapsed_ms(self.inner.started);
            state.buffer.chunks.push(if self.inner.detailed {
                BufferedLlmChunk::new(seq, elapsed, data)
            } else {
                BufferedLlmChunk::metrics(seq, elapsed, data.len())
            });
            let expired = state
                .buffer
                .first_chunk_at
                .is_some_and(|started| started.elapsed() >= MAX_BUFFER_AGE);
            let should_flush = state.buffer.chunks.len() >= MAX_BUFFERED_CHUNKS
                || state.buffer.bytes >= MAX_BUFFERED_BYTES
                || expired;
            (should_flush, schedule_flush)
        };
        if should_flush {
            self.flush_chunks(None).await?;
        } else if let Some(generation) = schedule_flush {
            let recorder = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(MAX_BUFFER_AGE).await;
                if let Err(error) = recorder.flush_generation(generation).await {
                    tracing::warn!(
                        call_id = recorder.call_id(),
                        %error,
                        "failed to flush LLM response chunks"
                    );
                }
            });
        }
        Ok(())
    }

    pub async fn event(&self, event: &ModelEvent) -> Result<()> {
        if is_valid_response_event(event)
            && self
                .inner
                .first_valid_response_recorded
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            if let Err(error) = self
                .inner
                .store
                .record_llm_first_valid_response(
                    &self.inner.call_id,
                    elapsed_ms(self.inner.started),
                )
                .await
            {
                self.inner
                    .first_valid_response_recorded
                    .store(false, Ordering::Release);
                return Err(error);
            }
        }

        match event {
            ModelEvent::TextDelta(delta) if !delta.trim().is_empty() => {
                if self
                    .inner
                    .first_text_recorded
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    if let Err(error) = self
                        .inner
                        .store
                        .record_llm_first_text(&self.inner.call_id, elapsed_ms(self.inner.started))
                        .await
                    {
                        self.inner
                            .first_text_recorded
                            .store(false, Ordering::Release);
                        return Err(error);
                    }
                }
            }
            ModelEvent::Usage(usage) => self.usage(*usage).await?,
            ModelEvent::Done(reason) => self.completed(*reason).await?,
            _ => {}
        }
        Ok(())
    }

    pub async fn usage(&self, usage: Usage) -> Result<()> {
        self.inner
            .store
            .record_llm_usage(&self.inner.call_id, usage)
            .await
    }

    pub async fn completed(&self, reason: FinishReason) -> Result<()> {
        self.finish(
            LLM_CALL_STATUS_COMPLETED,
            Some(finish_reason(reason)),
            None,
            None,
        )
        .await
    }

    pub async fn failed(&self, error: &crate::Error) -> Result<()> {
        self.finish(
            LLM_CALL_STATUS_ERROR,
            None,
            Some(error_kind(error)),
            Some(&error.to_string()),
        )
        .await
    }

    pub async fn cancelled(&self) -> Result<()> {
        self.finish(LLM_CALL_STATUS_CANCELLED, None, None, None)
            .await
    }

    async fn finish(
        &self,
        status: &str,
        reason: Option<&str>,
        error_kind: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        if self.is_finished() {
            return Ok(());
        }
        let _gate = self.inner.flush_gate.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        self.flush_chunks_with_gate(None).await?;
        self.inner
            .store
            .finish_llm_call(
                &self.inner.call_id,
                status,
                reason,
                elapsed_ms(self.inner.started),
                error_kind,
                error_message,
            )
            .await?;
        self.inner.finished.store(true, Ordering::Release);
        self.inner.chunks.lock().buffer.clear();
        Ok(())
    }

    async fn flush_generation(&self, generation: u64) -> Result<()> {
        self.flush_chunks(Some(generation)).await
    }

    async fn flush_chunks(&self, expected_generation: Option<u64>) -> Result<()> {
        let _gate = self.inner.flush_gate.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        self.flush_chunks_with_gate(expected_generation).await
    }

    async fn flush_chunks_with_gate(&self, expected_generation: Option<u64>) -> Result<()> {
        let chunks = {
            let mut state = self.inner.chunks.lock();
            if expected_generation.is_some_and(|expected| state.buffer.generation != expected) {
                return Ok(());
            }
            state.buffer.take_batch()
        };
        if chunks.is_empty() {
            return Ok(());
        }
        if let Err(error) = self
            .inner
            .store
            .record_llm_chunks(&self.inner.call_id, &chunks, self.inner.detailed)
            .await
        {
            self.inner.chunks.lock().buffer.prepend_failed(chunks);
            return Err(error);
        }
        Ok(())
    }

    fn call_id(&self) -> &str {
        &self.inner.call_id
    }
}

fn elapsed_ms(started: Instant) -> i64 {
    started.elapsed().as_millis().min(i64::MAX as u128) as i64
}

fn finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolUse => "tool_use",
    }
}

fn error_kind(error: &crate::Error) -> &'static str {
    match error {
        crate::Error::Provider { .. } | crate::Error::Http(_) => "provider",
        crate::Error::Cancelled => "cancelled",
        crate::Error::Database(_) | crate::Error::Store(_) => "store",
        _ => "internal",
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{
        ModelConfigInput, ModelType, NewLlmCall, ProviderType, OPENAI_CHAT_ENDPOINT,
    };

    use super::*;

    async fn start_test_recorder(
        call_id: &str,
        detailed: bool,
    ) -> (tempfile::TempDir, Store, CallRecorder) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        store.set_detailed_logging(detailed).await.unwrap();
        let model = store
            .create_model(&ModelConfigInput {
                sort_order: 0,
                display_name: "Test Model".into(),
                group_name: None,
                model_type: ModelType::OpenAi,
                base_url: "https://example.com/v1/chat/completions".into(),
                use_full_url: true,
                api_key: "test-key".into(),
                tooltip_data: "Test Model".into(),
                model_id: "test-model".into(),
                reasoning_effort: None,
                openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
                openai_extra_params_enabled: false,
                openai_extra_params: serde_json::json!({}),
                custom_headers_enabled: false,
                custom_headers: serde_json::json!({}),
                anthropic_extra_params_enabled: false,
                anthropic_extra_params: serde_json::json!({}),
                context_window_tokens: None,
                max_completion_tokens: None,
                anthropic_max_tokens: None,
                anthropic_thinking_effort: None,
                thinking_budget_tokens: None,
            })
            .await
            .unwrap();
        let recorder = CallRecorder::start(
            store.clone(),
            NewLlmCall {
                call_id: call_id.into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                model_hash: model.model_hash,
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://example.com".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://example.com/v1/chat/completions".into(),
                model_id: "test-model".into(),
                display_name: "Test Model".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            },
        )
        .await
        .unwrap();
        (directory, store, recorder)
    }

    #[tokio::test]
    async fn dropping_an_unfinished_call_guard_marks_the_call_cancelled() {
        let (_directory, store, recorder) = start_test_recorder("cancel-on-drop", false).await;

        drop(recorder.cancel_on_drop());

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let status: String =
                sqlx::query_scalar("SELECT status FROM llm_calls WHERE call_id = ?")
                    .bind("cancel-on-drop")
                    .fetch_one(store.pool())
                    .await
                    .unwrap();
            if status == "cancelled" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "unfinished recorder stayed running after its stream was dropped"
            );
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn concurrent_response_chunks_flush_in_sequence_order() {
        let (_directory, store, recorder) = start_test_recorder("concurrent-chunks", true).await;
        let total_chunks = (MAX_BUFFERED_CHUNKS * 2) + 16;
        let mut handles = Vec::with_capacity(total_chunks);
        for index in 0..total_chunks {
            let recorder = recorder.clone();
            handles.push(tokio::spawn(async move {
                let payload = format!("chunk-{index:03}\n");
                recorder.response_chunk(payload.as_bytes()).await.unwrap();
                payload.len()
            }));
        }
        let mut expected_bytes = 0usize;
        for handle in handles {
            expected_bytes += handle.await.unwrap();
        }
        recorder.completed(FinishReason::Stop).await.unwrap();

        let stored = store.llm_call_chunks("concurrent-chunks").await.unwrap();
        assert_eq!(stored.len(), total_chunks);
        for (expected_seq, chunk) in stored.iter().enumerate() {
            assert_eq!(chunk.seq, expected_seq as i64);
        }
        let summary = store.llm_call("concurrent-chunks").await.unwrap().unwrap();
        assert_eq!(summary.status, LLM_CALL_STATUS_COMPLETED);
        assert_eq!(summary.stream_event_count, total_chunks as i64);
        assert_eq!(summary.response_bytes, expected_bytes as i64);
    }

    #[test]
    fn prepend_failed_restores_batch_ahead_of_newer_chunks() {
        let mut buffer = ChunkBuffer::default();
        buffer.chunks.push(BufferedLlmChunk::new(2, 10, b"cc"));
        buffer.chunks.push(BufferedLlmChunk::new(3, 12, b"ddd"));
        buffer.bytes = 5;

        buffer.prepend_failed(vec![
            BufferedLlmChunk::new(0, 1, b"a"),
            BufferedLlmChunk::new(1, 2, b"bb"),
        ]);

        let seqs = buffer
            .chunks
            .iter()
            .map(|chunk| chunk.seq)
            .collect::<Vec<_>>();
        assert_eq!(seqs, vec![0, 1, 2, 3]);
        assert_eq!(buffer.bytes, 8);
        assert!(buffer.first_chunk_at.is_some());
    }

    #[tokio::test]
    async fn lock_free_ttfr_ttft_and_usage_record_once() {
        let (_directory, store, recorder) = start_test_recorder("lock-free-metrics", false).await;
        recorder
            .request(
                serde_json::json!({"content-type": "application/json"}),
                &serde_json::json!({"model": "test-model"}),
            )
            .await
            .unwrap();
        recorder.response_headers(200).await.unwrap();
        recorder
            .event(&ModelEvent::ThinkingDelta("plan".into()))
            .await
            .unwrap();
        recorder
            .event(&ModelEvent::TextDelta("   ".into()))
            .await
            .unwrap();
        let before_text = store.llm_call("lock-free-metrics").await.unwrap().unwrap();
        assert!(before_text.ttfr_ms.is_some());
        assert!(before_text.ttft_ms.is_none());

        recorder
            .event(&ModelEvent::TextDelta("hello".into()))
            .await
            .unwrap();
        recorder
            .event(&ModelEvent::Usage(Usage {
                input_tokens: Some(12),
                output_tokens: Some(7),
                total_tokens: Some(19),
                ..Default::default()
            }))
            .await
            .unwrap();
        recorder
            .event(&ModelEvent::Done(FinishReason::Stop))
            .await
            .unwrap();

        let summary = store.llm_call("lock-free-metrics").await.unwrap().unwrap();
        assert_eq!(summary.http_status, Some(200));
        assert!(summary.ttfb_ms.is_some());
        assert!(summary.ttfr_ms.is_some());
        assert!(summary.ttft_ms.is_some());
        assert_eq!(summary.input_tokens, Some(12));
        assert_eq!(summary.output_tokens, Some(7));
        assert_eq!(summary.status, LLM_CALL_STATUS_COMPLETED);
    }
}
