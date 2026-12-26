//! Implements the Anthropic provider adapter.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

use crate::{
    config::ProviderConfig,
    model::{
        ContentPart, ModelInvocation, ModelRequest, ProjectedContent, ProjectedMessage, Role, Usage,
    },
    Error, Result,
};

use super::{
    merge_extra_params,
    recorder::recorded_headers,
    sse::{drive_sse_stream, error_stream, SseAdapter},
    CallRecorder, FinishReason, ModelEvent, Provider, ProviderStream,
};

const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 65_000;

pub struct AnthropicProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl AnthropicProvider {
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

impl Provider for AnthropicProvider {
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
        let request_headers = recorded_headers(
            &config,
            &[
                ("content-type", "application/json"),
                ("anthropic-version", "2023-06-01"),
            ],
        );
        drive_sse_stream(
            call_id,
            request_headers,
            body,
            move |body| {
                client
                    .post(&config.request_url)
                    .header("x-api-key", &config.api_key)
                    .header("anthropic-version", "2023-06-01")
                    .headers(config.custom_headers.clone())
                    .json(body)
            },
            recorder,
            cancellation,
            AnthropicSseAdapter::default(),
        )
    }
}

fn build_request_body(
    request: &ModelRequest,
    route_max_output_tokens: Option<u64>,
) -> Result<Value> {
    let mut messages = anthropic_messages(&request.history)?;
    mark_cache_breakpoint(&mut messages);
    let system = if request.prompt.instructions.is_empty() {
        Value::String(String::new())
    } else {
        json!([{
            "type": "text",
            "text": request.prompt.instructions,
            "cache_control": {"type": "ephemeral"}
        }])
    };
    let max_tokens = request
        .model
        .max_output_tokens
        .or(route_max_output_tokens)
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);
    let mut body = json!({
        "model": request.model.model_id,
        "system": system,
        "messages": messages,
        "max_tokens": max_tokens,
        "stream": true
    });
    if !request.prompt.tools.is_empty() {
        let tool_count = request.prompt.tools.len();
        body["tools"] = json!(request
            .prompt
            .tools
            .iter()
            .enumerate()
            .map(|(index, tool)| {
                let mut value = json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters
                });
                if index + 1 == tool_count {
                    value["cache_control"] = json!({"type": "ephemeral"});
                }
                value
            })
            .collect::<Vec<_>>());
    }
    apply_model(&mut body, &request.model)?;
    merge_extra_params(&mut body, &request.model.extra_params)?;
    Ok(body)
}

#[derive(Default)]
struct AnthropicSseAdapter {
    block_types: std::collections::BTreeMap<usize, String>,
    thinking_text: std::collections::HashMap<usize, String>,
    thinking_signatures: std::collections::HashMap<usize, String>,
    thinking_blocks: Vec<Value>,
    finish: Option<FinishReason>,
    saw_tool: bool,
    terminal: bool,
    final_usage: Option<Usage>,
}

impl AnthropicSseAdapter {
    fn emit_terminal(&mut self, out: &mut Vec<ModelEvent>) {
        for (index, kind) in std::mem::take(&mut self.block_types) {
            out.extend(close_anthropic_block(
                index,
                &kind,
                &mut self.thinking_text,
                &mut self.thinking_signatures,
                &mut self.thinking_blocks,
            ));
        }
        self.terminal = true;
        if !self.thinking_blocks.is_empty() {
            out.push(ModelEvent::ProviderReplayState(
                crate::model::ProviderReplayState {
                    provider_kind: "anthropic".into(),
                    value: json!({"blocks": std::mem::take(&mut self.thinking_blocks)}),
                },
            ));
        }
        if let Some(usage) = self.final_usage {
            out.push(ModelEvent::Usage(usage));
        }
        let finish = match self.finish {
            Some(FinishReason::Length) => FinishReason::Length,
            _ if self.saw_tool => FinishReason::ToolUse,
            Some(finish) => finish,
            None => FinishReason::Stop,
        };
        out.push(ModelEvent::Done(finish));
    }
}

impl SseAdapter for AnthropicSseAdapter {
    fn label(&self) -> &'static str {
        "Anthropic"
    }

    fn handle_event(
        &mut self,
        event_name: &str,
        value: Value,
        out: &mut Vec<ModelEvent>,
    ) -> Result<()> {
        let data_kind = value.get("type").and_then(Value::as_str);
        let kind = match event_name {
            "" | "message" => data_kind.unwrap_or(event_name),
            kind => kind,
        };
        match kind {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    merge_usage(
                        self.final_usage.get_or_insert_default(),
                        anthropic_usage(usage),
                    );
                }
            }
            "content_block_start" => {
                let index = required_u64(&value, "index")? as usize;
                let block = value.get("content_block").unwrap_or(&Value::Null);
                let kind = required_string(block, "type")?;
                self.block_types.insert(index, kind.into());
                match kind {
                    "text" => out.push(ModelEvent::TextStart),
                    "thinking" => {
                        self.thinking_text.insert(index, String::new());
                        self.thinking_signatures.insert(index, String::new());
                        out.push(ModelEvent::ThinkingStart);
                    }
                    "redacted_thinking" => self.thinking_blocks.push(block.clone()),
                    "tool_use" => {
                        self.saw_tool = true;
                        out.push(ModelEvent::ToolCallStart {
                            index,
                            call_id: required_string(block, "id")?.into(),
                            name: required_string(block, "name")?.into(),
                        });
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = required_u64(&value, "index")? as usize;
                let delta = value.get("delta").unwrap_or(&Value::Null);
                let delta_kind = required_string(delta, "type")?;
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    self.block_types.entry(index)
                {
                    match delta_kind {
                        "text_delta" => {
                            entry.insert("text".into());
                            out.push(ModelEvent::TextStart);
                        }
                        "thinking_delta" | "signature_delta" => {
                            entry.insert("thinking".into());
                            self.thinking_text.insert(index, String::new());
                            self.thinking_signatures.insert(index, String::new());
                            out.push(ModelEvent::ThinkingStart);
                        }
                        _ => {}
                    }
                }
                match delta_kind {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            out.push(ModelEvent::TextDelta(text.into()));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                            self.thinking_text.entry(index).or_default().push_str(text);
                            out.push(ModelEvent::ThinkingDelta(text.into()));
                        }
                    }
                    "signature_delta" => {
                        if let Some(signature) = delta.get("signature").and_then(Value::as_str) {
                            self.thinking_signatures
                                .entry(index)
                                .or_default()
                                .push_str(signature);
                        }
                    }
                    "input_json_delta" => {
                        if let Some(text) = delta.get("partial_json").and_then(Value::as_str) {
                            out.push(ModelEvent::ToolCallArgumentsDelta {
                                index,
                                delta: text.into(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = required_u64(&value, "index")? as usize;
                if let Some(kind) = self.block_types.remove(&index) {
                    out.extend(close_anthropic_block(
                        index,
                        &kind,
                        &mut self.thinking_text,
                        &mut self.thinking_signatures,
                        &mut self.thinking_blocks,
                    ));
                }
            }
            "message_delta" => {
                if let Some(usage) = value.get("usage") {
                    merge_usage(
                        self.final_usage.get_or_insert_default(),
                        anthropic_usage(usage),
                    );
                }
                self.finish = match value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    Some("tool_use") => Some(FinishReason::ToolUse),
                    Some("max_tokens" | "model_context_window_exceeded") => {
                        Some(FinishReason::Length)
                    }
                    Some("end_turn" | "stop_sequence" | "pause_turn" | "refusal") => {
                        Some(FinishReason::Stop)
                    }
                    None => self.finish,
                    Some(_) => Some(if self.saw_tool {
                        FinishReason::ToolUse
                    } else {
                        FinishReason::Stop
                    }),
                };
            }
            "message_stop" => self.emit_terminal(out),
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut Vec<ModelEvent>) -> Result<()> {
        if !self.terminal && self.finish.is_some() {
            self.emit_terminal(out);
        }
        if !self.terminal {
            return Err(Error::provider(
                "Anthropic stream ended without message_stop",
            ));
        }
        Ok(())
    }
}

fn close_anthropic_block(
    index: usize,
    kind: &str,
    thinking_text: &mut std::collections::HashMap<usize, String>,
    thinking_signatures: &mut std::collections::HashMap<usize, String>,
    thinking_blocks: &mut Vec<Value>,
) -> Vec<ModelEvent> {
    match kind {
        "text" => vec![ModelEvent::TextEnd],
        "thinking" => {
            let thinking = thinking_text.remove(&index).unwrap_or_default();
            let signature = thinking_signatures.remove(&index).unwrap_or_default();
            if !signature.is_empty() {
                thinking_blocks.push(json!({
                    "type": "thinking",
                    "thinking": thinking,
                    "signature": signature,
                }));
            }
            vec![ModelEvent::ThinkingEnd]
        }
        "tool_use" => vec![ModelEvent::ToolCallEnd { index }],
        _ => Vec::new(),
    }
}

fn apply_model(body: &mut Value, model: &crate::model::ModelSpec) -> Result<()> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| Error::provider("Anthropic request body is not an object"))?;
    if model.reasoning.enabled {
        object.insert(
            "thinking".into(),
            json!({"type":"adaptive", "display":"summarized"}),
        );
    }
    if let Some(effort) = &model.reasoning.effort {
        object.insert("output_config".into(), json!({"effort":effort}));
    }
    Ok(())
}

fn merge_usage(total: &mut Usage, update: Usage) {
    merge_usage_field(&mut total.input_tokens, update.input_tokens);
    merge_usage_field(&mut total.context_input_tokens, update.context_input_tokens);
    merge_usage_field(&mut total.output_tokens, update.output_tokens);
    merge_usage_field(&mut total.total_tokens, update.total_tokens);
    merge_usage_field(&mut total.cache_read_tokens, update.cache_read_tokens);
    merge_usage_field(&mut total.cache_write_tokens, update.cache_write_tokens);
    merge_usage_field(&mut total.reasoning_tokens, update.reasoning_tokens);
    if let Some(request_tokens) = total
        .context_input_tokens
        .zip(total.output_tokens)
        .and_then(|(input, output)| input.checked_add(output))
    {
        total.total_tokens = Some(request_tokens);
    }
}

fn merge_usage_field(total: &mut Option<u64>, update: Option<u64>) {
    if let Some(update) = update {
        *total = Some(total.map_or(update, |current| current.max(update)));
    }
}

fn anthropic_messages(messages: &[ProjectedMessage]) -> Result<Vec<Value>> {
    let mut output = Vec::new();
    for message in messages {
        match &message.content {
            ProjectedContent::Parts(parts) => {
                let content = anthropic_parts(&message.role, parts)?;
                if !content.is_empty() {
                    push_anthropic(&mut output, role_name(&message.role), content);
                }
            }
            ProjectedContent::ToolResult(result) => {
                let content = if result.provider_parts.is_empty() {
                    Value::String(result.content.clone())
                } else {
                    Value::Array(anthropic_parts(&Role::User, &result.provider_parts)?)
                };
                push_anthropic(
                    &mut output,
                    "user",
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": result.call_id,
                        "content": content,
                    })],
                );
            }
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                ..
            } => {
                let mut content = Vec::new();
                if let Some(blocks) = replay_state
                    .as_ref()
                    .filter(|state| state.provider_kind == "anthropic")
                    .and_then(|state| state.value.get("blocks"))
                    .and_then(Value::as_array)
                {
                    content.extend(blocks.iter().cloned());
                }
                if !text.is_empty() {
                    content.push(json!({"type": "text", "text": text}));
                }
                content.extend(calls.iter().map(|call| {
                    json!({
                        "type": "tool_use",
                        "id": call.call_id,
                        "name": call.name,
                        "input": call.arguments,
                    })
                }));
                if !content.is_empty() {
                    push_anthropic(&mut output, "assistant", content);
                }
            }
        }
    }
    Ok(output)
}

fn mark_cache_breakpoint(messages: &mut [Value]) {
    let Some(message) = messages
        .iter_mut()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
    else {
        return;
    };
    let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for block in content.iter_mut().rev() {
        let kind = block.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("text" | "image" | "tool_result")) {
            continue;
        }
        if let Some(block) = block.as_object_mut() {
            block.insert("cache_control".into(), json!({"type": "ephemeral"}));
            return;
        }
    }
}

fn anthropic_parts(role: &Role, parts: &[ContentPart]) -> Result<Vec<Value>> {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } if text.is_empty() => None,
            ContentPart::Text { text } => Some(Ok(json!({"type":"text", "text":text}))),
            ContentPart::Image { mime_type, data } if *role == Role::User => Some(Ok(json!({
                "type":"image",
                "source":{
                    "type":"base64",
                    "media_type":mime_type,
                    "data":STANDARD.encode(data),
                },
            }))),
            ContentPart::Image { .. } => Some(Err(Error::Protocol(
                "Anthropic only accepts images in user messages".into(),
            ))),
        })
        .collect()
}

fn push_anthropic(output: &mut Vec<Value>, role: &str, mut content: Vec<Value>) {
    if let Some(last) = output
        .last_mut()
        .filter(|last| last.get("role").and_then(Value::as_str) == Some(role))
    {
        if let Some(existing) = last.get_mut("content").and_then(Value::as_array_mut) {
            existing.append(&mut content);
            return;
        }
    }
    output.push(json!({"role":role, "content":content}));
}

fn role_name(role: &Role) -> &'static str {
    match role {
        Role::System => "user",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "user",
    }
}

fn required_string<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::provider(format!("Anthropic event is missing {name}")))
}

fn required_u64(value: &Value, name: &str) -> Result<u64> {
    value
        .get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::provider(format!("Anthropic event is missing {name}")))
}

pub(crate) fn anthropic_usage(value: &Value) -> Usage {
    let input_tokens = value.get("input_tokens").and_then(Value::as_u64);
    let cache_read_tokens = value.get("cache_read_input_tokens").and_then(Value::as_u64);
    let cache_write_tokens = value
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64);
    let context_input_tokens = input_tokens.map(|input| {
        input
            .saturating_add(cache_read_tokens.unwrap_or_default())
            .saturating_add(cache_write_tokens.unwrap_or_default())
    });
    Usage {
        input_tokens,
        context_input_tokens,
        output_tokens: value.get("output_tokens").and_then(Value::as_u64),
        total_tokens: value.get("total_tokens").and_then(Value::as_u64),
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_tokens_are_included_once_in_anthropic_context_input() {
        let usage = anthropic_usage(&serde_json::json!({
            "input_tokens": 10,
            "output_tokens": 5,
            "cache_read_input_tokens": 20,
            "cache_creation_input_tokens": 30
        }));

        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.context_input_tokens, Some(60));
        assert_eq!(usage.output_tokens, Some(5));
    }

    #[test]
    fn streamed_anthropic_usage_includes_cached_input_in_total() {
        let mut usage = Usage::default();
        merge_usage(
            &mut usage,
            anthropic_usage(&serde_json::json!({
                "input_tokens": 414,
                "output_tokens": 0,
                "cache_read_input_tokens": 100_352,
                "cache_creation_input_tokens": 0
            })),
        );
        merge_usage(
            &mut usage,
            anthropic_usage(&serde_json::json!({"output_tokens": 191})),
        );

        assert_eq!(usage.input_tokens, Some(414));
        assert_eq!(usage.cache_read_tokens, Some(100_352));
        assert_eq!(usage.cache_write_tokens, Some(0));
        assert_eq!(usage.context_input_tokens, Some(100_766));
        assert_eq!(usage.output_tokens, Some(191));
        assert_eq!(usage.total_tokens, Some(100_957));
    }

    #[test]
    fn anthropic_adapter_shares_terminal_closing_across_message_stop_and_eof() {
        let mut adapter = AnthropicSseAdapter::default();
        let mut out = Vec::new();
        adapter
            .handle_event(
                "content_block_start",
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text"}}),
                &mut out,
            )
            .unwrap();
        adapter
            .handle_event(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "ok"}}),
                &mut out,
            )
            .unwrap();
        adapter
            .handle_event(
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
                &mut out,
            )
            .unwrap();
        adapter.finish(&mut out).unwrap();

        assert_eq!(
            out,
            vec![
                ModelEvent::TextStart,
                ModelEvent::TextDelta("ok".into()),
                ModelEvent::TextEnd,
                ModelEvent::Usage(Usage {
                    output_tokens: Some(2),
                    ..Default::default()
                }),
                ModelEvent::Done(FinishReason::Stop),
            ]
        );

        let mut incomplete = AnthropicSseAdapter::default();
        let mut empty = Vec::new();
        let err = incomplete.finish(&mut empty).unwrap_err();
        assert!(matches!(
            err,
            Error::Provider { message, .. } if message == "Anthropic stream ended without message_stop"
        ));
    }
}
