//! Encodes Tool execution requests sent to Cursor.
mod files;
mod mcp;
mod shell;
mod task;

use serde_json::{Map, Value};

use crate::{
    cursor::{
        protocol::proto::agent::v1 as pb,
        tools::{
            kind::{normalize_tool_key, BuiltinTool},
            runtime::ExecContext,
        },
    },
    model::ToolCall,
    Error, Result,
};

pub(crate) use files::edit_read_request;
pub(super) use files::edit_write_request;
pub(crate) use mcp::mcp_meta_request;
pub use mcp::{mcp_request, mcp_state_request};

pub fn request(id: u32, call: &ToolCall, context: &ExecContext) -> Result<pb::AgentServerMessage> {
    let message = match BuiltinTool::parse(&call.name) {
        Some(BuiltinTool::Shell) => shell::args(call, context)?,
        Some(BuiltinTool::Read) => files::read_args(call)?,
        Some(BuiltinTool::Delete) => files::delete_args(call)?,
        Some(BuiltinTool::Grep) => files::grep_args(call)?,
        Some(BuiltinTool::Glob) => files::glob_args(call),
        Some(BuiltinTool::ReadLints) => files::read_lints_args(call),
        Some(BuiltinTool::Task) => task::args(call, context)?,
        Some(BuiltinTool::FetchMcpResource) => mcp::fetch_resource_args(call)?,
        _ => {
            return Err(Error::Protocol(format!(
                "tool {} is not executed through ExecServerMessage",
                normalize_tool_key(&call.name)
            )))
        }
    };
    let accept_hook_additional_contexts =
        if matches!(&message, pb::exec_server_message::Message::SubagentArgs(_)) {
            Some(false)
        } else {
            Some(true)
        };
    Ok(server_message(
        id,
        call,
        message,
        accept_hook_additional_contexts,
    ))
}

pub fn abort(id: u32) -> pb::AgentServerMessage {
    pb::AgentServerMessage {
        ttft_breakdown: None,
        message: Some(pb::agent_server_message::Message::ExecServerControlMessage(
            pb::ExecServerControlMessage {
                message: Some(pb::exec_server_control_message::Message::Abort(
                    pb::ExecServerAbort { id },
                )),
            },
        )),
    }
}

pub(super) fn server_message(
    id: u32,
    call: &ToolCall,
    message: pb::exec_server_message::Message,
    accept_hook_additional_contexts: Option<bool>,
) -> pb::AgentServerMessage {
    pb::AgentServerMessage {
        ttft_breakdown: None,
        message: Some(pb::agent_server_message::Message::ExecServerMessage(
            pb::ExecServerMessage {
                id,
                exec_id: call.call_id.clone(),
                span_context: None,
                accept_hook_additional_contexts,
                message: Some(message),
            },
        )),
    }
}

pub(crate) fn json_object_to_prost(
    value: &Map<String, Value>,
) -> std::collections::HashMap<String, prost_types::Value> {
    value
        .iter()
        .map(|(key, value)| (key.clone(), prost_value(value)))
        .collect()
}

fn prost_value(value: &Value) -> prost_types::Value {
    use prost_types::{value::Kind, ListValue, Struct, Value as ProstValue};
    let kind = match value {
        Value::Null => Kind::NullValue(0),
        Value::Bool(v) => Kind::BoolValue(*v),
        Value::Number(v) => Kind::NumberValue(v.as_f64().unwrap_or_default()),
        Value::String(v) => Kind::StringValue(v.clone()),
        Value::Array(v) => Kind::ListValue(ListValue {
            values: v.iter().map(prost_value).collect(),
        }),
        Value::Object(v) => Kind::StructValue(Struct {
            fields: json_object_to_prost(v).into_iter().collect(),
        }),
    };
    ProstValue { kind: Some(kind) }
}
