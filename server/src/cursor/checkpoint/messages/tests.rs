//! Verifies stable checkpoint Message encoding and recovery behavior.
use std::collections::HashSet;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

use crate::model::{
    project_messages, CanonicalMessage, ContentPart, MessageContent, ProjectedContent,
    ProjectedMessage, ProviderReplayState, Role, ToolCall, ToolResultContent, ToolRoundAssistant,
};

use super::{
    decode, decode_pending, encode::wire_message, staged_tool_round, REPLAY_ENVELOPE_PREFIX,
};

#[test]
fn pending_tool_round_is_one_complete_assistant_message_and_round_trips() {
    let replay_state = ProviderReplayState {
        provider_kind: "anthropic".into(),
        value: json!({"blocks":[{"type":"thinking","thinking":"why","signature":"sig"}]}),
    };
    let assistant = ToolRoundAssistant {
        text: "before tools".into(),
        thinking: "why".into(),
        model_call_id: "model-call".into(),
        replay_state: Some(replay_state.clone()),
    };
    let calls = vec![
        ToolCall {
            index: 0,
            call_id: "a".into(),
            model_call_id: "model-call".into(),
            name: "Read".into(),
            arguments_text: r#"{"path":"/a"}"#.into(),
            arguments: json!({"path":"/a"}),
            argument_error: Some("Read arguments are not valid JSON".into()),
        },
        ToolCall {
            index: 1,
            call_id: "b".into(),
            model_call_id: "model-call".into(),
            name: "Grep".into(),
            arguments_text: r#"{"pattern":"x"}"#.into(),
            arguments: json!({"pattern":"x"}),
            argument_error: None,
        },
    ];
    let pending = staged_tool_round(
        &assistant,
        &calls,
        "claude",
        &["Read".into(), "Grep".into()],
        &HashSet::new(),
        42,
    )
    .unwrap();
    let wire: Value = serde_json::from_str(&pending).unwrap();
    assert_eq!(wire["id"], "1");
    assert_eq!(
        wire["providerOptions"]["cursor"]["pendingToolExecutionContracts"]["a"]["toolIdentifier"],
        "READ"
    );
    assert_eq!(
        wire["providerOptions"]["cursor"]["pendingToolExecutionContracts"]["a"]["argumentError"],
        "Read arguments are not valid JSON"
    );
    assert_eq!(wire["role"], "assistant");
    assert_eq!(
        wire["providerOptions"]["cursor"]["pendingToolExecutionContracts"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        wire["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|part| part["type"] == "tool-call")
            .count(),
        2
    );

    let recovered = decode_pending(&pending).unwrap();
    assert_eq!(recovered.assistant.replay_state, Some(replay_state));
    assert_eq!(recovered.calls.len(), 2);
    assert_eq!(recovered.calls[0].call_id, "a");
    assert_eq!(
        recovered.calls[0].argument_error.as_deref(),
        Some("Read arguments are not valid JSON")
    );
    assert_eq!(recovered.calls[1].call_id, "b");
}

#[test]
fn cursor_wire_ids_are_projection_metadata_not_internal_message_ids() {
    let assistant = ProjectedMessage {
        message_id: "internal-assistant-id".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            text: "done".into(),
            thinking: String::new(),
            replay_state: None,
            calls: Vec::new(),
        },
    };
    let result = ProjectedMessage {
        message_id: "internal-result-id".into(),
        role: Role::Tool,
        content: ProjectedContent::ToolResult(ToolResultContent {
            call_id: "call-1".into(),
            name: "Read".into(),
            content: "ok".into(),
            is_error: false,
            image: None,
            provider_parts: Vec::new(),
        }),
    };

    assert_eq!(wire_message(&assistant, "model", None).unwrap()["id"], "1");
    assert_eq!(
        wire_message(&result, "model", None).unwrap()["id"],
        "call-1"
    );
}

#[test]
fn runtime_wire_identity_survives_checkpoint_hydration() {
    let wire = json!({
        "role": "user",
        "id": "runtime:subagent-completed:child-id",
        "content": "child completed",
    });
    let message = decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:blob-id:19".into(),
    )
    .unwrap();

    assert_eq!(message.message_id, "runtime:subagent-completed:child-id");
    assert_eq!(
        message.runtime_event_id.as_deref(),
        Some("subagent-completed:child-id")
    );
}

#[test]
fn request_context_identity_survives_checkpoint_hydration() {
    let wire = json!({
        "role": "user",
        "id": "request-context:digest",
        "content": "<rules>current rules</rules>",
    });
    let message = decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:blob-id:20".into(),
    )
    .unwrap();

    assert_eq!(message.message_id, "request-context:digest");
    assert_eq!(message.origin, crate::model::Origin::Prompt);
}

#[test]
fn cursor_user_image_uses_image_field() {
    let wire = json!({
        "role": "user",
        "id": "user-image",
        "content": [
            {"type":"text", "text":"look"},
            {"type":"image", "image":"AQID", "mimeType":"image/png"},
        ],
    });
    let message = decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:user-image".into(),
    )
    .unwrap();
    assert!(matches!(
        &message.content,
        MessageContent::Parts { parts }
            if parts[1] == ContentPart::Image {
                mime_type: "image/png".into(),
                data: vec![1, 2, 3],
            }
    ));

    let projected = project_messages(&[message]).unwrap();
    let encoded = wire_message(&projected[0], "model", None).unwrap();
    assert_eq!(encoded["content"][1]["image"], "AQID");
    assert!(encoded["content"][1].get("data").is_none());
}

#[test]
fn repeated_cursor_wire_ids_do_not_merge_distinct_tool_rounds() {
    fn assistant(call_id: &str, internal_id: &str) -> CanonicalMessage {
        let wire = json!({
            "role": "assistant",
            "id": "1",
            "content": [{
                "type": "tool-call",
                "toolCallId": call_id,
                "toolName": "Read",
                "args": {"path": format!("/{call_id}")},
            }],
        });
        decode(
            serde_json::to_vec(&wire).unwrap().as_slice(),
            internal_id.into(),
        )
        .unwrap()
    }
    fn result(call_id: &str, internal_id: &str) -> CanonicalMessage {
        let wire = json!({
            "role": "tool",
            "id": call_id,
            "content": [{
                "type": "tool-result",
                "toolCallId": call_id,
                "toolName": "Read",
                "result": "ok",
            }],
        });
        decode(
            serde_json::to_vec(&wire).unwrap().as_slice(),
            internal_id.into(),
        )
        .unwrap()
    }

    let messages = vec![
        assistant("a", "cursor-root:a"),
        result("a", "cursor-root:a-result"),
        assistant("b", "cursor-root:b"),
        result("b", "cursor-root:b-result"),
    ];
    assert_ne!(messages[0].message_id, messages[2].message_id);
    let projected = project_messages(&messages).unwrap();
    assert_eq!(projected.len(), 4);
    assert!(matches!(
        &projected[0].content,
        ProjectedContent::Assistant { calls, .. } if calls[0].call_id == "a"
    ));
    assert!(matches!(
        &projected[2].content,
        ProjectedContent::Assistant { calls, .. } if calls[0].call_id == "b"
    ));
}

#[test]
fn opaque_cursor_reasoning_signature_round_trips_without_decoding() {
    let signature = "opaque-url-safe_signature-value";
    let wire = json!({
        "role": "assistant",
        "id": "1",
        "content": [{"type":"reasoning", "text":"", "signature":signature}],
    });
    let message = decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:opaque".into(),
    )
    .unwrap();
    let MessageContent::Assistant { replay_state, .. } = &message.content else {
        panic!("expected assistant");
    };
    assert_eq!(
        replay_state.as_ref().unwrap().provider_kind,
        "cursor_opaque"
    );
    let projected = project_messages(&[message]).unwrap();
    let encoded = wire_message(&projected[0], "model", None).unwrap();
    assert_eq!(encoded["content"][0]["signature"], signature);
}

#[test]
fn cursor_image_decoding_accepts_the_stored_shapes() {
    let bytes = vec![
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0,
    ];
    let encoded = STANDARD.encode(&bytes);
    let cases = [
        json!({"type":"image","image":encoded.clone(),"mimeType":"image/png"}),
        json!({"type":"image","data":encoded.clone(),"mimeType":"image/png"}),
        json!({"type":"image","image":format!("data:image/png;base64,{encoded}")}),
        json!({"type":"image","image":{"__type":"Uint8Array","hex":hex::encode(&bytes)}}),
    ];
    for part in cases {
        let wire = json!({"role":"user","id":"image","content":[part]});
        let message = decode(
            serde_json::to_vec(&wire).unwrap().as_slice(),
            "cursor-root:image".into(),
        )
        .unwrap();
        let MessageContent::Parts { parts } = &message.content else {
            panic!("expected image parts");
        };
        assert_eq!(
            parts[0],
            ContentPart::Image {
                mime_type: "image/png".into(),
                data: bytes.clone(),
            }
        );
    }
}

#[test]
fn cursor_image_decoding_sniffs_missing_or_non_image_mime() {
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0];
    let wire = json!({
        "role": "user",
        "id": "image",
        "content": [{
            "type": "image",
            "data": STANDARD.encode(&jpeg),
            "mimeType": "application/octet-stream",
        }],
    });
    let message = decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:image".into(),
    )
    .unwrap();
    let MessageContent::Parts { parts } = &message.content else {
        panic!("expected image parts");
    };
    assert_eq!(
        parts[0],
        ContentPart::Image {
            mime_type: "image/jpeg".into(),
            data: jpeg,
        }
    );
}

#[test]
fn cursor_image_without_bytes_is_rejected() {
    let wire = json!({
        "role": "user",
        "id": "image",
        "content": [{"type": "image", "mimeType": "image/png"}],
    });
    assert!(decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:image".into(),
    )
    .is_err());
}

#[test]
fn multiple_opaque_reasoning_signatures_round_trip_as_separate_parts() {
    let wire = json!({
        "role": "assistant",
        "id": "1",
        "content": [
            {"type": "reasoning", "text": "first ", "signature": "sig-1"},
            {"type": "reasoning", "text": "second", "signature": "sig-2"},
        ],
    });
    let message = decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:multi-signature".into(),
    )
    .unwrap();
    let MessageContent::Assistant {
        thinking,
        replay_state,
        ..
    } = &message.content
    else {
        panic!("expected assistant");
    };
    assert_eq!(thinking, "first second");
    assert_eq!(
        replay_state.as_ref().unwrap().provider_kind,
        "cursor_opaque"
    );

    let projected = project_messages(&[message]).unwrap();
    let encoded = wire_message(&projected[0], "model", None).unwrap();
    let content = encoded["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["text"], "first second");
    assert_eq!(content[0]["signature"], "sig-1");
    assert_eq!(content[1]["text"], "");
    assert_eq!(content[1]["signature"], "sig-2");
}

fn replay_envelope(state: &ProviderReplayState) -> String {
    format!(
        "{REPLAY_ENVELOPE_PREFIX}{}",
        STANDARD.encode(serde_json::to_vec(state).unwrap())
    )
}

fn decode_merged_signatures(
    first: &ProviderReplayState,
    second: &ProviderReplayState,
) -> ProviderReplayState {
    let wire = json!({
        "role": "assistant",
        "id": "1",
        "content": [
            {"type": "reasoning", "text": "one", "signature": replay_envelope(first)},
            {"type": "reasoning", "text": "two", "signature": replay_envelope(second)},
        ],
    });
    let message = decode(
        serde_json::to_vec(&wire).unwrap().as_slice(),
        "cursor-root:merged-signature".into(),
    )
    .unwrap();
    let MessageContent::Assistant {
        thinking,
        replay_state,
        ..
    } = &message.content
    else {
        panic!("expected assistant");
    };
    assert_eq!(thinking, "onetwo");
    replay_state.as_ref().unwrap().clone()
}

#[test]
fn multiple_provider_signatures_merge_into_one_state() {
    let state = decode_merged_signatures(
        &ProviderReplayState {
            provider_kind: "anthropic".into(),
            value: json!({"blocks": [{"type": "thinking", "signature": "a"}]}),
        },
        &ProviderReplayState {
            provider_kind: "anthropic".into(),
            value: json!({"blocks": [{"type": "thinking", "signature": "b"}]}),
        },
    );
    assert_eq!(state.provider_kind, "anthropic");
    assert_eq!(state.value["blocks"].as_array().unwrap().len(), 2);
}

#[test]
fn chat_reasoning_content_signatures_concatenate() {
    let state = decode_merged_signatures(
        &ProviderReplayState {
            provider_kind: "openai_chat".into(),
            value: json!({"reasoning_content": "a"}),
        },
        &ProviderReplayState {
            provider_kind: "openai_chat".into(),
            value: json!({"reasoning_content": "b"}),
        },
    );
    assert_eq!(state.provider_kind, "openai_chat");
    assert_eq!(state.value["reasoning_content"], "ab");
}

#[test]
fn responses_reasoning_items_merge() {
    let state = decode_merged_signatures(
        &ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: json!({"items": [{"id": "1"}]}),
        },
        &ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: json!({"items": [{"id": "2"}]}),
        },
    );
    assert_eq!(state.provider_kind, "openai_responses");
    assert_eq!(state.value["items"].as_array().unwrap().len(), 2);
}
