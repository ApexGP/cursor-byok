//! Centralizes Cursor builtin tool identity, normalization, and argument aliases.
use serde_json::Value;

use crate::{cursor::protocol::proto::agent::v1 as pb, model::ToolCall, Error, Result};

pub(crate) const PATH_KEYS: &[&str] = &["path", "file_path", "filePath"];
pub(crate) const CONTENT_KEYS: &[&str] = &["contents", "content"];
pub(crate) const SEARCH_TERM_KEYS: &[&str] = &["search_term", "query"];

pub(crate) fn normalize_tool_key(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BuiltinTool {
    Shell,
    Read,
    Write,
    StrReplace,
    EditNotebook,
    Delete,
    Grep,
    Glob,
    ReadLints,
    Task,
    CallMcpTool,
    FetchMcpResource,
    GetMcpTools,
    AskQuestion,
    WebSearch,
    WebFetch,
    SwitchMode,
    CreatePlan,
    GenerateImage,
    TodoWrite,
    UpdateCurrentStep,
    CreateGoal,
    UpdateGoal,
    SembleSearch,
    SembleFindRelated,
}

impl BuiltinTool {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match normalize_tool_key(name).as_str() {
            "shell" | "bash" => Some(Self::Shell),
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "strreplace" => Some(Self::StrReplace),
            "editnotebook" => Some(Self::EditNotebook),
            "delete" => Some(Self::Delete),
            "grep" => Some(Self::Grep),
            "glob" => Some(Self::Glob),
            "readlints" => Some(Self::ReadLints),
            "task" => Some(Self::Task),
            "callmcptool" => Some(Self::CallMcpTool),
            "fetchmcpresource" => Some(Self::FetchMcpResource),
            "getmcptools" => Some(Self::GetMcpTools),
            "askquestion" => Some(Self::AskQuestion),
            "websearch" => Some(Self::WebSearch),
            "webfetch" => Some(Self::WebFetch),
            "switchmode" => Some(Self::SwitchMode),
            "createplan" => Some(Self::CreatePlan),
            "generateimage" => Some(Self::GenerateImage),
            "todowrite" => Some(Self::TodoWrite),
            "updatecurrentstep" => Some(Self::UpdateCurrentStep),
            "creategoal" => Some(Self::CreateGoal),
            "updategoal" => Some(Self::UpdateGoal),
            "semblesearch" => Some(Self::SembleSearch),
            "semblefindrelated" => Some(Self::SembleFindRelated),
            _ => None,
        }
    }

    pub(crate) fn is_edit(self) -> bool {
        matches!(self, Self::Write | Self::StrReplace | Self::EditNotebook)
    }

    pub(crate) fn is_shell(self) -> bool {
        matches!(self, Self::Shell)
    }

    pub(crate) fn semble_wire_name(self) -> Option<&'static str> {
        match self {
            Self::SembleSearch => Some("search"),
            Self::SembleFindRelated => Some("find_related"),
            _ => None,
        }
    }
}

pub(crate) fn is_mcp_auth(call: &ToolCall) -> bool {
    BuiltinTool::parse(&call.name) == Some(BuiltinTool::CallMcpTool)
        && call
            .arguments
            .get("toolName")
            .and_then(Value::as_str)
            .is_some_and(|tool| normalize_tool_key(tool) == "mcpauth")
}

pub(crate) fn is_retired_await_shell(name: &str) -> bool {
    normalize_tool_key(name) == "awaitshell"
}

pub(crate) fn required_str(call: &ToolCall, field: &str) -> Result<String> {
    required_str_any(call, &[field])
}

pub(crate) fn required_str_any(call: &ToolCall, fields: &[&str]) -> Result<String> {
    if let Some(value) = optional_str_any(call, fields) {
        return Ok(value);
    }
    Err(Error::Protocol(format!(
        "{} is missing {}",
        call.name, fields[0]
    )))
}

pub(crate) fn optional_str(call: &ToolCall, field: &str) -> Option<String> {
    call.arguments
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub(crate) fn optional_str_any(call: &ToolCall, fields: &[&str]) -> Option<String> {
    fields
        .iter()
        .find_map(|field| call.arguments.get(field).and_then(Value::as_str))
        .map(str::to_string)
}

pub(crate) fn optional_i32(call: &ToolCall, field: &str) -> Option<i32> {
    call.arguments
        .get(field)
        .and_then(Value::as_i64)
        .map(|value| value as i32)
}

pub(crate) fn smart_mode_approval(
    call: &ToolCall,
    request_field: &str,
    reason_field: &str,
) -> Result<Option<pb::SmartModeApproval>> {
    if !call
        .arguments
        .get(request_field)
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(None);
    }
    let reason = call
        .arguments
        .get(reason_field)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Protocol(format!("{} requires {reason_field}", call.name)))?;
    Ok(Some(pb::SmartModeApproval {
        request_id: call.call_id.clone(),
        reason: reason.to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            index: 0,
            call_id: "call-1".into(),
            model_call_id: "model-1".into(),
            name: name.into(),
            arguments_text: String::new(),
            arguments,
            argument_error: None,
        }
    }

    #[test]
    fn parses_shell_aliases_and_edit_tools() {
        for name in ["shell", "Shell", "bash", "Bash"] {
            let tool = BuiltinTool::parse(name).expect("shell alias");
            assert!(tool.is_shell());
            assert!(!tool.is_edit());
        }
        for name in ["Write", "StrReplace", "str_replace", "EditNotebook"] {
            let tool = BuiltinTool::parse(name).expect("edit tool");
            assert!(tool.is_edit());
            assert!(!tool.is_shell());
        }
        assert_eq!(BuiltinTool::parse("UpdateTodos"), None);
        assert_eq!(BuiltinTool::parse("AwaitShell"), None);
        assert!(is_retired_await_shell("Await_Shell"));
    }

    #[test]
    fn maps_semble_wire_names_and_detects_mcp_auth() {
        assert_eq!(BuiltinTool::SembleSearch.semble_wire_name(), Some("search"));
        assert_eq!(
            BuiltinTool::SembleFindRelated.semble_wire_name(),
            Some("find_related")
        );
        assert_eq!(BuiltinTool::Read.semble_wire_name(), None);

        assert!(is_mcp_auth(&call(
            "CallMcpTool",
            json!({ "toolName": "mcp_auth", "server": "linear" })
        )));
        assert!(!is_mcp_auth(&call(
            "CallMcpTool",
            json!({ "toolName": "list_issues", "server": "linear" })
        )));
    }
}
