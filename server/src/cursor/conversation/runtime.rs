//! Spawns the per-transport conversation actor.

use tokio::sync::mpsc;

use crate::cursor::transport::TransportHandle;

use super::{actor::ConversationActor, ConversationRegistry, TransportCommand};

pub struct ConversationRuntime;

impl ConversationRuntime {
    pub(crate) fn spawn(
        registry: ConversationRegistry,
        handle: TransportHandle,
        receiver: mpsc::Receiver<TransportCommand>,
    ) {
        tokio::spawn(async move {
            ConversationActor::new(registry, handle, receiver)
                .run()
                .await;
        });
    }
}
