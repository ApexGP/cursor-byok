//! Encodes Shell execution requests sent to Cursor.
use serde_json::Value;

use crate::{
    cursor::{
        protocol::proto::agent::v1 as pb,
        tools::{
            kind::{optional_str, required_str, smart_mode_approval},
            runtime::ExecContext,
        },
    },
    model::ToolCall,
    Error, Result,
};

pub(super) fn args(
    call: &ToolCall,
    context: &ExecContext,
) -> Result<pb::exec_server_message::Message> {
    let command = required_str(call, "command")?;
    let (simple_commands, parsing_result) = shell_command_metadata(&command);
    Ok(pb::exec_server_message::Message::ShellStreamArgs(
        pb::ShellArgs {
            command,
            working_directory: optional_str(call, "working_directory").unwrap_or_default(),
            timeout: shell_timeout(call)?,
            tool_call_id: call.call_id.clone(),
            simple_commands,
            parsing_result,
            file_output_threshold_bytes: Some(40_000),
            timeout_behavior: pb::TimeoutBehavior::Background as i32,
            hard_timeout: Some(86_400_000),
            description: optional_str(call, "description"),
            output_notification: shell_notification(call)?,
            smart_mode_approval: smart_mode_approval(
                call,
                "request_smart_mode_approval",
                "smart_mode_block_reason",
            )?,
            requested_sandbox_policy: shell_sandbox_policy(call),
            close_stdin: true,
            conversation_id: Some(context.conversation_id.clone()),
            admin_command_denylist: context.admin_command_denylist.clone(),
            ..Default::default()
        },
    ))
}

fn shell_sandbox_policy(call: &ToolCall) -> Option<pb::SandboxPolicy> {
    let permissions = call.arguments.get("required_permissions")?.as_array()?;
    let perms: Vec<&str> = permissions.iter().filter_map(Value::as_str).collect();
    if perms.contains(&"all") {
        Some(pb::SandboxPolicy {
            r#type: pb::sandbox_policy::Type::InsecureNone as i32,
            network_access: Some(true),
            ..Default::default()
        })
    } else if perms.contains(&"full_network") {
        Some(pb::SandboxPolicy {
            r#type: pb::sandbox_policy::Type::WorkspaceReadwrite as i32,
            network_access: Some(true),
            ..Default::default()
        })
    } else {
        None
    }
}

fn shell_command_metadata(command: &str) -> (Vec<String>, Option<pb::ShellCommandParsingResult>) {
    let command = command.trim();
    let mut parts = command.split_whitespace();
    let Some(name) = parts.next() else {
        return (Vec::new(), None);
    };
    let args = parts
        .map(
            |value| pb::shell_command_parsing_result::ExecutableCommandArg {
                r#type: "word".into(),
                value: value.into(),
            },
        )
        .collect();
    (
        vec![command.into()],
        Some(pb::ShellCommandParsingResult {
            executable_commands: vec![pb::shell_command_parsing_result::ExecutableCommand {
                name: name.into(),
                args,
                full_text: command.into(),
            }],
            ..Default::default()
        }),
    )
}

fn shell_timeout(call: &ToolCall) -> Result<i32> {
    let value = call
        .arguments
        .get("block_until_ms")
        .map(|value| {
            value
                .as_i64()
                .ok_or_else(|| Error::Protocol("Shell block_until_ms must be an integer".into()))
        })
        .transpose()?
        .unwrap_or(30_000);
    i32::try_from(value)
        .ok()
        .filter(|value| *value >= 0)
        .ok_or_else(|| Error::Protocol("Shell block_until_ms is out of range".into()))
}

fn shell_notification(call: &ToolCall) -> Result<Option<pb::ShellOutputNotificationConfig>> {
    let Some(value) = call.arguments.get("notify_on_output") else {
        return Ok(None);
    };
    let object = value
        .as_object()
        .ok_or_else(|| Error::Protocol("Shell notify_on_output must be an object".into()))?;
    let required = |field: &str| {
        object
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Error::Protocol(format!("Shell notify_on_output is missing {field}")))
    };
    Ok(Some(pb::ShellOutputNotificationConfig {
        pattern: required("pattern")?,
        reason: required("reason")?,
        debounce: object.get("debounce_ms").and_then(Value::as_f64),
        notification_limit: None,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::request;
    use crate::cursor::protocol::proto::agent::v1 as pb;
    use crate::cursor::tools::runtime::ExecContext;
    use crate::model::ToolCall;

    #[test]
    fn bash_is_encoded_as_a_shell_exec_request() {
        // The dispatcher routes `bash`/`Bash` to the shell executor, so the
        // request codec must encode it as a Shell stream instead of erroring
        // with `tool bash is not executed through ExecServerMessage`.
        let call = ToolCall {
            index: 0,
            call_id: "call-1".into(),
            model_call_id: "model-1".into(),
            name: "Bash".into(),
            arguments_text: String::new(),
            arguments: json!({ "command": "ls -la" }),
            argument_error: None,
        };
        let message = request(1, &call, &ExecContext::default()).unwrap();
        let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message
        else {
            panic!("expected an ExecServerMessage");
        };
        let Some(pb::exec_server_message::Message::ShellStreamArgs(args)) = exec.message else {
            panic!("expected ShellStreamArgs");
        };
        assert_eq!(args.command, "ls -la");
    }
}
