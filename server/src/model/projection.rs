//! Projects canonical Messages into provider-visible model input.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

use super::{
    merge_replay_state, normalize_tool_name, CanonicalMessage, ContentPart, MessageContent,
    ProviderReplayState, Role, ToolCallContent, ToolResultContent,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum ProjectedContent {
    Parts(Vec<ContentPart>),
    Assistant {
        text: String,
        thinking: String,
        replay_state: Option<ProviderReplayState>,
        calls: Vec<ToolCallContent>,
    },
    ToolResult(ToolResultContent),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProjectedMessage {
    pub message_id: String,
    pub role: Role,
    pub content: ProjectedContent,
}

pub fn project_messages(messages: &[CanonicalMessage]) -> Result<Vec<ProjectedMessage>> {
    let mut projected = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        if let Some((group, next)) = project_tool_round(messages, index)? {
            projected.extend(group);
            index = next;
        } else {
            projected.push(project_message(&messages[index]));
            index += 1;
        }
    }
    Ok(projected)
}

fn project_tool_round(
    messages: &[CanonicalMessage],
    start: usize,
) -> Result<Option<(Vec<ProjectedMessage>, usize)>> {
    let MessageContent::Assistant {
        tool_round_id: Some(group_id),
        tool_calls,
        ..
    } = &messages[start].content
    else {
        return Ok(None);
    };
    if tool_calls.is_empty() {
        return Ok(None);
    }

    let mut cursor = start;
    let mut text = String::new();
    let mut thinking = String::new();
    let mut replay_state = None;
    let mut calls = Vec::new();
    let mut results = Vec::new();
    let mut result_ids = HashSet::new();

    while cursor < messages.len() {
        let MessageContent::Assistant {
            text: part_text,
            thinking: part_thinking,
            tool_round_id: Some(candidate_group),
            replay_state: part_replay,
            tool_calls: part_calls,
        } = &messages[cursor].content
        else {
            break;
        };
        if candidate_group != group_id || part_calls.is_empty() {
            break;
        }
        text.push_str(part_text);
        thinking.push_str(part_thinking);
        if let Some(part_replay) = part_replay {
            merge_replay_state(&mut replay_state, part_replay.clone());
        }
        calls.extend(part_calls.iter().map(normalized_tool_call));
        cursor += 1;

        while cursor < messages.len() {
            let MessageContent::ToolResult(result) = &messages[cursor].content else {
                break;
            };
            if !calls
                .iter()
                .any(|call| call_id_matches(&call.call_id, &result.call_id))
            {
                break;
            }
            if !result_ids.insert(result.call_id.clone()) {
                return Err(Error::Protocol(format!(
                    "duplicate tool result call_id: {}",
                    result.call_id
                )));
            }
            results.push((messages[cursor].message_id.clone(), result.clone()));
            cursor += 1;
        }
    }

    calls.sort_by_key(|call| call.index);
    let mut paired_calls = Vec::with_capacity(calls.len());
    for mut call in calls {
        let Some(result) = results
            .iter()
            .find(|(_, result)| call_id_matches(&call.call_id, &result.call_id))
        else {
            continue;
        };
        // Interrupted Cursor turns can store two ids in one field. The
        // provider transcript must use the id the result was stored under.
        call.call_id = result.1.call_id.clone();
        paired_calls.push(call);
    }

    let mut output = Vec::with_capacity(results.len() + 1);
    if !paired_calls.is_empty()
        || !text.is_empty()
        || !thinking.is_empty()
        || replay_state.is_some()
    {
        output.push(ProjectedMessage {
            message_id: messages[start].message_id.clone(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text,
                thinking,
                replay_state,
                calls: paired_calls,
            },
        });
    }
    output.extend(
        results
            .into_iter()
            .map(|(message_id, result)| ProjectedMessage {
                message_id,
                role: Role::Tool,
                content: ProjectedContent::ToolResult(normalized_tool_result(&result)),
            }),
    );
    Ok(Some((output, cursor)))
}

fn project_message(message: &CanonicalMessage) -> ProjectedMessage {
    let content = match &message.content {
        MessageContent::Parts { parts } => ProjectedContent::Parts(parts.clone()),
        MessageContent::Assistant {
            text,
            thinking,
            replay_state,
            tool_calls,
            ..
        } => ProjectedContent::Assistant {
            text: text.clone(),
            thinking: thinking.clone(),
            replay_state: replay_state.clone(),
            calls: tool_calls.iter().map(normalized_tool_call).collect(),
        },
        MessageContent::ToolResult(result) => {
            ProjectedContent::ToolResult(normalized_tool_result(result))
        }
    };
    ProjectedMessage {
        message_id: message.message_id.clone(),
        role: message.role.clone(),
        content,
    }
}

fn call_id_matches(call_id: &str, result_id: &str) -> bool {
    call_id == result_id
        || call_id.split_whitespace().any(|token| token == result_id)
        || result_id.split_whitespace().any(|token| token == call_id)
}

fn normalized_tool_call(call: &ToolCallContent) -> ToolCallContent {
    let mut call = call.clone();
    call.name = normalize_tool_name(&call.name);
    call
}

fn normalized_tool_result(result: &ToolResultContent) -> ToolResultContent {
    let mut result = result.clone();
    result.name = normalize_tool_name(&result.name);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Origin;
    use serde_json::json;

    fn assistant_with_calls(call_ids: &[&str]) -> CanonicalMessage {
        CanonicalMessage {
            message_id: "assistant".into(),
            role: Role::Assistant,
            origin: Origin::Assistant,
            content: MessageContent::Assistant {
                text: String::new(),
                thinking: String::new(),
                tool_round_id: Some(crate::model::ToolRoundId::new("round")),
                replay_state: None,
                tool_calls: call_ids
                    .iter()
                    .enumerate()
                    .map(|(index, call_id)| ToolCallContent {
                        index,
                        call_id: (*call_id).into(),
                        name: "Read".into(),
                        arguments: json!({}),
                    })
                    .collect(),
            },
            runtime_event_id: None,
        }
    }

    fn tool_message(call_id: &str) -> CanonicalMessage {
        CanonicalMessage {
            message_id: format!("result-{call_id}"),
            role: Role::Tool,
            origin: Origin::Tool,
            content: MessageContent::ToolResult(ToolResultContent {
                call_id: call_id.into(),
                name: "Read".into(),
                content: "ok".into(),
                is_error: false,
                image: None,
                provider_parts: Vec::new(),
            }),
            runtime_event_id: None,
        }
    }

    #[test]
    fn unpaired_tool_calls_are_dropped_instead_of_failing_the_turn() {
        let messages = [
            assistant_with_calls(&["call-1", "call-2"]),
            tool_message("call-1"),
        ];
        let projected = project_messages(&messages).unwrap();
        assert_eq!(projected.len(), 2);
        let ProjectedContent::Assistant { calls, .. } = &projected[0].content else {
            panic!("expected assistant projection");
        };
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].call_id, "call-1");
    }

    #[test]
    fn an_assistant_with_only_an_orphan_call_is_dropped() {
        let messages = [assistant_with_calls(&["call-2"])];
        assert!(project_messages(&messages).unwrap().is_empty());
    }

    #[test]
    fn a_tool_call_id_split_across_lines_matches_its_result() {
        let messages = [
            assistant_with_calls(&["call-1\nfc_1"]),
            tool_message("fc_1"),
        ];
        let projected = project_messages(&messages).unwrap();
        let ProjectedContent::Assistant { calls, .. } = &projected[0].content else {
            panic!("expected assistant projection");
        };
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].call_id, "fc_1");
        let ProjectedContent::ToolResult(result) = &projected[1].content else {
            panic!("expected tool result");
        };
        assert_eq!(result.call_id, "fc_1");
    }

    #[test]
    fn duplicate_tool_results_are_still_rejected() {
        let messages = [
            assistant_with_calls(&["call-1"]),
            tool_message("call-1"),
            tool_message("call-1"),
        ];
        assert!(project_messages(&messages).is_err());
    }

    #[test]
    fn tool_names_are_normalized_before_provider_dispatch() {
        let messages = [CanonicalMessage {
            message_id: "assistant-1".into(),
            role: Role::Assistant,
            origin: Origin::Assistant,
            content: MessageContent::Assistant {
                text: String::new(),
                thinking: String::new(),
                tool_round_id: None,
                replay_state: None,
                tool_calls: vec![ToolCallContent {
                    index: 0,
                    call_id: "call-1".into(),
                    name: "multi_tool_use.parallel".into(),
                    arguments: json!({}),
                }],
            },
            runtime_event_id: None,
        }];

        let projected = project_messages(&messages).unwrap();
        let ProjectedContent::Assistant { calls, .. } = &projected[0].content else {
            panic!("expected assistant projection");
        };
        assert_eq!(calls[0].name, "multi_tool_use_parallel");
    }
}
