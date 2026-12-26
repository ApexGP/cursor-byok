//! Renders started, placeholder, and completed Cursor Tool cards.
use serde_json::Value;

use crate::{
    cursor::{
        protocol::proto::agent::v1 as pb,
        tools::{
            codec, edit,
            kind::{
                is_mcp_auth, optional_i32, optional_str, optional_str_any, BuiltinTool,
                CONTENT_KEYS, PATH_KEYS, SEARCH_TERM_KEYS,
            },
            runtime::now_ms,
            tool_call_result::{self as tool_result, ToolCompletion},
        },
    },
    model::ToolCall,
    Error, Result,
};

use super::super::server_interaction;
use super::{execution_environment, subagent_type};

pub fn tool_started(
    call: &ToolCall,
    dynamic_mcp: Option<&pb::McpToolDefinition>,
) -> Result<pb::AgentServerMessage> {
    let tool_call = match dynamic_mcp {
        Some(definition) => render_dynamic_mcp(call, definition, false),
        None => render_tool_call(call, false)?,
    };
    Ok(server_interaction(
        pb::interaction_update::Message::ToolCallStarted(pb::ToolCallStartedUpdate {
            call_id: call.call_id.clone(),
            tool_call: Some(tool_call),
            model_call_id: call.model_call_id.clone(),
        }),
    ))
}

pub fn dynamic_mcp_placeholder(definition: &pb::McpToolDefinition, call_id: &str) -> pb::ToolCall {
    dynamic_mcp_tool_call(call_id, None, definition, false, false)
}

pub fn render_dynamic_mcp(
    call: &ToolCall,
    definition: &pb::McpToolDefinition,
    completed: bool,
) -> pb::ToolCall {
    dynamic_mcp_tool_call(
        &call.call_id,
        Some(&call.arguments),
        definition,
        true,
        completed,
    )
}

fn dynamic_mcp_tool_call(
    call_id: &str,
    arguments: Option<&Value>,
    definition: &pb::McpToolDefinition,
    started: bool,
    completed: bool,
) -> pb::ToolCall {
    let timestamp = now_ms();
    pb::ToolCall {
        hook_additional_contexts: Vec::new(),
        tool_call_id: Some(call_id.into()),
        started_at_ms: started.then_some(timestamp),
        completed_at_ms: completed.then_some(timestamp),
        tool: Some(pb::tool_call::Tool::McpToolCall(pb::McpToolCall {
            args: Some(pb::McpArgs {
                name: definition.name.clone(),
                args: arguments
                    .and_then(Value::as_object)
                    .map(codec::json_object_to_prost)
                    .unwrap_or_default(),
                tool_call_id: call_id.into(),
                provider_identifier: definition.provider_identifier.clone(),
                tool_name: definition.tool_name.clone(),
                ..Default::default()
            }),
            result: None,
            description: Some(definition.description.clone()),
        })),
    }
}

pub fn tool_completed(call: &ToolCall, completion: &ToolCompletion) -> pb::AgentServerMessage {
    server_interaction(pb::interaction_update::Message::ToolCallCompleted(
        pb::ToolCallCompletedUpdate {
            call_id: call.call_id.clone(),
            tool_call: Some(completion.tool_call().clone()),
            model_call_id: call.model_call_id.clone(),
        },
    ))
}

pub fn tool_placeholder(name: &str, call_id: &str) -> Result<pb::ToolCall> {
    use pb::tool_call::Tool;
    let tool = match BuiltinTool::parse(name) {
        Some(BuiltinTool::Shell) => Tool::ShellToolCall(pb::ShellToolCall::default()),
        Some(BuiltinTool::Delete) => Tool::DeleteToolCall(pb::DeleteToolCall::default()),
        Some(BuiltinTool::Glob) => Tool::GlobToolCall(pb::GlobToolCall::default()),
        Some(BuiltinTool::Grep) => Tool::GrepToolCall(pb::GrepToolCall::default()),
        Some(BuiltinTool::Read) => Tool::ReadToolCall(pb::ReadToolCall::default()),
        Some(BuiltinTool::TodoWrite) => {
            Tool::UpdateTodosToolCall(pb::UpdateTodosToolCall::default())
        }
        Some(BuiltinTool::StrReplace | BuiltinTool::EditNotebook | BuiltinTool::Write) => {
            Tool::EditToolCall(pb::EditToolCall::default())
        }
        Some(BuiltinTool::ReadLints) => Tool::ReadLintsToolCall(pb::ReadLintsToolCall::default()),
        Some(
            BuiltinTool::CallMcpTool | BuiltinTool::SembleSearch | BuiltinTool::SembleFindRelated,
        ) => Tool::McpToolCall(pb::McpToolCall::default()),
        Some(BuiltinTool::CreatePlan) => {
            Tool::CreatePlanToolCall(pb::CreatePlanToolCall::default())
        }
        Some(BuiltinTool::CreateGoal) => {
            Tool::CreateGoalToolCall(pb::CreateGoalToolCall::default())
        }
        Some(BuiltinTool::UpdateGoal) => {
            Tool::UpdateGoalToolCall(pb::UpdateGoalToolCall::default())
        }
        Some(BuiltinTool::WebSearch) => Tool::WebSearchToolCall(pb::WebSearchToolCall::default()),
        Some(BuiltinTool::Task) => Tool::TaskToolCall(pb::TaskToolCall::default()),
        Some(BuiltinTool::FetchMcpResource) => {
            Tool::ReadMcpResourceToolCall(pb::ReadMcpResourceToolCall::default())
        }
        Some(BuiltinTool::AskQuestion) => {
            Tool::AskQuestionToolCall(pb::AskQuestionToolCall::default())
        }
        Some(BuiltinTool::WebFetch) => Tool::WebFetchToolCall(pb::WebFetchToolCall::default()),
        Some(BuiltinTool::SwitchMode) => {
            Tool::SwitchModeToolCall(pb::SwitchModeToolCall::default())
        }
        Some(BuiltinTool::GenerateImage) => {
            Tool::GenerateImageToolCall(pb::GenerateImageToolCall::default())
        }
        Some(BuiltinTool::UpdateCurrentStep) => {
            Tool::CommunicateUpdateToolCall(pb::CommunicateUpdateToolCall::default())
        }
        Some(BuiltinTool::GetMcpTools) => {
            Tool::GetMcpToolsToolCall(pb::GetMcpToolsToolCall::default())
        }
        None => return Err(Error::Protocol(format!("unsupported tool: {name}"))),
    };
    Ok(pb::ToolCall {
        hook_additional_contexts: Vec::new(),
        tool_call_id: Some(call_id.into()),
        started_at_ms: None,
        completed_at_ms: None,
        tool: Some(tool),
    })
}

pub fn render_tool_call(call: &ToolCall, completed: bool) -> Result<pb::ToolCall> {
    if is_mcp_auth(call) {
        let server_identifier = call
            .arguments
            .get("server")
            .and_then(Value::as_str)
            .filter(|server| !server.is_empty())
            .ok_or_else(|| Error::Protocol("CallMcpTool mcp_auth is missing server".into()))?;
        let timestamp = now_ms();
        return Ok(pb::ToolCall {
            hook_additional_contexts: Vec::new(),
            tool_call_id: Some(call.call_id.clone()),
            started_at_ms: Some(timestamp),
            completed_at_ms: completed.then_some(timestamp),
            tool: Some(pb::tool_call::Tool::McpAuthToolCall(pb::McpAuthToolCall {
                args: Some(pb::McpAuthArgs {
                    server_identifier: server_identifier.into(),
                    tool_call_id: call.call_id.clone(),
                }),
                result: None,
            })),
        });
    }
    let mut output = tool_placeholder(&call.name, &call.call_id)?;
    let timestamp = now_ms();
    output.started_at_ms = Some(timestamp);
    if completed {
        output.completed_at_ms = Some(timestamp);
    }
    let kind = BuiltinTool::parse(&call.name);
    let string = |name: &str| optional_str(call, name).unwrap_or_default();
    // 与执行侧一致的参数别名兼容(如 Claude Code 习惯的 file_path),仅影响展示。
    let aliased = |names: &[&str]| optional_str_any(call, names).unwrap_or_default();
    match output.tool.as_mut() {
        Some(pb::tool_call::Tool::ShellToolCall(tool)) => {
            tool.description = optional_str(call, "description");
            tool.args = Some(pb::ShellArgs {
                command: string("command"),
                working_directory: optional_str(call, "working_directory").unwrap_or_default(),
                description: optional_str(call, "description"),
                tool_call_id: call.call_id.clone(),
                ..Default::default()
            })
        }
        Some(pb::tool_call::Tool::DeleteToolCall(tool)) => {
            tool.args = Some(pb::DeleteArgs {
                path: aliased(PATH_KEYS),
                tool_call_id: call.call_id.clone(),
            })
        }
        Some(pb::tool_call::Tool::GlobToolCall(tool)) => {
            tool.args = Some(pb::GlobToolArgs {
                target_directory: optional_str(call, "target_directory"),
                glob_pattern: string("glob_pattern"),
            })
        }
        Some(pb::tool_call::Tool::GrepToolCall(tool)) => {
            tool.args = Some(pb::GrepArgs {
                pattern: string("pattern"),
                path: optional_str(call, "path"),
                glob: optional_str(call, "glob"),
                output_mode: optional_str(call, "output_mode"),
                tool_call_id: call.call_id.clone(),
                ..Default::default()
            })
        }
        Some(pb::tool_call::Tool::ReadToolCall(tool)) => {
            tool.args = Some(pb::ReadToolArgs {
                path: aliased(PATH_KEYS),
                offset: optional_i32(call, "offset"),
                limit: optional_i32(call, "limit"),
                include_line_numbers: call
                    .arguments
                    .get("include_line_numbers")
                    .and_then(Value::as_bool),
            })
        }
        Some(pb::tool_call::Tool::UpdateTodosToolCall(tool)) => {
            tool.args = Some(pb::UpdateTodosArgs {
                todos: tool_result::todo_items(&call.arguments),
                merge: call
                    .arguments
                    .get("merge")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        }
        Some(pb::tool_call::Tool::EditToolCall(tool)) => {
            let stream_content = if kind == Some(BuiltinTool::Write) {
                aliased(CONTENT_KEYS)
            } else {
                string("new_string")
            };
            tool.args = Some(pb::EditArgs {
                path: if kind == Some(BuiltinTool::EditNotebook) {
                    string("target_notebook")
                } else {
                    aliased(PATH_KEYS)
                },
                stream_content: Some(edit::normalize_newlines(&stream_content)),
            })
        }
        Some(pb::tool_call::Tool::ReadLintsToolCall(tool)) => {
            tool.args = Some(pb::ReadLintsToolArgs {
                paths: call
                    .arguments
                    .get("paths")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            })
        }
        Some(pb::tool_call::Tool::McpToolCall(tool)) => {
            tool.description = optional_str(call, "description");
            if let Some(tool_name) = kind.and_then(BuiltinTool::semble_wire_name) {
                let mut arguments = call.arguments.as_object().cloned().unwrap_or_default();
                arguments.remove("description");
                tool.args = Some(pb::McpArgs {
                    name: tool_name.into(),
                    args: codec::json_object_to_prost(&arguments),
                    tool_call_id: call.call_id.clone(),
                    provider_identifier: "builtin-semble".into(),
                    tool_name: tool_name.into(),
                    server_identifier: "builtin-semble".into(),
                    ..Default::default()
                });
            } else {
                tool.args = Some(pb::McpArgs {
                    name: string("toolName"),
                    args: call
                        .arguments
                        .get("arguments")
                        .and_then(Value::as_object)
                        .map(codec::json_object_to_prost)
                        .unwrap_or_default(),
                    tool_call_id: call.call_id.clone(),
                    tool_name: string("toolName"),
                    server_identifier: string("server"),
                    ..Default::default()
                });
            }
        }
        Some(pb::tool_call::Tool::CreatePlanToolCall(tool)) => {
            tool.args = Some(pb::CreatePlanArgs {
                plan: string("plan"),
                todos: tool_result::todo_items(&call.arguments),
                overview: string("overview"),
                name: string("name"),
                is_project: false,
                phases: Vec::new(),
            })
        }
        Some(pb::tool_call::Tool::CreateGoalToolCall(tool)) => {
            tool.args = Some(pb::CreateGoalArgs {
                objective: string("objective"),
            })
        }
        Some(pb::tool_call::Tool::UpdateGoalToolCall(tool)) => {
            tool.args = Some(pb::UpdateGoalArgs {
                status: crate::cursor::goal::GoalHandle::status_argument(&string("status"))
                    .unwrap_or_default(),
            })
        }
        Some(pb::tool_call::Tool::WebSearchToolCall(tool)) => {
            tool.args = Some(pb::WebSearchArgs {
                search_term: aliased(SEARCH_TERM_KEYS),
                tool_call_id: call.call_id.clone(),
            })
        }
        Some(pb::tool_call::Tool::TaskToolCall(tool)) => {
            tool.args = Some(pb::TaskArgs {
                description: string("description"),
                prompt: string("prompt"),
                subagent_type: Some(subagent_type(&string("subagent_type"))),
                model: optional_str(call, "model"),
                resume: optional_str(call, "resume"),
                agent_id: None,
                attachments: call
                    .arguments
                    .get("file_attachments")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                mode: 0,
                responding_to_message_ids: Vec::new(),
                environment: execution_environment(optional_str(call, "environment").as_deref()),
                machine: None,
            })
        }
        Some(pb::tool_call::Tool::ReadMcpResourceToolCall(tool)) => {
            tool.args = Some(pb::ReadMcpResourceExecArgs {
                server: string("server"),
                uri: string("uri"),
                download_path: optional_str(call, "downloadPath"),
                tool_call_id: call.call_id.clone(),
                smart_mode_approval: None,
            })
        }
        Some(pb::tool_call::Tool::WebFetchToolCall(tool)) => {
            tool.args = Some(pb::WebFetchArgs {
                url: string("url"),
                tool_call_id: call.call_id.clone(),
            })
        }
        Some(pb::tool_call::Tool::SwitchModeToolCall(tool)) => {
            tool.args = Some(pb::SwitchModeArgs {
                target_mode_id: string("target_mode_id"),
                explanation: optional_str(call, "explanation"),
                tool_call_id: call.call_id.clone(),
            })
        }
        Some(pb::tool_call::Tool::GenerateImageToolCall(tool)) => {
            tool.args = Some(pb::GenerateImageArgs {
                description: string("description"),
                file_path: optional_str(call, "filename"),
                reference_image_paths: call
                    .arguments
                    .get("reference_image_paths")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                aspect_ratio: optional_str(call, "aspect_ratio"),
            })
        }
        Some(pb::tool_call::Tool::CommunicateUpdateToolCall(tool)) => {
            tool.args = Some(pb::CommunicateUpdateArgs {
                current_step: optional_str(call, "current_step"),
                final_summary: optional_str(call, "final_summary"),
                completed_subtitle: optional_str(call, "completed_subtitle"),
            })
        }
        Some(pb::tool_call::Tool::WriteShellStdinToolCall(tool)) => {
            tool.args = Some(pb::WriteShellStdinArgs {
                shell_id: call
                    .arguments
                    .get("shell_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default() as u32,
                chars: string("chars"),
            })
        }
        Some(pb::tool_call::Tool::GetMcpToolsToolCall(tool)) => {
            tool.args = Some(pb::GetMcpToolsArgs {
                server: optional_str(call, "server"),
                tool_name: optional_str(call, "toolName"),
                pattern: optional_str(call, "pattern"),
                tool_call_id: call.call_id.clone(),
            })
        }
        _ => {}
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::tool_placeholder;
    use crate::cursor::protocol::proto::agent::v1 as pb;

    #[test]
    fn bash_renders_as_a_shell_placeholder() {
        // The dispatcher treats `bash`/`Bash` as a Shell alias, so the streaming
        // placeholder must too; otherwise a `Bash` tool call aborts the turn with
        // `unsupported tool: bash` before it ever runs.
        for name in ["shell", "Shell", "bash", "Bash"] {
            let tool = tool_placeholder(name, "call-1").unwrap().tool;
            assert!(
                matches!(tool, Some(pb::tool_call::Tool::ShellToolCall(_))),
                "{name} should render as a Shell tool"
            );
        }
    }
}
