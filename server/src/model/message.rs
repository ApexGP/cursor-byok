//! Defines canonical append-only Conversation Messages.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ToolImageReference, ToolRoundId};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Prompt,
    User,
    Runtime,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolCallContent {
    pub index: usize,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolResultContent {
    pub call_id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ToolImageReference>,
    #[serde(skip)]
    pub provider_parts: Vec<ContentPart>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProviderReplayState {
    pub provider_kind: String,
    pub value: Value,
}

/// Folds a second reasoning signature into the single provider-replay slot.
/// Cursor histories written by one model can carry several signed reasoning
/// parts; dropping the later states would break provider replay, so same-kind
/// states are merged. Different providers in one assistant message are not
/// expected and keep the first state.
pub(crate) fn merge_replay_state(
    target: &mut Option<ProviderReplayState>,
    incoming: ProviderReplayState,
) {
    let Some(existing) = target.as_mut() else {
        *target = Some(incoming);
        return;
    };
    if existing.provider_kind != incoming.provider_kind {
        return;
    }
    match existing.provider_kind.as_str() {
        "anthropic" => append_state_array(existing, incoming, "blocks"),
        "openai_responses" => append_state_array(existing, incoming, "items"),
        "openai_chat" => append_state_text(existing, incoming, "reasoning_content"),
        "cursor_opaque" => {
            let mut signatures = opaque_signatures(existing);
            signatures.extend(opaque_signatures(&incoming));
            if let Some(state) = opaque_replay_state(signatures) {
                *existing = state;
            }
        }
        _ => {}
    }
}

/// Cursor-opaque signatures have no provider meaning, so they are kept in
/// order and re-emitted as separate reasoning parts. A single signature keeps
/// the historical string shape.
pub(crate) fn opaque_replay_state(signatures: Vec<String>) -> Option<ProviderReplayState> {
    match signatures.len() {
        0 => None,
        1 => Some(ProviderReplayState {
            provider_kind: "cursor_opaque".into(),
            value: Value::String(signatures.into_iter().next().unwrap_or_default()),
        }),
        _ => Some(ProviderReplayState {
            provider_kind: "cursor_opaque".into(),
            value: Value::Array(signatures.into_iter().map(Value::String).collect()),
        }),
    }
}

pub(crate) fn opaque_signatures(state: &ProviderReplayState) -> Vec<String> {
    if state.provider_kind != "cursor_opaque" {
        return Vec::new();
    }
    match &state.value {
        Value::String(signature) => vec![signature.clone()],
        Value::Array(values) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn append_state_array(
    existing: &mut ProviderReplayState,
    incoming: ProviderReplayState,
    key: &str,
) {
    let Some(target) = existing.value.get_mut(key).and_then(Value::as_array_mut) else {
        return;
    };
    if let Some(items) = incoming.value.get(key).and_then(Value::as_array) {
        target.extend(items.iter().cloned());
    }
}

fn append_state_text(existing: &mut ProviderReplayState, incoming: ProviderReplayState, key: &str) {
    let Some(text) = incoming.value.get(key).and_then(Value::as_str) else {
        return;
    };
    let Some(object) = existing.value.as_object_mut() else {
        return;
    };
    match object.get(key).and_then(Value::as_str) {
        Some(current) => {
            let mut joined = current.to_string();
            joined.push_str(text);
            object.insert(key.into(), Value::String(joined));
        }
        None => {
            object.insert(key.into(), Value::String(text.into()));
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageContent {
    Parts {
        parts: Vec<ContentPart>,
    },
    Assistant {
        text: String,
        thinking: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_round_id: Option<ToolRoundId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay_state: Option<ProviderReplayState>,
        tool_calls: Vec<ToolCallContent>,
    },
    ToolResult(ToolResultContent),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CanonicalMessage {
    pub message_id: String,
    pub role: Role,
    pub origin: Origin,
    pub content: MessageContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_event_id: Option<String>,
}

impl CanonicalMessage {
    pub fn text(
        message_id: impl Into<String>,
        role: Role,
        origin: Origin,
        text: impl Into<String>,
    ) -> Self {
        Self {
            message_id: message_id.into(),
            role,
            origin,
            content: MessageContent::Parts {
                parts: vec![ContentPart::Text { text: text.into() }],
            },
            runtime_event_id: None,
        }
    }

    pub fn parts(
        message_id: impl Into<String>,
        role: Role,
        origin: Origin,
        parts: Vec<ContentPart>,
    ) -> Self {
        Self {
            message_id: message_id.into(),
            role,
            origin,
            content: MessageContent::Parts { parts },
            runtime_event_id: None,
        }
    }
}

mod base64_bytes {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&STANDARD.encode(data))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeEvent {
    pub event_id: String,
    pub text: String,
}

impl RuntimeEvent {
    pub fn into_message(self) -> CanonicalMessage {
        CanonicalMessage {
            message_id: format!("runtime:{}", self.event_id),
            role: Role::User,
            origin: Origin::Runtime,
            content: MessageContent::Parts {
                parts: vec![ContentPart::Text { text: self.text }],
            },
            runtime_event_id: Some(self.event_id),
        }
    }
}
