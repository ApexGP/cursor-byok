//! Defines Run events and terminal outcomes.

use std::time::Duration;

use tokio::sync::oneshot;

use crate::model::{CheckpointId, ToolCall, ToolRoundId, Usage};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunFailure {
    Protocol(String),
    Provider {
        message: String,
        http_status: Option<u16>,
    },
    Store(String),
    Client(String),
}

impl RunFailure {
    pub fn provider(message: impl Into<String>) -> Self {
        Self::Provider {
            message: message.into(),
            http_status: None,
        }
    }

    pub fn provider_with_status(http_status: u16, message: impl Into<String>) -> Self {
        Self::Provider {
            message: message.into(),
            http_status: Some(http_status),
        }
    }

    pub fn provider_http_status(&self) -> Option<u16> {
        match self {
            Self::Provider { http_status, .. } => *http_status,
            _ => None,
        }
    }

    pub fn category(&self) -> &'static str {
        match self {
            Self::Protocol(_) => "protocol",
            Self::Provider { .. } => "provider",
            Self::Store(_) => "store",
            Self::Client(_) => "client",
        }
    }
}

impl From<crate::Error> for RunFailure {
    fn from(error: crate::Error) -> Self {
        use crate::Error;
        match error {
            Error::Protocol(message) | Error::Config(message) => Self::Protocol(message),
            Error::Provider {
                message,
                http_status,
            } => Self::Provider {
                message,
                http_status,
            },
            Error::Process(message) => Self::Store(format!("process error: {message}")),
            Error::Store(message) => Self::Store(message),
            Error::Cancelled => Self::Client("run was cancelled".into()),
            Error::Http(error) => Self::Provider {
                http_status: error.status().map(|status| status.as_u16()),
                message: error.to_string(),
            },
            Error::Database(error) => Self::Store(error.to_string()),
            Error::Migration(error) => Self::Store(error.to_string()),
            Error::MigrationTimeout {
                stage,
                timeout_seconds,
            } => Self::Store(format!(
                "database migration stage '{stage}' timed out after {timeout_seconds} seconds"
            )),
            Error::Io(error) => Self::Store(error.to_string()),
            Error::Decode(error) => Self::Protocol(error.to_string()),
            Error::Encode(error) => Self::Protocol(error.to_string()),
            Error::Json(error) => Self::Protocol(error.to_string()),
            Error::NotFound(resource) => Self::Store(format!("{resource} not found")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Completed,
    Cancelled,
    Failed(RunFailure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitCause {
    InitialMessages,
    ToolRoundStarted(ToolRoundId),
    ToolResult { call_id: String, interrupted: bool },
    FinalTurn,
    Compaction { summary: String },
    RuntimeEvent { event_id: String },
}

#[derive(Debug)]
pub enum CommitBarrier {
    None,
    BeforeContinue(oneshot::Sender<std::result::Result<(), String>>),
}

impl CommitBarrier {
    pub fn before_continue() -> (Self, oneshot::Receiver<std::result::Result<(), String>>) {
        let (sender, receiver) = oneshot::channel();
        (Self::BeforeContinue(sender), receiver)
    }

    pub fn is_required(&self) -> bool {
        matches!(self, Self::BeforeContinue(_))
    }

    pub fn complete(self, result: std::result::Result<(), String>) {
        if let Self::BeforeContinue(sender) = self {
            let _ = sender.send(result);
        }
    }
}

#[derive(Debug)]
pub struct MessagesCommitted {
    pub checkpoint_id: CheckpointId,
    pub tool_round_version: u64,
    pub cause: CommitCause,
    pub barrier: CommitBarrier,
}

#[derive(Debug)]
pub enum RunEvent {
    AutoCompactionStarted,
    AutoCompactionCompleted,
    CycleInterrupted,
    ModelAttemptFailed {
        attempt: u32,
        message: String,
    },
    TextStart,
    TextDelta(String),
    TextEnd,
    ThinkingStart,
    ThinkingDelta(String),
    ThinkingEnd {
        duration: Duration,
    },
    ToolCallStart {
        index: usize,
        call_id: String,
        name: String,
        model_call_id: String,
    },
    ToolCallArgumentsDelta {
        index: usize,
        delta: String,
    },
    ToolCallEnd {
        index: usize,
    },
    UsageSnapshot(Usage),
    Usage(Usage),
    ExecuteToolRound {
        round_id: ToolRoundId,
        calls: Vec<ToolCall>,
    },
    MessagesCommitted(MessagesCommitted),
    Ended(RunOutcome),
}
