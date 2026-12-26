//! Encodes Task subagent execution requests sent to Cursor.
use serde_json::Value;

use crate::{
    cursor::{
        protocol::proto::agent::v1 as pb,
        tools::{
            kind::{optional_str, required_str},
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
    let resume = optional_str(call, "resume")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(|value| {
            if value.eq_ignore_ascii_case("self") {
                "self".to_string()
            } else {
                value
            }
        });
    let resuming_existing = resume
        .as_deref()
        .is_some_and(|value| !value.eq_ignore_ascii_case("self"));
    let model_id = if resuming_existing {
        // Cursor's Task contract omits `model` on resume; a literal
        // `inherit` or whitespace is also a model-less resume.
        optional_str(call, "model")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("inherit"))
            .unwrap_or_default()
    } else {
        let model = required_str(call, "model")?;
        let model = model.trim();
        if model.is_empty() || model.eq_ignore_ascii_case("inherit") {
            return Err(Error::Protocol(format!("{} is missing model", call.name)));
        }
        model.to_string()
    };
    Ok(pb::exec_server_message::Message::SubagentArgs(
        pb::SubagentArgs {
            tool_call_id: call.call_id.clone(),
            subagent_type: optional_str(call, "subagent_type").unwrap_or_default(),
            model_id,
            prompt: required_str(call, "prompt")?,
            readonly: false,
            resume_agent_id: resume,
            run_in_background: call
                .arguments
                .get("run_in_background")
                .and_then(Value::as_bool),
            continuation_config: None,
            parent_conversation_id: Some(context.conversation_id.clone()),
            interrupt: call.arguments.get("interrupt").and_then(Value::as_bool),
            mode: 0,
            fork_agent_id: None,
            root_parent_conversation_id: Some(context.root_conversation_id.clone()),
            selected_context: task_attachments(call),
            direct_meta_parent_child_subagent: None,
            environment: match optional_str(call, "environment").as_deref() {
                Some("cloud") => pb::SubagentExecutionEnvironment::Cloud as i32,
                Some("local") | None => pb::SubagentExecutionEnvironment::Local as i32,
                Some(value) => {
                    return Err(Error::Protocol(format!(
                        "unknown Task environment: {value}"
                    )))
                }
            },
            cloud_base_branch: optional_str(call, "cloud_base_branch"),
            credentials: None,
        },
    ))
}

fn task_attachments(call: &ToolCall) -> Option<pb::SelectedContext> {
    let paths = call.arguments.get("file_attachments")?.as_array()?;
    let mut context = pb::SelectedContext::default();
    for path in paths.iter().filter_map(Value::as_str) {
        let extension = std::path::Path::new(path)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(extension.as_str(), "mp4" | "mov" | "webm" | "mkv") {
            context.selected_videos.push(pb::SelectedVideo {
                path: path.into(),
                filename: std::path::Path::new(path)
                    .file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .unwrap_or_default()
                    .into(),
                materialize_to_filesystem: true,
                ..Default::default()
            });
        } else {
            context.selected_images.push(pb::SelectedImage {
                path: path.into(),
                ..Default::default()
            });
        }
    }
    Some(context)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::request;
    use crate::cursor::protocol::proto::agent::v1 as pb;
    use crate::cursor::tools::runtime::ExecContext;
    use crate::model::ToolCall;

    fn task_call(arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            index: 0,
            call_id: "task-call".into(),
            model_call_id: "model-1".into(),
            name: "Task".into(),
            arguments_text: String::new(),
            arguments,
            argument_error: None,
        }
    }

    fn subagent_args(message: pb::AgentServerMessage) -> pb::SubagentArgs {
        let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message
        else {
            panic!("expected an ExecServerMessage");
        };
        let Some(pb::exec_server_message::Message::SubagentArgs(args)) = exec.message else {
            panic!("expected SubagentArgs");
        };
        args
    }

    #[test]
    fn task_resume_with_inherit_or_blank_model_omits_the_model_id() {
        for model in [
            serde_json::json!("inherit"),
            serde_json::json!("  inherit  "),
            serde_json::json!("   "),
            serde_json::Value::Null,
        ] {
            let call = task_call(json!({
                "prompt": "follow up",
                "description": "work",
                "resume": "agent-1",
                "model": model,
            }));

            let args = subagent_args(request(1, &call, &ExecContext::default()).unwrap());

            assert!(
                args.model_id.is_empty(),
                "model {model:?} must not be forwarded on resume: {args:?}"
            );
            assert_eq!(args.resume_agent_id.as_deref(), Some("agent-1"));
        }
    }

    #[test]
    fn task_resume_trims_the_agent_id() {
        let call = task_call(json!({
            "prompt": "follow up",
            "description": "work",
            "resume": "  agent-1  ",
        }));

        let args = subagent_args(request(1, &call, &ExecContext::default()).unwrap());

        assert_eq!(args.resume_agent_id.as_deref(), Some("agent-1"));
        assert!(args.model_id.is_empty());
    }

    #[test]
    fn task_self_resume_requires_a_model() {
        let call = task_call(json!({
            "prompt": "fork",
            "description": "work",
            "resume": "self",
        }));

        let error = request(1, &call, &ExecContext::default()).unwrap_err();

        assert!(error.to_string().contains("model"), "{error}");
    }

    #[test]
    fn task_self_resume_is_normalized_and_accepts_a_model() {
        let call = task_call(json!({
            "prompt": "fork",
            "description": "work",
            "resume": " SELF ",
            "model": " qwen-hash ",
        }));

        let args = subagent_args(request(1, &call, &ExecContext::default()).unwrap());

        assert_eq!(args.resume_agent_id.as_deref(), Some("self"));
        assert_eq!(args.model_id, "qwen-hash");
    }

    #[test]
    fn task_blank_resume_is_treated_as_a_new_task() {
        let call = task_call(json!({
            "prompt": "do work",
            "description": "work",
            "resume": "   ",
            "model": " qwen-hash ",
        }));

        let args = subagent_args(request(1, &call, &ExecContext::default()).unwrap());

        assert_eq!(args.resume_agent_id, None);
        assert_eq!(args.model_id, "qwen-hash");
    }

    #[test]
    fn task_new_with_a_blank_or_inherit_model_is_rejected() {
        for model in [
            serde_json::json!(""),
            serde_json::json!("   "),
            serde_json::json!("inherit"),
            serde_json::json!("  inherit  "),
        ] {
            let call = task_call(json!({
                "prompt": "do work",
                "description": "work",
                "model": model,
            }));

            let error = request(1, &call, &ExecContext::default()).unwrap_err();

            assert!(
                error.to_string().contains("model"),
                "model {model:?} must be rejected: {error}"
            );
        }
    }

    #[test]
    fn task_resume_allows_an_omitted_model() {
        let call = task_call(json!({
            "prompt": "follow up",
            "description": "work",
            "resume": "agent-1",
        }));

        let message = request(1, &call, &ExecContext::default()).unwrap();

        let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message
        else {
            panic!("expected an ExecServerMessage");
        };
        let Some(pb::exec_server_message::Message::SubagentArgs(args)) = exec.message else {
            panic!("expected SubagentArgs");
        };
        assert!(args.model_id.is_empty());
        assert_eq!(args.resume_agent_id.as_deref(), Some("agent-1"));
    }

    #[test]
    fn task_resume_preserves_interrupt() {
        let call = task_call(json!({
            "prompt": "stop and follow up",
            "description": "work",
            "resume": "agent-1",
            "interrupt": true,
        }));

        let message = request(1, &call, &ExecContext::default()).unwrap();

        let Some(pb::agent_server_message::Message::ExecServerMessage(exec)) = message.message
        else {
            panic!("expected an ExecServerMessage");
        };
        let Some(pb::exec_server_message::Message::SubagentArgs(args)) = exec.message else {
            panic!("expected SubagentArgs");
        };
        assert_eq!(args.interrupt, Some(true));
    }

    #[test]
    fn new_task_still_requires_a_model() {
        let call = task_call(json!({
            "prompt": "do work",
            "description": "work",
        }));

        let error = request(1, &call, &ExecContext::default()).unwrap_err();

        assert!(error.to_string().contains("model"), "{error}");
    }
}
