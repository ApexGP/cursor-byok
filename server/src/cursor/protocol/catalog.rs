//! Pure protocol definitions and builders for the Cursor model catalog.
use prost::Message;
use serde::Serialize;
use serde_json::Value;

use crate::{
    cursor::protocol::proto::agent::v1 as agent,
    model::{format_token_count, parse_token_count, resolve_default_model_id, ModelConfig},
};

pub const CLI_LOCAL_MODEL_API_KEY: &str = "cursor-byok-local";

pub const CONTEXTS: [(&str, &str); 5] = [
    ("200k", "200K"),
    ("356k", "356K"),
    ("500k", "500K"),
    ("800k", "800K"),
    ("1m", "1M"),
];
pub const EFFORTS: [(&str, &str); 5] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
];
pub const DEFAULT_CONTEXT: &str = "200k";

#[derive(Clone, PartialEq, Message)]
pub struct AvailableModelsAddition {
    #[prost(string, repeated, tag = "1")]
    pub model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    pub models: Vec<AvailableModel>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableModel {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(bool, tag = "2")]
    pub default_on: bool,
    #[prost(bool, optional, tag = "4")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_chat_only: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_agent: Option<bool>,
    #[prost(int32, optional, tag = "6")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degradation_status: Option<i32>,
    #[prost(message, optional, tag = "8")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tooltip_data: Option<TooltipData>,
    #[prost(bool, optional, tag = "9")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[prost(bool, optional, tag = "10")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_images: Option<bool>,
    #[prost(bool, optional, tag = "11")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_auto_context: Option<bool>,
    #[prost(bool, optional, tag = "14")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_max_mode: Option<bool>,
    #[prost(int32, optional, tag = "15")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_token_limit: Option<i32>,
    #[prost(int32, optional, tag = "16")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_token_limit_for_max_mode: Option<i32>,
    #[prost(string, optional, tag = "17")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_display_name: Option<String>,
    #[prost(string, optional, tag = "18")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_model_name: Option<String>,
    #[prost(bool, optional, tag = "19")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_non_max_mode: Option<bool>,
    #[prost(message, optional, tag = "20")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tooltip_data_for_max_mode: Option<TooltipData>,
    #[prost(bool, optional, tag = "21")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_recommended_for_background_composer: Option<bool>,
    #[prost(bool, optional, tag = "22")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_plan_mode: Option<bool>,
    #[prost(bool, optional, tag = "23")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_user_added: Option<bool>,
    #[prost(string, optional, tag = "24")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputbox_short_model_name: Option<String>,
    #[prost(bool, optional, tag = "25")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_sandboxing: Option<bool>,
    #[prost(bool, optional, tag = "26")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_cmd_k: Option<bool>,
    #[prost(bool, optional, tag = "27")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only_supports_cmd_k: Option<bool>,
    #[prost(message, repeated, tag = "29")]
    pub parameter_definitions: Vec<ModelParameterDefinition>,
    #[prost(message, repeated, tag = "30")]
    pub variants: Vec<ModelVariant>,
    #[prost(bool, optional, tag = "35")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_hidden: Option<bool>,
    #[prost(string, repeated, tag = "36")]
    pub legacy_slugs: Vec<String>,
    #[prost(string, repeated, tag = "37")]
    pub id_aliases: Vec<String>,
    #[prost(int32, optional, tag = "38")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub named_model_section_index: Option<i32>,
    #[prost(bool, optional, tag = "40")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_in_routed_model_view: Option<bool>,
    #[prost(string, optional, tag = "41")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor_name: Option<String>,
    #[prost(message, optional, tag = "42")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<AvailableModelVendor>,
    #[prost(bool, optional, tag = "43")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_disabled_in_admin_allowlist: Option<bool>,
    #[prost(message, repeated, tag = "48")]
    pub model_picker_badges: Vec<ModelPickerBadge>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TooltipData {
    #[prost(string, optional, tag = "7")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown_content: Option<String>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelParameterDefinition {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, optional, tag = "3")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown_tooltip: Option<String>,
    #[prost(message, optional, tag = "4")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameter_type: Option<ModelParameterType>,
    #[prost(bool, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_cycleable_by_hotkey: Option<bool>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelParameterType {
    #[prost(message, optional, tag = "1")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boolean_parameter: Option<BooleanParameter>,
    #[prost(message, optional, tag = "2")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enum_parameter: Option<EnumParameter>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooleanParameter {
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<BooleanParameterValue>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooleanParameterValue {
    #[prost(string, tag = "1")]
    pub value: String,
    #[prost(string, optional, tag = "2")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[prost(bool, optional, tag = "3")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub increases_model_cost: Option<bool>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnumParameter {
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<EnumParameterValue>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnumParameterValue {
    #[prost(string, tag = "1")]
    pub value: String,
    #[prost(string, optional, tag = "2")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelVariant {
    #[prost(message, repeated, tag = "1")]
    pub parameter_values: Vec<ModelParameterValue>,
    #[prost(string, tag = "2")]
    pub display_name: String,
    #[prost(bool, tag = "3")]
    pub is_max_mode: bool,
    #[prost(bool, optional, tag = "4")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default_max_config: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default_non_max_config: Option<bool>,
    #[prost(message, optional, tag = "6")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tooltip_data: Option<TooltipData>,
    #[prost(string, optional, tag = "8")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name_outside_picker: Option<String>,
    #[prost(string, optional, tag = "9")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant_string_representation: Option<String>,
    #[prost(string, optional, tag = "11")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy_slug: Option<String>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelParameterValue {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPickerBadge {
    #[prost(string, tag = "1")]
    pub label: String,
    #[prost(int32, tag = "2")]
    pub variant: i32,
    #[prost(bool, tag = "3")]
    pub dismiss_on_selection: bool,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableModelVendor {
    #[prost(int32, tag = "1")]
    pub id: i32,
    #[prost(string, tag = "2")]
    pub display_name: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct UsableModelsAddition {
    #[prost(message, repeated, tag = "1")]
    pub models: Vec<agent::ModelDetails>,
}

#[derive(Clone, PartialEq, Message)]
pub struct DefaultModelResponse {
    #[prost(string, tag = "1")]
    pub model: String,
    #[prost(string, tag = "2")]
    pub thinking_model: String,
    #[prost(bool, tag = "3")]
    pub max_mode: bool,
    #[prost(string, tag = "4")]
    pub next_default_set_date: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct DefaultModelNudgeDataResponse {
    #[prost(string, tag = "1")]
    pub nudge_date: String,
    #[prost(bool, tag = "2")]
    pub should_default_switch_on_new_chat: bool,
    #[prost(string, repeated, tag = "3")]
    pub models_with_no_default_switch: Vec<String>,
    #[prost(string, tag = "4")]
    pub conversion_model_override: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AvailableCppModelsResponse {
    #[prost(string, repeated, tag = "1")]
    pub models: Vec<String>,
    #[prost(string, optional, tag = "2")]
    pub default_model: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ModelLabel {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub label: String,
    #[prost(string, optional, tag = "3")]
    pub short_label: Option<String>,
    #[prost(bool, optional, tag = "4")]
    pub supports_agent: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ModelLabelsResponse {
    #[prost(message, repeated, tag = "1")]
    pub model_labels: Vec<ModelLabel>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LastDefaultModelNudgeResponse {
    #[prost(string, tag = "1")]
    pub nudge_date: String,
}

pub fn context_options(context_window_tokens: Option<u64>) -> Vec<(String, String)> {
    let mut contexts = CONTEXTS
        .into_iter()
        .map(|(value, display_name)| (value.to_owned(), display_name.to_owned()))
        .collect::<Vec<_>>();
    if let Some(tokens) = context_window_tokens {
        let value = tokens.to_string();
        let duplicate = contexts
            .iter()
            .any(|(existing, _)| parse_token_count(existing) == Some(tokens));
        if !duplicate {
            contexts.push((value, format!("{} (Custom)", format_token_count(tokens))));
        }
    }
    contexts
}

pub fn default_model_id(models: &[ModelConfig], stored_default: Option<&str>) -> Option<String> {
    let available = models
        .iter()
        .map(|model| model.model_hash.clone())
        .collect::<Vec<_>>();
    resolve_default_model_id(stored_default, &available)
}

pub fn default_model_details(
    models: &[ModelConfig],
    stored_default: Option<&str>,
) -> Option<agent::ModelDetails> {
    let model_id = default_model_id(models, stored_default)?;
    models
        .iter()
        .find(|model| model.model_hash == model_id)
        .map(usable_model)
}

pub fn default_model_response(
    models: &[ModelConfig],
    stored_default: Option<&str>,
) -> DefaultModelResponse {
    let model = default_model_id(models, stored_default).unwrap_or_default();
    DefaultModelResponse {
        thinking_model: model.clone(),
        model,
        max_mode: false,
        next_default_set_date: String::new(),
    }
}

pub fn default_model_nudge_response(models: &[ModelConfig]) -> DefaultModelNudgeDataResponse {
    DefaultModelNudgeDataResponse {
        nudge_date: "0".into(),
        should_default_switch_on_new_chat: false,
        models_with_no_default_switch: models
            .iter()
            .map(|model| model.model_hash.clone())
            .collect(),
        conversion_model_override: String::new(),
    }
}

pub fn available_model(model: &ModelConfig) -> AvailableModel {
    let contexts = context_options(model.context_window_tokens);
    let tooltip = model_tooltip(model);
    let variants = model_variants(&model.model_hash, &model.display_name, &tooltip, &contexts);
    let legacy_slugs: Vec<String> = variants
        .iter()
        .filter_map(|variant| variant.legacy_slug.clone())
        .collect();
    AvailableModel {
        name: model.model_hash.clone(),
        default_on: true,
        is_chat_only: None,
        supports_agent: Some(true),
        degradation_status: Some(0),
        tooltip_data: Some(tooltip.clone()),
        supports_thinking: Some(true),
        supports_images: Some(true),
        supports_auto_context: None,
        supports_max_mode: Some(true),
        context_token_limit: context_limit(model.context_window_tokens),
        context_token_limit_for_max_mode: context_limit(model.context_window_tokens),
        client_display_name: Some(model.display_name.clone()),
        server_model_name: Some(model.model_hash.clone()),
        supports_non_max_mode: Some(true),
        tooltip_data_for_max_mode: Some(tooltip),
        is_recommended_for_background_composer: Some(false),
        supports_plan_mode: Some(true),
        // Cursor treats `is_user_added=true` as a BYOK custom model and filters
        // it against the account's BYOK entitlement once account state loads.
        // BYOK models injected by this server look like normal server
        // models instead so the picker keeps them visible.
        is_user_added: None,
        inputbox_short_model_name: Some(model.display_name.clone()),
        supports_sandboxing: Some(true),
        supports_cmd_k: Some(false),
        only_supports_cmd_k: None,
        parameter_definitions: model_parameters(&contexts),
        variants,
        is_hidden: None,
        id_aliases: Vec::new(),
        legacy_slugs,
        named_model_section_index: Some(1),
        // Cursor's Settings -> Models list filters on
        // `visibleInRoutedModelView !== true`; official named models omit the
        // field. Keep our models in the named-model list so they appear in
        // both Settings and the picker.
        visible_in_routed_model_view: None,
        vendor_name: Some("cursor".into()),
        vendor: Some(AvailableModelVendor {
            id: 6,
            display_name: "Cursor".into(),
        }),
        default_disabled_in_admin_allowlist: None,
        model_picker_badges: vec![ModelPickerBadge {
            label: model
                .group_name
                .clone()
                .unwrap_or_else(|| provider_host(&model.base_url)),
            variant: 1,
            dismiss_on_selection: false,
        }],
    }
}

pub fn model_parameters(contexts: &[(String, String)]) -> Vec<ModelParameterDefinition> {
    vec![
        ModelParameterDefinition {
            id: "context".into(),
            name: "Context".into(),
            markdown_tooltip: Some("Context size used to trigger conversation compaction.".into()),
            parameter_type: Some(ModelParameterType {
                boolean_parameter: None,
                enum_parameter: Some(EnumParameter {
                    values: contexts
                        .iter()
                        .map(|(value, display_name)| EnumParameterValue {
                            value: value.clone(),
                            display_name: Some(display_name.clone()),
                        })
                        .collect(),
                }),
            }),
            is_cycleable_by_hotkey: Some(false),
        },
        ModelParameterDefinition {
            id: "reasoning".into(),
            name: "Effort".into(),
            markdown_tooltip: Some("Effort the model uses to generate its response.".into()),
            parameter_type: Some(ModelParameterType {
                boolean_parameter: None,
                enum_parameter: Some(EnumParameter {
                    values: EFFORTS
                        .into_iter()
                        .map(|(value, display_name)| EnumParameterValue {
                            value: value.into(),
                            display_name: Some(display_name.into()),
                        })
                        .collect(),
                }),
            }),
            is_cycleable_by_hotkey: Some(true),
        },
        ModelParameterDefinition {
            id: "fast".into(),
            name: "Fast".into(),
            markdown_tooltip: Some("Significantly faster but consumes more usage".into()),
            parameter_type: Some(ModelParameterType {
                boolean_parameter: Some(BooleanParameter {
                    values: vec![
                        BooleanParameterValue {
                            value: "false".into(),
                            display_name: None,
                            increases_model_cost: None,
                        },
                        BooleanParameterValue {
                            value: "true".into(),
                            display_name: Some("Fast".into()),
                            increases_model_cost: Some(true),
                        },
                    ],
                }),
                enum_parameter: None,
            }),
            is_cycleable_by_hotkey: Some(false),
        },
    ]
}

pub fn model_variants(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    contexts: &[(String, String)],
) -> Vec<ModelVariant> {
    let mut variants = Vec::with_capacity(contexts.len() * EFFORTS.len() * 2);
    for (context, context_name) in contexts {
        for effort in EFFORTS {
            for fast in [false, true] {
                variants.push(model_variant(
                    name,
                    display_name,
                    tooltip,
                    context,
                    context_name,
                    effort,
                    fast,
                ));
            }
        }
    }
    variants
}

/// Serializes the same catalog entries Cursor receives over the wire into the
/// camelCase JSON shape it persists in `state.vscdb`. Used by the local model
/// cache synchronizer so the picker keeps BYOK models after the agent-host
/// module refreshes its own official-only catalog.
pub fn cursor_catalog_entries(models: &[ModelConfig]) -> Vec<Value> {
    models
        .iter()
        .map(|model| available_model_json(&available_model(model)))
        .collect()
}

pub fn available_model_json(model: &AvailableModel) -> Value {
    serde_json::to_value(model).expect("AvailableModel serialization is infallible")
}

pub fn usable_model(model: &ModelConfig) -> agent::ModelDetails {
    agent::ModelDetails {
        model_id: model.model_hash.clone(),
        display_model_id: model.model_hash.clone(),
        display_name: model.display_name.clone(),
        display_name_short: model.display_name.clone(),
        thinking_details: Some(agent::ThinkingDetails::default()),
        credentials: Some(cli_local_model_credentials()),
        ..Default::default()
    }
}

fn context_limit(context_window_tokens: Option<u64>) -> Option<i32> {
    context_window_tokens.and_then(|tokens| i32::try_from(tokens).ok())
}

/// Fallback badge label: hostname extracted from `base_url`. Stored URLs are
/// validated as HTTP(S) URLs with a host, so parse failure returns `base_url`
/// trimmed as a defensive fallback.
fn provider_host(base_url: &str) -> String {
    url::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_else(|| base_url.trim().into())
}

fn model_variant(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    context: &str,
    context_name: &str,
    (effort, effort_name): (&str, &str),
    fast: bool,
) -> ModelVariant {
    let mut suffix = Vec::with_capacity(3);
    if context != DEFAULT_CONTEXT {
        suffix.push(context_name);
    }
    suffix.push(effort_name);
    if fast {
        suffix.push("Fast");
    }
    let suffix = suffix.join(" ");
    let display_name = format!(
        "{display_name} <span style=\"color: var(--cursor-text-tertiary);\">{suffix}</span>"
    );
    let is_default = context == DEFAULT_CONTEXT && !fast && effort == "high";
    let parameter_values = vec![
        ModelParameterValue {
            id: "context".into(),
            value: context.into(),
        },
        ModelParameterValue {
            id: "reasoning".into(),
            value: effort.into(),
        },
        ModelParameterValue {
            id: "fast".into(),
            value: fast.to_string(),
        },
    ];
    ModelVariant {
        parameter_values,
        display_name: display_name.clone(),
        is_max_mode: false,
        is_default_max_config: is_default.then_some(true),
        is_default_non_max_config: is_default.then_some(true),
        tooltip_data: Some(tooltip.clone()),
        display_name_outside_picker: Some(display_name),
        variant_string_representation: Some(format!(
            "{name}[context={context},reasoning={effort},fast={fast}]"
        )),
        legacy_slug: Some(format!(
            "{name}-{context}-{effort}{}",
            if fast { "-fast" } else { "" }
        )),
    }
}

fn model_tooltip(model: &ModelConfig) -> TooltipData {
    TooltipData {
        markdown_content: Some(model.tooltip_data.clone()),
    }
}

fn cli_local_model_credentials() -> agent::model_details::Credentials {
    agent::model_details::Credentials::ApiKeyCredentials(agent::ApiKeyCredentials {
        api_key: CLI_LOCAL_MODEL_API_KEY.into(),
        base_url: None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::*;
    use crate::model::{ModelType, OPENAI_CHAT_ENDPOINT};

    fn model() -> ModelConfig {
        ModelConfig {
            model_hash: "local-model-hash".into(),
            sort_order: 0,
            display_name: "Local Model".into(),
            group_name: None,
            model_type: ModelType::OpenAi,
            base_url: "https://Provider.Example/v1/chat/completions".into(),
            use_full_url: true,
            api_key: "provider-secret".into(),
            tooltip_data: "Local Model tooltip".into(),
            model_id: "upstream-model".into(),
            reasoning_effort: None,
            openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
            openai_extra_params_enabled: false,
            openai_extra_params: json!({}),
            custom_headers_enabled: false,
            custom_headers: json!({}),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: json!({}),
            context_window_tokens: None,
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            anthropic_thinking_effort: None,
            thinking_budget_tokens: None,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn cli_model_details_use_local_routing_credentials() {
        let details = usable_model(&model());
        assert_eq!(details.model_id, "local-model-hash");
        assert_eq!(details.display_name, "Local Model");
        let agent::model_details::Credentials::ApiKeyCredentials(credentials) =
            details.credentials.expect("API credentials")
        else {
            panic!("expected API key credentials");
        };
        assert_eq!(credentials.api_key, CLI_LOCAL_MODEL_API_KEY);
        assert_eq!(credentials.base_url, None);
        assert_ne!(credentials.api_key, "provider-secret");
    }

    #[test]
    fn local_models_look_like_normal_server_models() {
        let available = available_model(&model());
        assert_eq!(available.is_user_added, None);
        assert_eq!(available.is_hidden, None);
        assert_eq!(available.visible_in_routed_model_view, None);
        assert_eq!(available.supports_auto_context, None);
        assert!(available.id_aliases.is_empty());
        assert!(available
            .legacy_slugs
            .contains(&"local-model-hash-200k-high".to_string()));
        assert_eq!(available.variants.len(), CONTEXTS.len() * EFFORTS.len() * 2);
    }

    #[test]
    fn configured_context_window_is_sent_to_cursor_and_deduplicates_presets() {
        let mut preset = model();
        preset.context_window_tokens = Some(1_000_000);
        let available = available_model(&preset);
        assert_eq!(available.context_token_limit, Some(1_000_000));
        assert_eq!(available.context_token_limit_for_max_mode, Some(1_000_000));
        assert_eq!(context_options(Some(1_000_000)).len(), CONTEXTS.len());

        let mut custom = model();
        custom.context_window_tokens = Some(256_000);
        let custom_contexts = context_options(Some(256_000));
        assert_eq!(custom_contexts.len(), CONTEXTS.len() + 1);
        assert_eq!(
            custom_contexts.last().unwrap(),
            &("256000".to_string(), "256K (Custom)".to_string())
        );
        let custom_available = available_model(&custom);
        assert_eq!(
            custom_available.variants.len(),
            (CONTEXTS.len() + 1) * EFFORTS.len() * 2
        );
    }

    #[test]
    fn cli_default_responses_prefer_the_persisted_model() {
        let mut second = model();
        second.model_hash = "second-model-hash".into();
        second.display_name = "Second Model".into();
        let models = vec![model(), second];

        let details = default_model_details(&models, None).expect("default model");
        assert_eq!(details.model_id, "local-model-hash");

        let details =
            default_model_details(&models, Some("second-model-hash")).expect("default model");
        assert_eq!(details.model_id, "second-model-hash");
        assert_eq!(details.display_name, "Second Model");

        let response = default_model_response(&models, Some("second-model-hash"));
        assert_eq!(response.model, "second-model-hash");
        assert_eq!(response.thinking_model, "second-model-hash");
        assert!(!response.max_mode);
        assert!(response.next_default_set_date.is_empty());

        let stale = default_model_response(&models, Some("deleted-model"));
        assert_eq!(stale.model, "local-model-hash");

        let nudge = default_model_nudge_response(&models);
        assert_eq!(nudge.nudge_date, "0");
        assert!(!nudge.should_default_switch_on_new_chat);
        assert_eq!(
            nudge.models_with_no_default_switch,
            vec!["local-model-hash", "second-model-hash"]
        );
        assert!(nudge.conversion_model_override.is_empty());
    }

    #[test]
    fn serde_json_shape_matches_cursor_camelcase_contract_exactly() {
        let mut configured = model();
        configured.group_name = Some("DeepSeek".into());
        configured.context_window_tokens = Some(256_000);

        let available = available_model(&configured);
        let value = serde_json::to_value(&available).unwrap();
        assert_eq!(
            cursor_catalog_entries(std::slice::from_ref(&configured)),
            vec![value.clone()]
        );

        let object = value.as_object().expect("AvailableModel JSON object");
        let expected_keys: BTreeSet<&str> = [
            "name",
            "defaultOn",
            "supportsAgent",
            "degradationStatus",
            "tooltipData",
            "supportsThinking",
            "supportsImages",
            "supportsMaxMode",
            "contextTokenLimit",
            "contextTokenLimitForMaxMode",
            "clientDisplayName",
            "serverModelName",
            "supportsNonMaxMode",
            "tooltipDataForMaxMode",
            "isRecommendedForBackgroundComposer",
            "supportsPlanMode",
            "inputboxShortModelName",
            "supportsSandboxing",
            "supportsCmdK",
            "parameterDefinitions",
            "variants",
            "legacySlugs",
            "idAliases",
            "namedModelSectionIndex",
            "vendorName",
            "vendor",
            "modelPickerBadges",
        ]
        .into_iter()
        .collect();
        let actual_keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(actual_keys, expected_keys);

        // Scalar & array invariants (None fields omitted, empty Vec fields retained).
        assert_eq!(object["name"], json!("local-model-hash"));
        assert_eq!(object["defaultOn"], json!(true));
        assert_eq!(object["supportsAgent"], json!(true));
        assert_eq!(object["degradationStatus"], json!(0));
        assert_eq!(
            object["tooltipData"],
            json!({ "markdownContent": "Local Model tooltip" })
        );
        assert_eq!(object["contextTokenLimit"], json!(256_000));
        assert_eq!(object["contextTokenLimitForMaxMode"], json!(256_000));
        assert_eq!(object["isRecommendedForBackgroundComposer"], json!(false));
        assert_eq!(object["supportsCmdK"], json!(false));
        assert_eq!(object["idAliases"], json!([]));
        assert_eq!(object["namedModelSectionIndex"], json!(1));
        assert_eq!(object["vendorName"], json!("cursor"));
        assert_eq!(
            object["vendor"],
            json!({ "id": 6, "displayName": "Cursor" })
        );
        assert_eq!(
            object["modelPickerBadges"],
            json!([{
                "label": "DeepSeek",
                "variant": 1,
                "dismissOnSelection": false
            }])
        );

        // Parameter definitions exact shape (including omitted None keys in BooleanParameterValue).
        assert_eq!(
            object["parameterDefinitions"],
            json!([
                {
                    "id": "context",
                    "name": "Context",
                    "markdownTooltip": "Context size used to trigger conversation compaction.",
                    "parameterType": {
                        "enumParameter": {
                            "values": [
                                { "value": "200k", "displayName": "200K" },
                                { "value": "356k", "displayName": "356K" },
                                { "value": "500k", "displayName": "500K" },
                                { "value": "800k", "displayName": "800K" },
                                { "value": "1m", "displayName": "1M" },
                                { "value": "256000", "displayName": "256K (Custom)" }
                            ]
                        }
                    },
                    "isCycleableByHotkey": false
                },
                {
                    "id": "reasoning",
                    "name": "Effort",
                    "markdownTooltip": "Effort the model uses to generate its response.",
                    "parameterType": {
                        "enumParameter": {
                            "values": [
                                { "value": "low", "displayName": "Low" },
                                { "value": "medium", "displayName": "Medium" },
                                { "value": "high", "displayName": "High" },
                                { "value": "xhigh", "displayName": "Extra High" },
                                { "value": "max", "displayName": "Max" }
                            ]
                        }
                    },
                    "isCycleableByHotkey": true
                },
                {
                    "id": "fast",
                    "name": "Fast",
                    "markdownTooltip": "Significantly faster but consumes more usage",
                    "parameterType": {
                        "booleanParameter": {
                            "values": [
                                { "value": "false" },
                                { "value": "true", "displayName": "Fast", "increasesModelCost": true }
                            ]
                        }
                    },
                    "isCycleableByHotkey": false
                }
            ])
        );

        // Default variant carries isDefaultMaxConfig / isDefaultNonMaxConfig; non-default omits them.
        let variants = object["variants"].as_array().unwrap();
        let default_variant = variants
            .iter()
            .find(|variant| variant["legacySlug"] == "local-model-hash-200k-high")
            .expect("default variant");
        assert_eq!(
            default_variant,
            &json!({
                "parameterValues": [
                    { "id": "context", "value": "200k" },
                    { "id": "reasoning", "value": "high" },
                    { "id": "fast", "value": "false" }
                ],
                "displayName": "Local Model <span style=\"color: var(--cursor-text-tertiary);\">High</span>",
                "isMaxMode": false,
                "isDefaultMaxConfig": true,
                "isDefaultNonMaxConfig": true,
                "tooltipData": { "markdownContent": "Local Model tooltip" },
                "displayNameOutsidePicker": "Local Model <span style=\"color: var(--cursor-text-tertiary);\">High</span>",
                "variantStringRepresentation": "local-model-hash[context=200k,reasoning=high,fast=false]",
                "legacySlug": "local-model-hash-200k-high"
            })
        );

        let custom_fast_variant = variants
            .iter()
            .find(|variant| variant["legacySlug"] == "local-model-hash-256000-xhigh-fast")
            .expect("custom fast variant");
        assert_eq!(
            custom_fast_variant,
            &json!({
                "parameterValues": [
                    { "id": "context", "value": "256000" },
                    { "id": "reasoning", "value": "xhigh" },
                    { "id": "fast", "value": "true" }
                ],
                "displayName": "Local Model <span style=\"color: var(--cursor-text-tertiary);\">256K (Custom) Extra High Fast</span>",
                "isMaxMode": false,
                "tooltipData": { "markdownContent": "Local Model tooltip" },
                "displayNameOutsidePicker": "Local Model <span style=\"color: var(--cursor-text-tertiary);\">256K (Custom) Extra High Fast</span>",
                "variantStringRepresentation": "local-model-hash[context=256000,reasoning=xhigh,fast=true]",
                "legacySlug": "local-model-hash-256000-xhigh-fast"
            })
        );

        // Without group_name or context_window_tokens, badge falls back to lowercase host
        // and context limit keys are omitted.
        let bare = serde_json::to_value(available_model(&model())).unwrap();
        assert!(bare.get("contextTokenLimit").is_none());
        assert!(bare.get("contextTokenLimitForMaxMode").is_none());
        assert_eq!(
            bare["modelPickerBadges"][0]["label"],
            json!("provider.example")
        );
    }

    #[test]
    fn tooltip_without_markdown_serializes_to_empty_object() {
        let empty = TooltipData {
            markdown_content: None,
        };
        assert_eq!(serde_json::to_value(&empty).unwrap(), json!({}));
    }
}
