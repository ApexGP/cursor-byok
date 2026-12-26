//! Tool dispatch, MCP routing, completion gating, and transport tool-round tests.

mod exec_dispatch;
mod mcp_dispatch;
mod mcp_transport;
mod transport;

use std::collections::HashMap;

use cursor_server::{
    cursor::{
        protocol::proto::agent::v1 as pb,
        tools::runtime::{ExecContext, McpRoute},
    },
    model::ToolCall,
};
use serde_json::json;

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall {
        index: 0,
        call_id: id.into(),
        model_call_id: "model:0".into(),
        name: name.into(),
        arguments_text: "{}".into(),
        arguments: json!({}),
        argument_error: None,
    }
}

fn exec_context() -> ExecContext {
    ExecContext {
        conversation_id: "conversation".into(),
        root_conversation_id: "conversation".into(),
        default_subagent_model: "model".into(),
        subagent_overrides: Vec::new(),
        subagent_models: Default::default(),
        subagent_model_choices: Default::default(),
        terminals_folder: "/tmp/terminals".into(),
        workspace_paths: Vec::new(),
        admin_command_denylist: Vec::new(),
        allow_subagents: true,
        subagents_disabled: false,
        mcp_routes: HashMap::new(),
        agent_session_id: None,
        goal: Default::default(),
    }
}

fn mcp_context(server: &str, provider: &str, tool: &str) -> ExecContext {
    let mut context = exec_context();
    context.mcp_routes.insert(
        (server.into(), tool.into()),
        McpRoute {
            name: format!("{server}-{tool}"),
            provider_identifier: provider.into(),
            tool_name: tool.into(),
            description: "fixture MCP tool".into(),
        },
    );
    context
}

fn exec_stream_close(id: u32) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientControlMessage(
            pb::ExecClientControlMessage {
                message: Some(pb::exec_client_control_message::Message::StreamClose(
                    pb::ExecClientStreamClose { id },
                )),
            },
        )),
    }
}
