//! Remembers parent-selected subagent model variants until the child starts.
//!
//! Cursor's Task tool only sends a model string to the client. The selected
//! variant (context window, reasoning effort, fast mode) arrives separately in
//! `subagent_model_overrides`; keep it keyed by the Task call id so the child
//! run can apply it before the saved model defaults are configured.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;

use crate::model::{ModelConfig, ModelSpec};

const ENTRY_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_ENTRIES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentModelChoice {
    pub alias: String,
    pub model_hash: String,
}

/// Configured models the model may name in the Task `model` parameter.
/// Aliases stay stable for a given model set and are rendered into the request
/// context, so the Task tool schema itself does not change when models change.
#[derive(Clone, Debug, Default)]
pub struct SubagentModelChoices {
    choices: Vec<SubagentModelChoice>,
}

impl SubagentModelChoices {
    pub fn from_models(models: &[ModelConfig]) -> Self {
        let mut counts = HashMap::<String, usize>::new();
        for model in models {
            if let Some(base) = alias_base(model) {
                *counts.entry(base.to_ascii_lowercase()).or_default() += 1;
            }
        }
        let mut used = HashSet::new();
        let mut choices = Vec::with_capacity(models.len());
        for model in models {
            if model.model_hash.trim().is_empty() {
                continue;
            }
            let Some(base) = alias_base(model) else {
                continue;
            };
            let key = base.to_ascii_lowercase();
            // `inherit` is reserved by the Task contract and must stay usable
            // even when a configured model happens to have that display name.
            let reserved = base.eq_ignore_ascii_case("inherit");
            let mut alias = if !reserved && counts.get(&key).copied().unwrap_or_default() == 1 {
                base.clone()
            } else if let Some(group) = model.group_name.as_deref().and_then(clean_label) {
                format!("{base} ({group})")
            } else {
                format!("{base} ({})", short_hash(&model.model_hash))
            };
            while !used.insert(alias.to_ascii_lowercase()) {
                alias = format!("{base} ({})", short_hash(&model.model_hash));
            }
            choices.push(SubagentModelChoice {
                alias,
                model_hash: model.model_hash.clone(),
            });
        }
        choices.sort_by(|left, right| {
            left.alias
                .to_ascii_lowercase()
                .cmp(&right.alias.to_ascii_lowercase())
                .then(left.model_hash.cmp(&right.model_hash))
        });
        Self { choices }
    }

    #[cfg(test)]
    pub(crate) fn from_choices(choices: Vec<SubagentModelChoice>) -> Self {
        Self { choices }
    }

    pub fn is_empty(&self) -> bool {
        self.choices.is_empty()
    }

    pub fn choices(&self) -> &[SubagentModelChoice] {
        &self.choices
    }

    /// Resolves a configured model hash or a rendered alias.
    pub fn resolve(&self, value: &str) -> Option<&str> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        self.choices
            .iter()
            .find(|choice| choice.model_hash.eq_ignore_ascii_case(value))
            .or_else(|| {
                self.choices
                    .iter()
                    .find(|choice| choice.alias.eq_ignore_ascii_case(value))
            })
            .map(|choice| choice.model_hash.as_str())
    }

    pub fn invalid_model_message(&self, value: &str) -> String {
        if self.choices.is_empty() {
            return format!(
                "Invalid subagent model \"{value}\". No configured subagent models are available; omit the model parameter to inherit the parent model."
            );
        }
        let aliases = self
            .choices
            .iter()
            .map(|choice| choice.alias.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Invalid subagent model \"{value}\". Available subagent models: {aliases}. Omit the model parameter to inherit the subagent-type default."
        )
    }

    pub fn section(&self) -> Option<String> {
        if self.choices.is_empty() {
            return None;
        }
        let mut section = String::from("<available_subagent_models>\n");
        section.push_str(
            "Use one of these names as the Task model parameter only when the user explicitly requests a subagent model. Omit model to inherit the subagent-type default.\n",
        );
        for choice in &self.choices {
            section.push_str(&format!("- {}\n", choice.alias));
        }
        section.push_str("</available_subagent_models>");
        Some(section)
    }
}

fn alias_base(model: &ModelConfig) -> Option<String> {
    clean_label(&model.display_name).or_else(|| clean_label(&model.model_id))
}

/// Keeps aliases safe to render inside the prompt context: collapse
/// whitespace, drop control characters, and neutralize XML delimiters.
fn clean_label(value: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(value.len());
    let mut last_space = false;
    for character in value.chars() {
        if character.is_whitespace() || character.is_control() {
            if !last_space {
                cleaned.push(' ');
                last_space = true;
            }
        } else if matches!(character, '<' | '>' | '&') {
            cleaned.push('_');
            last_space = false;
        } else {
            cleaned.push(character);
            last_space = false;
        }
    }
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(6).collect()
}

#[derive(Clone, Debug, Default)]
pub struct SubagentModelRegistry {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

#[derive(Debug)]
struct Entry {
    recorded_at: Instant,
    model: ModelSpec,
}

impl SubagentModelRegistry {
    pub fn remember(&self, tool_call_id: &str, model: ModelSpec) {
        if tool_call_id.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.recorded_at) <= ENTRY_TTL);
        entries.insert(
            tool_call_id.to_string(),
            Entry {
                recorded_at: now,
                model,
            },
        );
        while entries.len() > MAX_ENTRIES {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.recorded_at)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
    }

    /// Returns the variant for every run on the child transport, including
    /// follow-up messages that reuse the parent Task call id. A successful
    /// lookup refreshes the TTL so a long-running subagent keeps its variant.
    pub fn get(&self, tool_call_id: &str) -> Option<ModelSpec> {
        let now = Instant::now();
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.recorded_at) <= ENTRY_TTL);
        let entry = entries.get_mut(tool_call_id)?;
        entry.recorded_at = now;
        Some(entry.model.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelType;

    fn model(context_window_tokens: u64) -> ModelSpec {
        let mut model = ModelSpec::new("model-hash");
        model.context_window_tokens = Some(context_window_tokens);
        model
    }

    fn config(hash: &str, display_name: &str, group_name: Option<&str>) -> ModelConfig {
        ModelConfig {
            model_hash: hash.into(),
            sort_order: 0,
            display_name: display_name.into(),
            group_name: group_name.map(str::to_string),
            model_type: ModelType::OpenAi,
            base_url: "https://example.com".into(),
            use_full_url: false,
            api_key: String::new(),
            tooltip_data: String::new(),
            model_id: display_name.into(),
            reasoning_effort: None,
            openai_endpoint: crate::model::OPENAI_CHAT_ENDPOINT.into(),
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
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn returns_a_remembered_variant_for_follow_up_runs() {
        let registry = SubagentModelRegistry::default();
        registry.remember("call-1", model(1_000_000));

        let first = registry.get("call-1").expect("variant is registered");
        let second = registry.get("call-1").expect("variant stays registered");
        assert_eq!(first.context_window_tokens, Some(1_000_000));
        assert_eq!(second.context_window_tokens, Some(1_000_000));
    }

    #[test]
    fn ignores_empty_call_ids() {
        let registry = SubagentModelRegistry::default();
        registry.remember("", model(1_000_000));
        assert!(registry.get("").is_none());
    }

    #[test]
    fn choices_disambiguate_duplicate_display_names() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", None),
            config("bbbbbbbb", "Qwen", Some("OpenRouter")),
            config("cccccccc", "DeepSeek", None),
        ]);

        let aliases = choices
            .choices()
            .iter()
            .map(|choice| choice.alias.as_str())
            .collect::<Vec<_>>();
        assert_eq!(aliases, ["DeepSeek", "Qwen (aaaaaa)", "Qwen (OpenRouter)"]);
    }

    #[test]
    fn resolves_aliases_and_hashes_case_insensitively() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", None),
            config("bbbbbbbb", "DeepSeek", None),
        ]);

        assert_eq!(choices.resolve("qwen"), Some("aaaaaaaa"));
        assert_eq!(choices.resolve("DeepSeek"), Some("bbbbbbbb"));
        assert_eq!(choices.resolve(" AAAAAAAA "), Some("aaaaaaaa"));
        assert_eq!(choices.resolve("unknown"), None);
    }

    #[test]
    fn invalid_model_message_lists_the_available_aliases() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", None),
            config("bbbbbbbb", "DeepSeek", None),
        ]);

        let message = choices.invalid_model_message("unknown");
        assert!(message.contains("Qwen"), "{message}");
        assert!(message.contains("DeepSeek"), "{message}");
    }

    #[test]
    fn renders_a_stable_available_models_section() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", None),
            config("bbbbbbbb", "DeepSeek", None),
        ]);

        let section = choices.section().expect("section");
        assert!(section.starts_with("<available_subagent_models>"));
        assert!(section.contains("- Qwen\n"));
        assert!(section.contains("- DeepSeek\n"));
        assert!(section.ends_with("</available_subagent_models>"));
    }

    #[test]
    fn empty_choices_have_no_section_and_explain_the_fallback() {
        let choices = SubagentModelChoices::default();

        assert!(choices.section().is_none());
        let message = choices.invalid_model_message("Qwen");
        assert!(
            message.contains("No configured subagent models are available"),
            "{message}"
        );
    }

    #[test]
    fn whitespace_only_display_name_falls_back_to_model_id() {
        let mut model = config("aaaaaaaa", "   ", None);
        model.model_id = "qwen-upstream".into();

        let choices = SubagentModelChoices::from_models(&[model]);

        assert_eq!(choices.resolve("qwen-upstream"), Some("aaaaaaaa"));
    }

    #[test]
    fn aliases_neutralize_prompt_delimiters_and_control_characters() {
        let choices =
            SubagentModelChoices::from_models(&[config("aaaaaaaa", "  <Qwen & Co>\n", None)]);

        let section = choices.section().expect("section");
        assert!(!section.contains("<Qwen"), "{section}");
        assert!(section.contains("Qwen"), "{section}");
        assert_eq!(section.lines().count(), 4, "{section}");
    }

    #[test]
    fn case_insensitive_duplicate_display_names_stay_unique() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", None),
            config("bbbbbbbb", "qwen", None),
        ]);

        let mut aliases = choices
            .choices()
            .iter()
            .map(|choice| choice.alias.to_ascii_lowercase())
            .collect::<Vec<_>>();
        aliases.sort();
        aliases.dedup();
        assert_eq!(aliases.len(), 2, "{aliases:?}");
    }

    #[test]
    fn reserved_inherit_alias_is_disambiguated() {
        let choices = SubagentModelChoices::from_models(&[config("aaaaaaaa", "inherit", None)]);

        assert_eq!(choices.resolve("inherit"), None);
        assert_eq!(choices.resolve("inherit (aaaaaa)"), Some("aaaaaaaa"));
    }

    #[test]
    fn models_with_an_empty_hash_are_ignored() {
        let choices = SubagentModelChoices::from_models(&[config("", "Broken", None)]);

        assert!(choices.is_empty());
    }

    #[test]
    fn duplicate_display_and_group_falls_back_to_hash() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", Some("Group")),
            config("bbbbbbbb", "Qwen", Some("Group")),
        ]);

        let aliases = choices
            .choices()
            .iter()
            .map(|choice| choice.alias.as_str())
            .collect::<Vec<_>>();
        assert!(aliases.contains(&"Qwen (Group)"), "{aliases:?}");
        assert!(aliases.contains(&"Qwen (bbbbbb)"), "{aliases:?}");
    }

    #[test]
    fn non_ascii_display_names_resolve_exactly() {
        let choices = SubagentModelChoices::from_models(&[config("aaaaaaaa", "通义千问", None)]);

        assert_eq!(choices.resolve("通义千问"), Some("aaaaaaaa"));
        assert!(choices.section().expect("section").contains("- 通义千问"));
    }
}
