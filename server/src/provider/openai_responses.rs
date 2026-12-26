//! Implements the OpenAI Responses provider adapter.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};

use crate::{
    config::ProviderConfig,
    model::{
        ContentPart, ModelInvocation, ModelLatency, ModelRequest, ProjectedContent,
        ProjectedMessage, Role, Usage,
    },
    Error, Result,
};

use super::{
    apply_openai_prompt_cache_key, merge_extra_params,
    recorder::recorded_headers,
    sse::{drive_sse_stream, error_stream, SseAdapter},
    CallRecorder, FinishReason, ModelEvent, Provider, ProviderStream,
};

#[derive(Default)]
struct ResponseToolState {
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
    emitted_arguments: usize,
    started: bool,
    ended: bool,
}

enum ResponseToolArguments<'a> {
    None,
    Delta(&'a str),
    Snapshot(&'a str),
}

pub struct OpenAiResponsesProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl OpenAiResponsesProvider {
    pub fn new(client: reqwest::Client, config: ProviderConfig) -> Self {
        Self {
            client,
            config,
            recorder: None,
        }
    }

    pub fn with_recorder(mut self, recorder: Option<CallRecorder>) -> Self {
        self.recorder = recorder;
        self
    }
}

impl Provider for OpenAiResponsesProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> ProviderStream {
        let client = self.client.clone();
        let config = self.config.clone();
        let recorder = self.recorder.clone();
        let ModelInvocation {
            call_id, request, ..
        } = invocation;
        let body = match build_request_body(&request, config.max_output_tokens) {
            Ok(body) => body,
            Err(error) => return error_stream(error),
        };
        let request_headers = recorded_headers(&config, &[("content-type", "application/json")]);
        drive_sse_stream(
            call_id,
            request_headers,
            body,
            move |body| {
                client
                    .post(&config.request_url)
                    .bearer_auth(&config.api_key)
                    .headers(config.custom_headers.clone())
                    .json(body)
            },
            recorder,
            cancellation,
            ResponsesSseAdapter::default(),
        )
    }
}

fn build_request_body(
    request: &ModelRequest,
    route_max_output_tokens: Option<u64>,
) -> Result<Value> {
    let input = responses_input(&request.history)?;
    let mut body = json!({
        "model": request.model.model_id,
        "input": input,
        "stream": true,
        "instructions": request.prompt.instructions,
        "include": ["reasoning.encrypted_content"]
    });
    if !request.prompt.tools.is_empty() {
        body["tools"] = json!(request
            .prompt
            .tools
            .iter()
            .map(|tool| json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
                "strict": false
            }))
            .collect::<Vec<_>>());
    }
    apply_model(&mut body, &request.model, route_max_output_tokens)?;
    merge_extra_params(&mut body, &request.model.extra_params)?;
    apply_openai_prompt_cache_key(&mut body, &request.model.model_id)?;
    Ok(body)
}

enum ResponsesCloseMode {
    Completed,
    Incomplete,
    Eof,
}

#[derive(Default)]
struct ResponsesSseAdapter {
    text_open: bool,
    text: String,
    thinking_open: bool,
    tools: std::collections::BTreeMap<usize, ResponseToolState>,
    reasoning_items: Vec<Value>,
    saw_tool: bool,
    saw_completed_item: bool,
    terminal: bool,
}

impl ResponsesSseAdapter {
    fn close_started_tools(&mut self, out: &mut Vec<ModelEvent>) {
        for (index, tool) in self
            .tools
            .iter_mut()
            .filter(|(_, tool)| tool.started && !tool.ended)
        {
            tool.ended = true;
            out.push(ModelEvent::ToolCallEnd { index: *index });
        }
    }

    fn finalize(
        &mut self,
        mode: ResponsesCloseMode,
        usage: Option<Usage>,
        out: &mut Vec<ModelEvent>,
    ) -> Result<()> {
        if let Some(usage) = usage {
            out.push(ModelEvent::Usage(usage));
        }
        if self.thinking_open {
            self.thinking_open = false;
            out.push(ModelEvent::ThinkingEnd);
        }
        if self.text_open {
            self.text_open = false;
            out.push(ModelEvent::TextEnd);
        }
        match mode {
            ResponsesCloseMode::Completed => {
                self.close_started_tools(out);
                if self.tools.values().any(|tool| !tool.started) {
                    return Err(Error::provider(
                        "OpenAI Responses completed with incomplete tool metadata",
                    ));
                }
            }
            ResponsesCloseMode::Incomplete => {
                self.close_started_tools(out);
                self.terminal = true;
                out.push(ModelEvent::Done(FinishReason::Length));
                return Ok(());
            }
            ResponsesCloseMode::Eof => {
                if self.tools.values().any(|tool| !tool.ended) {
                    return Err(Error::provider(
                        "OpenAI Responses stream ended with an incomplete tool call",
                    ));
                }
            }
        }
        self.terminal = true;
        if !self.reasoning_items.is_empty() {
            out.push(ModelEvent::ProviderReplayState(
                crate::model::ProviderReplayState {
                    provider_kind: "openai_responses".into(),
                    value: json!({"items": std::mem::take(&mut self.reasoning_items)}),
                },
            ));
        }
        out.push(ModelEvent::Done(if self.saw_tool {
            FinishReason::ToolUse
        } else {
            FinishReason::Stop
        }));
        Ok(())
    }
}

impl SseAdapter for ResponsesSseAdapter {
    fn label(&self) -> &'static str {
        "OpenAI Responses"
    }

    fn handle_event(
        &mut self,
        event_name: &str,
        value: Value,
        out: &mut Vec<ModelEvent>,
    ) -> Result<()> {
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or(event_name);
        match kind {
            "response.output_text.delta" => {
                if self.thinking_open {
                    self.thinking_open = false;
                    out.push(ModelEvent::ThinkingEnd);
                }
                if !self.text_open {
                    self.text_open = true;
                    out.push(ModelEvent::TextStart);
                }
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    self.text.push_str(delta);
                    out.push(ModelEvent::TextDelta(delta.into()));
                }
            }
            "response.output_text.done" => {
                if let Some(final_text) = value.get("text").and_then(Value::as_str) {
                    out.extend(reconcile_response_text(
                        &mut self.text_open,
                        &mut self.text,
                        final_text,
                    ));
                }
                if self.text_open {
                    self.text_open = false;
                    out.push(ModelEvent::TextEnd);
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if !self.thinking_open {
                    self.thinking_open = true;
                    out.push(ModelEvent::ThinkingStart);
                }
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    out.push(ModelEvent::ThinkingDelta(delta.into()));
                }
            }
            "response.reasoning_summary_text.done" | "response.reasoning_text.done"
                if self.thinking_open =>
            {
                self.thinking_open = false;
                out.push(ModelEvent::ThinkingEnd);
            }
            "response.output_item.added" => {
                let item = value.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let index = required_u64(&value, "output_index")? as usize;
                    self.saw_tool = true;
                    out.extend(update_response_tool(
                        index,
                        item,
                        ResponseToolArguments::None,
                        false,
                        &mut self.tools,
                    )?);
                }
            }
            "response.output_item.done" => {
                let item = value.get("item").unwrap_or(&Value::Null);
                match item.get("type").and_then(Value::as_str) {
                    Some("reasoning") => {
                        if self.thinking_open {
                            self.thinking_open = false;
                            out.push(ModelEvent::ThinkingEnd);
                        }
                        self.reasoning_items.push(item.clone());
                    }
                    Some("message") => {
                        self.saw_completed_item = true;
                        if let Some(final_text) = response_item_text(item) {
                            out.extend(reconcile_response_text(
                                &mut self.text_open,
                                &mut self.text,
                                &final_text,
                            ));
                        }
                        if self.text_open {
                            self.text_open = false;
                            out.push(ModelEvent::TextEnd);
                        }
                    }
                    Some("function_call") => {
                        self.saw_completed_item = true;
                        let index = required_u64(&value, "output_index")? as usize;
                        self.saw_tool = true;
                        let arguments = item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .map_or(ResponseToolArguments::None, ResponseToolArguments::Snapshot);
                        out.extend(update_response_tool(
                            index,
                            item,
                            arguments,
                            true,
                            &mut self.tools,
                        )?);
                    }
                    _ => {}
                }
            }
            "response.function_call_arguments.delta" => {
                let index = required_u64(&value, "output_index")? as usize;
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    self.saw_tool = true;
                    out.extend(update_response_tool(
                        index,
                        &Value::Null,
                        ResponseToolArguments::Delta(delta),
                        false,
                        &mut self.tools,
                    )?);
                }
            }
            "response.function_call_arguments.done" => {
                let index = required_u64(&value, "output_index")? as usize;
                match value.get("arguments").and_then(Value::as_str) {
                    Some("") => {
                        out.extend(update_response_tool(
                            index,
                            &Value::Null,
                            ResponseToolArguments::None,
                            false,
                            &mut self.tools,
                        )?);
                    }
                    arguments => {
                        let arguments = arguments
                            .map_or(ResponseToolArguments::None, ResponseToolArguments::Snapshot);
                        out.extend(update_response_tool(
                            index,
                            &Value::Null,
                            arguments,
                            true,
                            &mut self.tools,
                        )?);
                    }
                }
            }
            "response.completed" => {
                let usage = value.pointer("/response/usage").map(responses_usage);
                self.finalize(ResponsesCloseMode::Completed, usage, out)?;
            }
            "response.incomplete" => {
                self.finalize(ResponsesCloseMode::Incomplete, None, out)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut Vec<ModelEvent>) -> Result<()> {
        if !self.terminal && self.saw_completed_item {
            self.finalize(ResponsesCloseMode::Eof, None, out)?;
        }
        if !self.terminal {
            return Err(Error::provider(
                "OpenAI Responses stream ended without response.completed or response.incomplete",
            ));
        }
        Ok(())
    }
}

fn response_item_text(item: &Value) -> Option<String> {
    let text = item
        .get("content")?
        .as_array()?
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("output_text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<String>();
    Some(text)
}

fn reconcile_response_text(
    open: &mut bool,
    streamed: &mut String,
    final_text: &str,
) -> Vec<ModelEvent> {
    let mut events = Vec::new();
    if final_text.starts_with(streamed.as_str()) && final_text.len() > streamed.len() {
        if !*open {
            *open = true;
            events.push(ModelEvent::TextStart);
        }
        let suffix = &final_text[streamed.len()..];
        streamed.push_str(suffix);
        events.push(ModelEvent::TextDelta(suffix.into()));
    }
    events
}

fn update_response_tool(
    index: usize,
    item: &Value,
    arguments: ResponseToolArguments<'_>,
    done: bool,
    tools: &mut std::collections::BTreeMap<usize, ResponseToolState>,
) -> Result<Vec<ModelEvent>> {
    let tool = tools.entry(index).or_default();
    if let Some(call_id) = item.get("call_id").and_then(Value::as_str) {
        tool.call_id.get_or_insert_with(|| call_id.into());
    }
    if let Some(name) = item.get("name").and_then(Value::as_str) {
        tool.name.get_or_insert_with(|| name.into());
    }
    match arguments {
        ResponseToolArguments::None => {}
        ResponseToolArguments::Delta(delta) => tool.arguments.push_str(delta),
        ResponseToolArguments::Snapshot(snapshot) if snapshot == tool.arguments => {}
        ResponseToolArguments::Snapshot(snapshot) if snapshot.starts_with(&tool.arguments) => {
            tool.arguments.push_str(&snapshot[tool.arguments.len()..]);
        }
        ResponseToolArguments::Snapshot(_) => {
            return Err(Error::provider(
                "OpenAI Responses final tool arguments do not match streamed arguments",
            ));
        }
    }

    let mut events = Vec::new();
    if !tool.started {
        if let (Some(call_id), Some(name)) = (&tool.call_id, &tool.name) {
            tool.started = true;
            events.push(ModelEvent::ToolCallStart {
                index,
                call_id: call_id.clone(),
                name: name.clone(),
            });
        }
    }
    if tool.started && tool.emitted_arguments < tool.arguments.len() {
        let delta = tool.arguments[tool.emitted_arguments..].to_string();
        tool.emitted_arguments = tool.arguments.len();
        events.push(ModelEvent::ToolCallArgumentsDelta { index, delta });
    }
    if done && !tool.ended {
        if !tool.started {
            return Err(Error::provider(
                "OpenAI Responses function call is missing call_id or name",
            ));
        }
        tool.ended = true;
        events.push(ModelEvent::ToolCallEnd { index });
    }
    Ok(events)
}

fn apply_model(
    body: &mut Value,
    model: &crate::model::ModelSpec,
    route_max_output_tokens: Option<u64>,
) -> Result<()> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| Error::provider("OpenAI Responses request body is not an object"))?;
    if let Some(max) = model.max_output_tokens.or(route_max_output_tokens) {
        object.insert("max_output_tokens".into(), json!(max));
    }
    if model.reasoning.enabled || model.reasoning.effort.is_some() {
        let mut reasoning = Map::new();
        reasoning.insert("summary".into(), json!("auto"));
        if let Some(effort) = &model.reasoning.effort {
            reasoning.insert("effort".into(), json!(effort));
        }
        object.insert("reasoning".into(), Value::Object(reasoning));
    }
    if model.latency == ModelLatency::Fast {
        object.insert("service_tier".into(), json!("fast"));
    }
    Ok(())
}

fn responses_input(messages: &[ProjectedMessage]) -> Result<Vec<Value>> {
    let mut input = Vec::new();
    for message in messages {
        match &message.content {
            ProjectedContent::Parts(parts) => {
                push_responses_parts(&mut input, &message.role, parts)?
            }
            ProjectedContent::ToolResult(result) => {
                let output = if result.provider_parts.is_empty() {
                    Value::String(result.content.clone())
                } else {
                    Value::Array(responses_content(&result.provider_parts, "input_text")?)
                };
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": result.call_id,
                    "output": output,
                }));
            }
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                ..
            } => {
                if let Some(state) = replay_state
                    .as_ref()
                    .filter(|state| state.provider_kind == "openai_responses")
                {
                    let items = state
                        .value
                        .get("items")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            Error::Protocol("OpenAI Responses replay state is missing items".into())
                        })?;
                    input.extend(
                        items
                            .iter()
                            .map(response_reasoning_input)
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                push_responses_text(&mut input, &message.role, text);
                for call in calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": call.call_id,
                        "name": call.name,
                        "arguments": serde_json::to_string(&call.arguments)?,
                    }));
                }
            }
        }
    }
    Ok(input)
}

fn response_reasoning_input(item: &Value) -> Result<Value> {
    let source = item
        .as_object()
        .filter(|object| object.get("type").and_then(Value::as_str) == Some("reasoning"))
        .ok_or_else(|| {
            Error::Protocol("OpenAI Responses replay state contains a non-reasoning item".into())
        })?;
    let mut projected = Map::new();
    projected.insert("type".into(), json!("reasoning"));
    for field in ["id", "summary", "content", "encrypted_content"] {
        if let Some(value) = source.get(field) {
            projected.insert(field.into(), value.clone());
        }
    }
    Ok(Value::Object(projected))
}

fn push_responses_parts(input: &mut Vec<Value>, role: &Role, parts: &[ContentPart]) -> Result<()> {
    let text_type = if *role == Role::Assistant {
        "output_text"
    } else {
        "input_text"
    };
    let content = responses_content(parts, text_type)?;
    if !content.is_empty() {
        input.push(json!({
            "type":"message",
            "role":role_name(role),
            "content":content,
        }));
    }
    Ok(())
}

fn responses_content(parts: &[ContentPart], text_type: &str) -> Result<Vec<Value>> {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } if text.is_empty() => None,
            ContentPart::Text { text } => Some(Ok(json!({"type":text_type, "text":text}))),
            ContentPart::Image { mime_type, data } => Some(Ok(json!({
                "type":"input_image",
                "detail":"auto",
                "image_url":format!("data:{mime_type};base64,{}", STANDARD.encode(data)),
            }))),
        })
        .collect()
}

fn push_responses_text(input: &mut Vec<Value>, role: &Role, text: &str) {
    if text.is_empty() {
        return;
    }
    let content_type = if *role == Role::Assistant {
        "output_text"
    } else {
        "input_text"
    };
    input.push(json!({
        "type": "message",
        "role": role_name(role),
        "content": [{"type": content_type, "text": text}],
    }));
}

fn role_name(role: &Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn required_u64(value: &Value, name: &str) -> Result<u64> {
    value
        .get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::provider(format!("OpenAI Responses event is missing {name}")))
}

pub(crate) fn responses_usage(value: &Value) -> Usage {
    let input_tokens = value.get("input_tokens").and_then(Value::as_u64);
    Usage {
        input_tokens,
        context_input_tokens: input_tokens,
        output_tokens: value.get("output_tokens").and_then(Value::as_u64),
        total_tokens: value.get("total_tokens").and_then(Value::as_u64),
        cache_read_tokens: value
            .pointer("/input_tokens_details/cached_tokens")
            .and_then(Value::as_u64),
        cache_write_tokens: None,
        reasoning_tokens: value
            .pointer("/output_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProviderReplayState;

    #[test]
    fn reasoning_replay_projects_response_items_to_valid_input_items() {
        let messages = [ProjectedMessage {
            message_id: "assistant-1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: String::new(),
                thinking: String::new(),
                replay_state: Some(ProviderReplayState {
                    provider_kind: "openai_responses".into(),
                    value: json!({
                        "items": [{
                            "type": "reasoning",
                            "id": "item-1",
                            "status": "completed",
                            "summary": [{"type": "summary_text", "text": "why"}],
                            "content": [],
                            "encrypted_content": "opaque",
                            "output_only": true
                        }]
                    }),
                }),
                calls: Vec::new(),
            },
        }];

        assert_eq!(
            responses_input(&messages).unwrap(),
            vec![json!({
                "type": "reasoning",
                "id": "item-1",
                "summary": [{"type": "summary_text", "text": "why"}],
                "content": [],
                "encrypted_content": "opaque"
            })]
        );
    }

    #[test]
    fn responses_adapter_unifies_completed_incomplete_and_eof_finalization() {
        let mut completed = ResponsesSseAdapter::default();
        let mut out = Vec::new();
        completed
            .handle_event(
                "response.output_text.delta",
                json!({"type": "response.output_text.delta", "delta": "hi"}),
                &mut out,
            )
            .unwrap();
        completed
            .handle_event(
                "response.completed",
                json!({"type": "response.completed", "response": {"usage": {"input_tokens": 3, "output_tokens": 4}}}),
                &mut out,
            )
            .unwrap();
        completed.finish(&mut out).unwrap();
        assert_eq!(
            out,
            vec![
                ModelEvent::TextStart,
                ModelEvent::TextDelta("hi".into()),
                ModelEvent::Usage(Usage {
                    input_tokens: Some(3),
                    context_input_tokens: Some(3),
                    output_tokens: Some(4),
                    ..Default::default()
                }),
                ModelEvent::TextEnd,
                ModelEvent::Done(FinishReason::Stop),
            ]
        );

        let mut incomplete = ResponsesSseAdapter::default();
        let mut incomplete_out = Vec::new();
        incomplete
            .handle_event(
                "response.output_text.delta",
                json!({"type": "response.output_text.delta", "delta": "cut"}),
                &mut incomplete_out,
            )
            .unwrap();
        incomplete
            .handle_event(
                "response.incomplete",
                json!({"type": "response.incomplete"}),
                &mut incomplete_out,
            )
            .unwrap();
        incomplete.finish(&mut incomplete_out).unwrap();
        assert_eq!(
            incomplete_out,
            vec![
                ModelEvent::TextStart,
                ModelEvent::TextDelta("cut".into()),
                ModelEvent::TextEnd,
                ModelEvent::Done(FinishReason::Length),
            ]
        );

        let mut eof = ResponsesSseAdapter::default();
        let mut eof_out = Vec::new();
        eof.handle_event(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "item": {"type": "message", "content": [{"type": "output_text", "text": "done"}]}
            }),
            &mut eof_out,
        )
        .unwrap();
        eof.finish(&mut eof_out).unwrap();
        assert_eq!(
            eof_out,
            vec![
                ModelEvent::TextStart,
                ModelEvent::TextDelta("done".into()),
                ModelEvent::TextEnd,
                ModelEvent::Done(FinishReason::Stop),
            ]
        );
    }
}
