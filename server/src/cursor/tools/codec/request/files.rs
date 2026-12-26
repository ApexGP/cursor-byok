//! Encodes file, search, diagnostics, and edit execution requests sent to Cursor.
use serde_json::Value;

use crate::{
    cursor::{
        protocol::proto::agent::v1 as pb,
        tools::{
            edit::{self, EditWrite},
            kind::{optional_i32, optional_str, required_str, required_str_any, PATH_KEYS},
        },
    },
    model::ToolCall,
    Result,
};

use super::server_message;

pub(super) fn read_args(call: &ToolCall) -> Result<pb::exec_server_message::Message> {
    Ok(pb::exec_server_message::Message::ReadArgs(pb::ReadArgs {
        // Claude 系模型常按 Claude Code 习惯输出别名参数(如 file_path),逐个回退兼容。
        path: required_str_any(call, PATH_KEYS)?,
        tool_call_id: call.call_id.clone(),
        offset: optional_i32(call, "offset"),
        limit: call
            .arguments
            .get("limit")
            .and_then(Value::as_u64)
            .map(|value| value as u32),
        encoding_hint: optional_str(call, "encoding_hint"),
    }))
}

pub(super) fn delete_args(call: &ToolCall) -> Result<pb::exec_server_message::Message> {
    Ok(pb::exec_server_message::Message::DeleteArgs(
        pb::DeleteArgs {
            path: required_str_any(call, PATH_KEYS)?,
            tool_call_id: call.call_id.clone(),
        },
    ))
}

pub(super) fn grep_args(call: &ToolCall) -> Result<pb::exec_server_message::Message> {
    Ok(pb::exec_server_message::Message::GrepArgs(pb::GrepArgs {
        pattern: required_str(call, "pattern")?,
        path: optional_str(call, "path"),
        glob: optional_str(call, "glob"),
        output_mode: optional_str(call, "output_mode"),
        context_before: optional_i32(call, "-B"),
        context_after: optional_i32(call, "-A"),
        context: optional_i32(call, "-C"),
        case_insensitive: call.arguments.get("-i").and_then(Value::as_bool),
        r#type: optional_str(call, "type"),
        head_limit: optional_i32(call, "head_limit"),
        multiline: call.arguments.get("multiline").and_then(Value::as_bool),
        sort: optional_str(call, "sort"),
        sort_ascending: call
            .arguments
            .get("sort_ascending")
            .and_then(Value::as_bool),
        tool_call_id: call.call_id.clone(),
        sandbox_policy: None,
        offset: optional_i32(call, "offset"),
    }))
}

pub(super) fn glob_args(call: &ToolCall) -> pb::exec_server_message::Message {
    pb::exec_server_message::Message::GrepArgs(pb::GrepArgs {
        pattern: String::new(),
        path: optional_str(call, "target_directory"),
        glob: optional_str(call, "glob_pattern"),
        output_mode: Some("files_with_matches".into()),
        tool_call_id: call.call_id.clone(),
        ..Default::default()
    })
}

pub(super) fn read_lints_args(call: &ToolCall) -> pb::exec_server_message::Message {
    pb::exec_server_message::Message::DiagnosticsArgs(pb::DiagnosticsArgs {
        path: call
            .arguments
            .get("paths")
            .and_then(Value::as_array)
            .and_then(|paths| paths.first())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        tool_call_id: call.call_id.clone(),
    })
}

pub(crate) fn edit_read_request(id: u32, call: &ToolCall) -> Result<pb::AgentServerMessage> {
    Ok(server_message(
        id,
        call,
        pb::exec_server_message::Message::ReadArgs(pb::ReadArgs {
            path: edit::path(call)?,
            tool_call_id: call.call_id.clone(),
            ..Default::default()
        }),
        Some(true),
    ))
}

pub(crate) fn edit_write_request(
    id: u32,
    call: &ToolCall,
    write: &EditWrite,
) -> Result<pb::AgentServerMessage> {
    Ok(server_message(
        id,
        call,
        pb::exec_server_message::Message::WriteArgs(pb::WriteArgs {
            path: edit::path(call)?,
            file_text: write.after.clone(),
            tool_call_id: call.call_id.clone(),
            return_file_content_after_write: false,
            file_bytes: Vec::new(),
            encoding_hint: None,
        }),
        Some(true),
    ))
}
