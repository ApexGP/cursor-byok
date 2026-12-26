//! Cursor Connect stream driver, KV message helpers, and wire decoding utilities.

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use bytes::Bytes;
use cursor_server::{
    cursor::{
        protocol::{connect, proto::agent::v1 as pb},
        TransportCommand, TransportHandle, TransportRegistry,
    },
    Result,
};
use prost::Message;
use tokio::{sync::mpsc::UnboundedReceiver, task::JoinHandle};

use super::fake_provider::FakeProvider;

const DEFAULT_STREAM_TIMEOUT: Duration = Duration::from_secs(5);

pub fn decode_single<M: Message + Default>(frame: &Bytes) -> Result<M> {
    let frames = connect::decode_frames(frame)?;
    assert_eq!(frames.len(), 1);
    Ok(M::decode(frames[0].1.clone())?)
}

pub fn kv_ack(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::KvClientMessage(
            pb::KvClientMessage {
                id,
                message: Some(pb::kv_client_message::Message::SetBlobResult(
                    pb::SetBlobResult { error: None },
                )),
            },
        )),
    }
}

pub fn kv_error(id: u32, message: &str) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::KvClientMessage(
            pb::KvClientMessage {
                id,
                message: Some(pb::kv_client_message::Message::SetBlobResult(
                    pb::SetBlobResult {
                        error: Some(pb::Error {
                            message: message.into(),
                        }),
                    },
                )),
            },
        )),
    }
}

pub fn kv_get_blob(id: u32, data: Option<Vec<u8>>) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::KvClientMessage(
            pb::KvClientMessage {
                id,
                message: Some(pb::kv_client_message::Message::GetBlobResult(
                    pb::GetBlobResult {
                        blob_data: data,
                        error: None,
                    },
                )),
            },
        )),
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum ServerFrame {
    Message(pb::AgentServerMessage),
    EndStream(Bytes),
}

#[derive(Debug, Default)]
pub struct CollectedRun {
    pub end_payload: Bytes,
    pub text: String,
    pub blobs: HashMap<Vec<u8>, Vec<u8>>,
    pub checkpoints: Vec<pb::ConversationStateStructure>,
    pub interactions: Vec<pb::interaction_update::Message>,
    pub messages: Vec<pb::AgentServerMessage>,
}

impl CollectedRun {
    pub fn end_json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.end_payload).unwrap_or_else(|error| {
            panic!(
                "invalid EndStream JSON ({error}): {}",
                String::from_utf8_lossy(&self.end_payload)
            )
        })
    }

    pub fn last_checkpoint(&self) -> Option<&pb::ConversationStateStructure> {
        self.checkpoints.last()
    }

    pub fn assert_ok(&self) {
        assert_eq!(
            self.end_payload.as_ref(),
            b"{}",
            "expected clean EndStream, got: {}",
            String::from_utf8_lossy(&self.end_payload)
        );
    }
}

pub struct CursorStreamDriver {
    handle: TransportHandle,
    output: UnboundedReceiver<Bytes>,
    next_seqno: i64,
    timeout: Duration,
    pending: VecDeque<ServerFrame>,
}

impl CursorStreamDriver {
    pub async fn open(registry: &TransportRegistry, request_id: &str) -> Self {
        let handle = registry.get_or_create(request_id).await.unwrap();
        let output = handle.subscribe();
        Self::from_parts(handle, output, 0)
    }

    pub async fn open_and_send(
        registry: &TransportRegistry,
        request_id: &str,
        message: pb::AgentClientMessage,
    ) -> Self {
        let mut driver = Self::open(registry, request_id).await;
        driver.send(message).await;
        driver
    }

    pub fn from_parts(
        handle: TransportHandle,
        output: UnboundedReceiver<Bytes>,
        next_seqno: i64,
    ) -> Self {
        Self {
            handle,
            output,
            next_seqno,
            timeout: DEFAULT_STREAM_TIMEOUT,
            pending: VecDeque::new(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn handle(&self) -> &TransportHandle {
        &self.handle
    }

    pub fn next_seqno(&self) -> i64 {
        self.next_seqno
    }

    pub async fn send(&mut self, message: pb::AgentClientMessage) {
        self.try_send(message).await.unwrap();
    }

    pub async fn try_send(&mut self, message: pb::AgentClientMessage) -> Result<()> {
        let seqno = self.next_seqno;
        self.next_seqno += 1;
        self.handle
            .command(TransportCommand::Append {
                seqno,
                message: Box::new(message),
            })
            .await
    }

    pub async fn ack_kv(&mut self, id: u32) {
        self.send(kv_ack(id)).await;
    }

    pub async fn next_frame(&mut self) -> Option<ServerFrame> {
        self.next_frame_timeout(self.timeout).await
    }

    pub async fn next_frame_timeout(&mut self, timeout: Duration) -> Option<ServerFrame> {
        if let Some(frame) = self.pending.pop_front() {
            return Some(frame);
        }
        let chunk = tokio::time::timeout(timeout, self.output.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "timed out after {timeout:?} waiting for frame on request {}",
                    self.handle.request_id()
                )
            })?;
        let mut frames = decode_server_frames(&chunk);
        let first = frames.pop_front()?;
        self.pending.extend(frames);
        Some(first)
    }

    pub async fn next_message(&mut self) -> pb::AgentServerMessage {
        self.next_message_with_kv_hook(default_set_blob_ack).await
    }

    pub async fn next_message_with_kv_hook<F>(&mut self, on_kv: F) -> pb::AgentServerMessage
    where
        F: FnOnce(&pb::KvServerMessage) -> Option<pb::AgentClientMessage>,
    {
        match self.next_frame().await.unwrap_or_else(|| {
            panic!(
                "RunSSE closed on request {} before next message",
                self.handle.request_id()
            )
        }) {
            ServerFrame::Message(message) => {
                if let Some(pb::agent_server_message::Message::KvServerMessage(kv)) =
                    &message.message
                {
                    if let Some(reply) = on_kv(kv) {
                        let _ = self.try_send(reply).await;
                    }
                }
                message
            }
            ServerFrame::EndStream(payload) => panic!(
                "unexpected EndStream on request {}: {}",
                self.handle.request_id(),
                String::from_utf8_lossy(&payload)
            ),
        }
    }

    pub async fn collect_until_end(&mut self) -> CollectedRun {
        self.collect_until_end_with_kv_hook(default_set_blob_ack)
            .await
    }

    pub async fn collect_until_end_with_kv_hook<F>(&mut self, mut on_kv: F) -> CollectedRun
    where
        F: FnMut(&pb::KvServerMessage) -> Option<pb::AgentClientMessage>,
    {
        let mut collected = CollectedRun::default();
        loop {
            match self.next_frame().await.unwrap_or_else(|| {
                panic!(
                    "RunSSE closed on request {} before EndStream",
                    self.handle.request_id()
                )
            }) {
                ServerFrame::EndStream(payload) => {
                    collected.end_payload = payload;
                    return collected;
                }
                ServerFrame::Message(message) => {
                    match &message.message {
                        Some(pb::agent_server_message::Message::KvServerMessage(kv)) => {
                            if let Some(pb::kv_server_message::Message::SetBlobArgs(set)) =
                                &kv.message
                            {
                                collected
                                    .blobs
                                    .insert(set.blob_id.clone(), set.blob_data.clone());
                            }
                            if let Some(reply) = on_kv(kv) {
                                let _ = self.try_send(reply).await;
                            }
                        }
                        Some(pb::agent_server_message::Message::ConversationCheckpointUpdate(
                            state,
                        )) => {
                            collected.checkpoints.push(state.clone());
                        }
                        Some(pb::agent_server_message::Message::InteractionUpdate(update)) => {
                            if let Some(inner) = &update.message {
                                if let pb::interaction_update::Message::TextDelta(delta) = inner {
                                    collected.text.push_str(&delta.text);
                                }
                                collected.interactions.push(inner.clone());
                            }
                        }
                        _ => {}
                    }
                    collected.messages.push(message);
                }
            }
        }
    }

    pub async fn drain_success(&mut self) {
        let run = self.collect_until_end().await;
        run.assert_ok();
    }

    pub async fn drain_end_json(&mut self) -> serde_json::Value {
        self.collect_until_end().await.end_json()
    }

    pub async fn wait_for_exec<F>(&mut self, mut pred: F) -> pb::ExecServerMessage
    where
        F: FnMut(&pb::ExecServerMessage) -> bool,
    {
        loop {
            let message = self.next_message().await;
            if let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) =
                message.message
            {
                if pred(&exec) {
                    return exec;
                }
            }
        }
    }

    pub async fn wait_for_turn_ended(&mut self) {
        loop {
            let message = self.next_message().await;
            if matches!(
                message.message,
                Some(pb::agent_server_message::Message::InteractionUpdate(
                    pb::InteractionUpdate {
                        message: Some(pb::interaction_update::Message::TurnEnded(_)),
                    }
                ))
            ) {
                return;
            }
        }
    }

    pub async fn pump_until_requests(&mut self, provider: &FakeProvider, expected: usize) {
        let wait = provider.wait_for_requests_timeout(expected, self.timeout);
        tokio::pin!(wait);
        loop {
            if provider.request_count() >= expected {
                return;
            }
            tokio::select! {
                biased;
                () = &mut wait => return,
                chunk = self.output.recv() => {
                    let Some(chunk) = chunk else {
                        panic!(
                            "RunSSE closed on request {} before reaching {expected} provider request(s) (saw {})",
                            self.handle.request_id(),
                            provider.request_count()
                        );
                    };
                    for frame in decode_server_frames(&chunk) {
                        match frame {
                            ServerFrame::EndStream(payload) => {
                                if provider.request_count() >= expected {
                                    self.pending.push_back(ServerFrame::EndStream(payload));
                                    return;
                                }
                                panic!(
                                    "unexpected EndStream on request {} before reaching {expected} provider request(s): {}",
                                    self.handle.request_id(),
                                    String::from_utf8_lossy(&payload)
                                );
                            }
                            ServerFrame::Message(message) => {
                                if let Some(pb::agent_server_message::Message::KvServerMessage(kv)) =
                                    &message.message
                                {
                                    if let Some(reply) = default_set_blob_ack(kv) {
                                        let _ = self.try_send(reply).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pub async fn assert_stays_open(&mut self, duration: Duration) {
        let deadline = tokio::time::Instant::now() + duration;
        loop {
            if let Some(frame) = self.pending.pop_front() {
                self.assert_non_terminal_and_ack(frame).await;
                continue;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return;
            }
            match tokio::time::timeout(remaining, self.output.recv()).await {
                Err(_) => return,
                Ok(None) => panic!(
                    "RunSSE closed on request {} while expected to remain open",
                    self.handle.request_id()
                ),
                Ok(Some(chunk)) => {
                    for frame in decode_server_frames(&chunk) {
                        self.assert_non_terminal_and_ack(frame).await;
                    }
                }
            }
        }
    }

    async fn assert_non_terminal_and_ack(&mut self, frame: ServerFrame) {
        match frame {
            ServerFrame::EndStream(payload) => panic!(
                "RunSSE emitted EndStream on request {} while expected to remain open: {}",
                self.handle.request_id(),
                String::from_utf8_lossy(&payload)
            ),
            ServerFrame::Message(message) => {
                if let Some(pb::agent_server_message::Message::KvServerMessage(kv)) =
                    &message.message
                {
                    if let Some(reply) = default_set_blob_ack(kv) {
                        let _ = self.try_send(reply).await;
                    }
                }
            }
        }
    }
}

/// Subscribes immediately and acknowledges every `SetBlobArgs` KV frame in the
/// background starting from `seqno = 1` (assuming the caller sends the initial
/// request at `seqno = 0`).
pub fn spawn_background_acker(handle: TransportHandle) -> JoinHandle<()> {
    let mut output = handle.subscribe();
    let mut seqno = 1;
    tokio::spawn(async move {
        while let Some(chunk) = output.recv().await {
            let Ok(frames) = connect::decode_frames(&chunk) else {
                continue;
            };
            for (flags, payload) in frames {
                if flags & connect::END_STREAM_FLAG != 0 {
                    continue;
                }
                let Ok(server) = pb::AgentServerMessage::decode(payload) else {
                    continue;
                };
                if let Some(pb::agent_server_message::Message::KvServerMessage(kv)) = server.message
                {
                    if let Some(reply) = default_set_blob_ack(&kv) {
                        let _ = handle
                            .command(TransportCommand::Append {
                                seqno,
                                message: Box::new(reply),
                            })
                            .await;
                        seqno += 1;
                    }
                }
            }
        }
    })
}

fn default_set_blob_ack(kv: &pb::KvServerMessage) -> Option<pb::AgentClientMessage> {
    matches!(
        kv.message,
        Some(pb::kv_server_message::Message::SetBlobArgs(_))
    )
    .then(|| kv_ack(kv.id))
}

fn decode_server_frames(chunk: &Bytes) -> VecDeque<ServerFrame> {
    connect::decode_frames(chunk)
        .expect("valid Connect frame")
        .into_iter()
        .map(|(flags, payload)| {
            if flags & connect::END_STREAM_FLAG != 0 {
                ServerFrame::EndStream(payload)
            } else {
                ServerFrame::Message(
                    pb::AgentServerMessage::decode(payload)
                        .expect("valid AgentServerMessage protobuf"),
                )
            }
        })
        .collect()
}
