//! Encodes Tool calls as Cursor InteractionQuery messages.
use serde_json::Value;

use crate::{
    cursor::{
        protocol::proto::agent::v1 as pb,
        tools::kind::{
            is_mcp_auth, normalize_tool_key, optional_str, required_str, required_str_any,
            smart_mode_approval, BuiltinTool, SEARCH_TERM_KEYS,
        },
    },
    model::ToolCall,
    Error, Result,
};

pub fn tool_query(id: u32, call: &ToolCall) -> Result<pb::AgentServerMessage> {
    use pb::interaction_query::Query;
    let query = match BuiltinTool::parse(&call.name) {
        Some(BuiltinTool::AskQuestion) => {
            let questions = call
                .arguments
                .get("questions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|question| -> Result<_> {
                    let required = |name: &str| {
                        question
                            .get(name)
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .ok_or_else(|| Error::Protocol(format!("question is missing {name}")))
                    };
                    let options = question
                        .get("options")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|option| -> Result<_> {
                            let value = |name: &str| {
                                option
                                    .get(name)
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .ok_or_else(|| {
                                        Error::Protocol(format!(
                                            "question option is missing {name}"
                                        ))
                                    })
                            };
                            Ok(pb::ask_question_args::Option {
                                id: value("id")?,
                                label: value("label")?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok(pb::ask_question_args::Question {
                        id: required("id")?,
                        prompt: required("prompt")?,
                        options,
                        allow_multiple: question
                            .get("allow_multiple")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Query::AskQuestionInteractionQuery(pb::AskQuestionInteractionQuery {
                args: Some(pb::AskQuestionArgs {
                    title: optional_str(call, "title").unwrap_or_default(),
                    questions,
                    run_async: false,
                    async_original_tool_call_id: String::new(),
                }),
                tool_call_id: call.call_id.clone(),
            })
        }
        Some(BuiltinTool::WebSearch) => Query::WebSearchRequestQuery(pb::WebSearchRequestQuery {
            args: Some(pb::WebSearchArgs {
                // Claude 系模型常按 Claude Code 习惯输出别名参数(如 query),逐个回退兼容。
                search_term: required_str_any(call, SEARCH_TERM_KEYS)?,
                tool_call_id: call.call_id.clone(),
            }),
        }),
        Some(BuiltinTool::WebFetch) => Query::WebFetchRequestQuery(pb::WebFetchRequestQuery {
            args: Some(pb::WebFetchArgs {
                url: required_str(call, "url")?,
                tool_call_id: call.call_id.clone(),
            }),
            skip_approval: false,
            smart_mode_approval: smart_mode_approval(
                call,
                "requestSmartModeApproval",
                "smartModeBlockReason",
            )?,
        }),
        Some(BuiltinTool::SwitchMode) => {
            Query::SwitchModeRequestQuery(pb::SwitchModeRequestQuery {
                args: Some(pb::SwitchModeArgs {
                    target_mode_id: required_str(call, "target_mode_id")?,
                    explanation: optional_str(call, "explanation"),
                    tool_call_id: call.call_id.clone(),
                }),
            })
        }
        Some(BuiltinTool::CreatePlan) => {
            let todos = call
                .arguments
                .get("todos")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|todo| pb::TodoItem {
                    id: todo
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    content: todo
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    status: pb::TodoStatus::Pending as i32,
                    created_at: 0,
                    updated_at: 0,
                    dependencies: Vec::new(),
                })
                .collect();
            Query::CreatePlanRequestQuery(pb::CreatePlanRequestQuery {
                args: Some(pb::CreatePlanArgs {
                    plan: required_str(call, "plan")?,
                    todos,
                    overview: required_str(call, "overview")?,
                    name: optional_str(call, "name").unwrap_or_default(),
                    is_project: false,
                    phases: Vec::new(),
                }),
                tool_call_id: call.call_id.clone(),
            })
        }
        Some(BuiltinTool::GenerateImage) => {
            Query::GenerateImageRequestQuery(pb::GenerateImageRequestQuery {
                args: Some(pb::GenerateImageArgs {
                    description: required_str(call, "description")?,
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
                }),
                tool_call_id: call.call_id.clone(),
            })
        }
        Some(BuiltinTool::CallMcpTool) if is_mcp_auth(call) => {
            Query::McpAuthRequestQuery(pb::McpAuthRequestQuery {
                args: Some(pb::McpAuthArgs {
                    server_identifier: required_str(call, "server")?,
                    tool_call_id: call.call_id.clone(),
                }),
            })
        }
        _ => {
            return Err(Error::Protocol(format!(
                "tool {} is not an InteractionQuery",
                normalize_tool_key(&call.name)
            )))
        }
    };
    Ok(pb::AgentServerMessage {
        ttft_breakdown: None,
        message: Some(pb::agent_server_message::Message::InteractionQuery(
            pb::InteractionQuery {
                id,
                query: Some(query),
            },
        )),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::tool_query;
    use crate::cursor::protocol::proto::agent::v1 as pb;
    use crate::model::ToolCall;

    #[test]
    fn web_search_accepts_query_as_search_term_alias() {
        // Claude 系模型常按 Claude Code 习惯发送 query 而非 search_term,
        // 交互查询编码必须接受别名,而不是报 `WebSearch is missing search_term`。
        let call = ToolCall {
            index: 0,
            call_id: "call-1".into(),
            model_call_id: "model-1".into(),
            name: "WebSearch".into(),
            arguments_text: String::new(),
            arguments: json!({ "query": "lmarena leaderboard" }),
            argument_error: None,
        };
        let message = tool_query(1, &call).unwrap();
        let Some(pb::agent_server_message::Message::InteractionQuery(query)) = message.message
        else {
            panic!("expected an InteractionQuery");
        };
        let Some(pb::interaction_query::Query::WebSearchRequestQuery(request)) = query.query else {
            panic!("expected a WebSearchRequestQuery");
        };
        assert_eq!(request.args.unwrap().search_term, "lmarena leaderboard");
    }
}
