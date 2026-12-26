//! Builders for model configs, Cursor run requests, provider event sequences, and tool replies.

use cursor_server::{
    cursor::protocol::proto::agent::v1 as pb,
    model::{ModelConfigInput, ModelType, Usage, OPENAI_CHAT_ENDPOINT},
    provider::{FinishReason, ModelEvent},
};

pub struct ModelFixtureBuilder {
    input: ModelConfigInput,
    custom_tooltip: bool,
}

impl ModelFixtureBuilder {
    pub fn new(model_id: impl Into<String>) -> Self {
        let model_id = model_id.into();
        Self {
            input: ModelConfigInput {
                sort_order: 0,
                display_name: model_id.clone(),
                group_name: None,
                model_type: ModelType::OpenAi,
                base_url: "https://example.com/v1".into(),
                use_full_url: false,
                api_key: "test-key".into(),
                tooltip_data: model_id.clone(),
                model_id,
                reasoning_effort: None,
                openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
                openai_extra_params_enabled: false,
                openai_extra_params: serde_json::json!({}),
                custom_headers_enabled: false,
                custom_headers: serde_json::json!({}),
                anthropic_extra_params_enabled: false,
                anthropic_extra_params: serde_json::json!({}),
                context_window_tokens: None,
                max_completion_tokens: None,
                anthropic_max_tokens: None,
                anthropic_thinking_effort: None,
                thinking_budget_tokens: None,
            },
            custom_tooltip: false,
        }
    }

    pub fn display_name(mut self, display_name: impl Into<String>) -> Self {
        let name = display_name.into();
        if !self.custom_tooltip {
            self.input.tooltip_data = name.clone();
        }
        self.input.display_name = name;
        self
    }

    pub fn group_name(mut self, group_name: impl Into<String>) -> Self {
        self.input.group_name = Some(group_name.into());
        self
    }

    pub fn tooltip_data(mut self, tooltip_data: impl Into<String>) -> Self {
        self.custom_tooltip = true;
        self.input.tooltip_data = tooltip_data.into();
        self
    }

    pub fn sort_order(mut self, sort_order: i64) -> Self {
        self.input.sort_order = sort_order;
        self
    }

    pub fn context_window(mut self, tokens: u64) -> Self {
        self.input.context_window_tokens = Some(tokens);
        self
    }

    pub fn reasoning_effort(mut self, effort: impl Into<String>) -> Self {
        self.input.reasoning_effort = Some(effort.into());
        self
    }

    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.input.base_url = base_url.into();
        self
    }

    pub fn use_full_url(mut self, use_full_url: bool) -> Self {
        self.input.use_full_url = use_full_url;
        self
    }

    pub fn api_key(mut self, api_key: impl Into<String>) -> Self {
        self.input.api_key = api_key.into();
        self
    }

    pub fn build(self) -> ModelConfigInput {
        self.input
    }
}

pub fn model_parameter(
    id: impl Into<String>,
    value: impl Into<String>,
) -> pb::requested_model::ModelParameterValue {
    pb::requested_model::ModelParameterValue {
        id: id.into(),
        value: value.into(),
    }
}

pub struct RunRequestBuilder {
    conversation_id: String,
    run_id: String,
    model_id: String,
    model_parameters: Vec<pb::requested_model::ModelParameterValue>,
    subagent_model_overrides: Vec<pb::SubagentModelOverride>,
    user_message_id: String,
    user_text: String,
    request_context: Option<pb::RequestContext>,
    conversation_state: Option<pb::ConversationStateStructure>,
    custom_action: Option<pb::conversation_action::Action>,
}

impl RunRequestBuilder {
    pub fn user(
        conversation_id: impl Into<String>,
        run_id: impl Into<String>,
        message_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            run_id: run_id.into(),
            model_id: "test-model".into(),
            model_parameters: Vec::new(),
            subagent_model_overrides: Vec::new(),
            user_message_id: message_id.into(),
            user_text: text.into(),
            request_context: None,
            conversation_state: None,
            custom_action: None,
        }
    }

    pub fn with_action(
        conversation_id: impl Into<String>,
        run_id: impl Into<String>,
        action: pb::conversation_action::Action,
    ) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            run_id: run_id.into(),
            model_id: "test-model".into(),
            model_parameters: Vec::new(),
            subagent_model_overrides: Vec::new(),
            user_message_id: String::new(),
            user_text: String::new(),
            request_context: None,
            conversation_state: None,
            custom_action: Some(action),
        }
    }

    pub fn model_id(mut self, model_id: impl Into<String>) -> Self {
        self.model_id = model_id.into();
        self
    }

    pub fn model_parameter(mut self, id: impl Into<String>, value: impl Into<String>) -> Self {
        self.model_parameters.push(model_parameter(id, value));
        self
    }

    pub fn subagent_model_overrides(mut self, overrides: Vec<pb::SubagentModelOverride>) -> Self {
        self.subagent_model_overrides = overrides;
        self
    }

    pub fn request_context(mut self, context: pb::RequestContext) -> Self {
        self.request_context = Some(context);
        self
    }

    pub fn default_request_context(self) -> Self {
        self.request_context(pb::RequestContext::default())
    }

    pub fn conversation_state(mut self, state: pb::ConversationStateStructure) -> Self {
        self.conversation_state = Some(state);
        self
    }

    pub fn conversation_state_opt(mut self, state: Option<pb::ConversationStateStructure>) -> Self {
        self.conversation_state = state;
        self
    }

    pub fn build_request(self) -> pb::AgentRunRequest {
        let action = self.custom_action.unwrap_or_else(|| {
            pb::conversation_action::Action::UserMessageAction(pb::UserMessageAction {
                user_message: Some(pb::UserMessage {
                    text: self.user_text,
                    message_id: self.user_message_id,
                    mode: pb::AgentMode::Agent as i32,
                    ..Default::default()
                }),
                request_context: self.request_context,
                ..Default::default()
            })
        });
        pb::AgentRunRequest {
            action: Some(pb::ConversationAction {
                action: Some(action),
                ..Default::default()
            }),
            conversation_id: Some(self.conversation_id),
            run_id: Some(self.run_id),
            requested_model: Some(pb::RequestedModel {
                model_id: self.model_id,
                parameters: self.model_parameters,
                ..Default::default()
            }),
            conversation_state: self.conversation_state,
            subagent_model_overrides: self.subagent_model_overrides,
            ..Default::default()
        }
    }

    pub fn build_client_message(self) -> pb::AgentClientMessage {
        pb::AgentClientMessage {
            message: Some(pb::agent_client_message::Message::RunRequest(
                self.build_request(),
            )),
        }
    }
}

pub fn usage_event(input: u64, output: u64) -> ModelEvent {
    ModelEvent::Usage(Usage {
        input_tokens: Some(input),
        context_input_tokens: Some(input),
        output_tokens: Some(output),
        total_tokens: Some(input + output),
        ..Default::default()
    })
}

pub fn text_response(text: &str) -> Vec<ModelEvent> {
    let prefix: String = text.chars().take(32).collect();
    let call_id = if prefix.is_empty() {
        "call-empty".to_string()
    } else {
        format!("call-{prefix}")
    };
    text_response_with_call_id(&call_id, text)
}

pub fn text_response_with_call_id(model_call_id: &str, text: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::Start {
            model_call_id: model_call_id.into(),
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta(text.into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]
}

pub fn text_response_with_usage(text: &str, input: u64, output: u64) -> Vec<ModelEvent> {
    let prefix: String = text.chars().take(32).collect();
    let call_id = if prefix.is_empty() {
        "call-empty".to_string()
    } else {
        format!("call-{prefix}")
    };
    vec![
        ModelEvent::Start {
            model_call_id: call_id,
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta(text.into()),
        ModelEvent::TextEnd,
        usage_event(input, output),
        ModelEvent::Done(FinishReason::Stop),
    ]
}

pub fn tool_call_response(call_id: &str, name: &str, arguments: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::Start {
            model_call_id: format!("call-{call_id}"),
        },
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: call_id.into(),
            name: name.into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: arguments.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]
}

pub fn read_success(id: u32, path: &str, content: &str) -> pb::AgentClientMessage {
    let total_lines = i32::try_from(content.lines().count().max(1)).unwrap_or(i32::MAX);
    let file_size = i64::try_from(content.len()).unwrap_or(i64::MAX);
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ExecClientMessage(
            pb::ExecClientMessage {
                id,
                message: Some(pb::exec_client_message::Message::ReadResult(
                    pb::ReadResult {
                        result: Some(pb::read_result::Result::Success(pb::ReadSuccess {
                            path: path.into(),
                            total_lines,
                            file_size,
                            output: Some(pb::read_success::Output::Content(content.into())),
                            ..Default::default()
                        })),
                    },
                )),
                ..Default::default()
            },
        )),
    }
}
