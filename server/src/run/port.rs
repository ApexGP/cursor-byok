//! Defines the channel boundary between a Run and its adapter.

use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::model::RunId;

use super::{RunCommand, RunEvent, RunFailure, RunHandle, RunPhaseControl};

pub struct RunPort {
    pub commands: mpsc::UnboundedReceiver<RunCommand>,
    pub events: mpsc::Sender<RunEvent>,
    pub(crate) phase: RunPhaseControl,
    pub(crate) abort_failure: Arc<Mutex<Option<RunFailure>>>,
}

impl RunPort {
    pub(crate) fn take_abort_failure(&self) -> Option<RunFailure> {
        self.abort_failure.lock().take()
    }
}

pub struct RunSession {
    pub events: mpsc::Receiver<RunEvent>,
}

pub fn channel(run_id: RunId, capacity: usize) -> (RunPort, RunSession, RunHandle) {
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::channel(capacity);
    let phase = RunPhaseControl::new();
    let cancellation = CancellationToken::new();
    let abort_failure = Arc::new(Mutex::new(None));
    let handle = RunHandle::new(
        run_id,
        phase.clone(),
        commands_tx,
        cancellation,
        abort_failure.clone(),
    );
    (
        RunPort {
            commands: commands_rx,
            events: events_tx,
            phase,
            abort_failure,
        },
        RunSession { events: events_rx },
        handle,
    )
}
