import type { Model, ModelInput } from "../../shared/api";
import { defaultCustomHeadersText } from "../../shared/utils/modelDefaults";

export type CursorModelDraft = {
  model: ModelInput;
  openAIExtraParamsText: string;
  customHeadersText: string;
  anthropicExtraParamsText: string;
};

export function emptyCursorModelDraft(sortOrder = 0): CursorModelDraft {
  return {
    model: {
      sort_order: sortOrder,
      display_name: "",
      group_name: null,
      type: "openai",
      base_url: "",
      use_full_url: false,
      api_key: "",
      tooltip_data: "",
      model_id: "",
      reasoning_effort: null,
      openai_endpoint: "/v1/responses",
      openai_extra_params_enabled: false,
      openai_extra_params: {},
      custom_headers_enabled: false,
      custom_headers: {},
      anthropic_extra_params_enabled: false,
      anthropic_extra_params: {},
      context_window_tokens: null,
      max_completion_tokens: null,
      anthropic_max_tokens: null,
      anthropic_thinking_effort: "xhigh",
      thinking_budget_tokens: null,
    },
    openAIExtraParamsText: "{}",
    customHeadersText: defaultCustomHeadersText,
    anthropicExtraParamsText: "{}",
  };
}

export function modelInput(model: Model): ModelInput {
  const { model_hash: _hash, created_at_ms: _created, updated_at_ms: _updated, ...input } = model;
  return input;
}

export function draftFromModel(model: Model): CursorModelDraft {
  return {
    model: modelInput(model),
    openAIExtraParamsText: JSON.stringify(model.openai_extra_params, null, 2),
    customHeadersText: JSON.stringify(model.custom_headers, null, 2),
    anthropicExtraParamsText: JSON.stringify(model.anthropic_extra_params, null, 2),
  };
}

export function duplicateModelInput(model: Model, existingModels: readonly Model[]): ModelInput {
  const names = new Set(existingModels.map((item) => item.display_name));
  const baseName = t("{name} 副本", { name: model.display_name });
  let displayName = baseName;
  let suffix = 2;
  while (names.has(displayName)) {
    displayName = `${baseName} ${suffix}`;
    suffix += 1;
  }
  return {
    ...modelInput(model),
    sort_order: existingModels.length + 1,
    display_name: displayName,
  };
}

export function draftInput(draft: CursorModelDraft): ModelInput {
  const model: ModelInput = {
    ...draft.model,
    display_name: draft.model.display_name.trim(),
    base_url: draft.model.base_url.trim(),
    api_key: draft.model.api_key.trim(),
    tooltip_data: draft.model.tooltip_data.trim(),
    model_id: draft.model.model_id.trim(),
    openai_extra_params: parseObject(draft.openAIExtraParamsText, t("OpenAI 额外参数")),
    custom_headers: parseHeaders(draft.customHeadersText),
    anthropic_extra_params: parseObject(draft.anthropicExtraParamsText, t("Anthropic 额外参数")),
  };
  if (!model.display_name || !model.base_url || !model.api_key || !model.tooltip_data || !model.model_id) {
    throw new Error(t("服务器地址或完整请求 URL、API Key、模型名称、显示名称和备注不能为空"));
  }
  for (const [label, value] of [
    [t("上下文窗口 Token"), model.context_window_tokens],
    [t("最大输出 Token"), model.type === "openai" ? model.max_completion_tokens : model.anthropic_max_tokens],
    [t("思考预算 Token"), model.thinking_budget_tokens],
  ] as const) {
    if (value !== null && (!Number.isSafeInteger(value) || value <= 0)) {
      throw new Error(t("{label} 必须是大于 0 的整数", { label }));
    }
  }
  return model;
}

export function parseHeaders(text: string): Record<string, string> {
  const parsed = parseObject(text, t("自定义 Headers"));
  if (Object.values(parsed).some((value) => typeof value !== "string")) {
    throw new Error(t("自定义 Headers 的值必须都是字符串"));
  }
  return parsed as Record<string, string>;
}

export function parseObject(text: string, label: string): Record<string, unknown> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text || "{}");
  } catch {
    throw new Error(t("{label} 必须是有效 JSON", { label }));
  }
  if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") {
    throw new Error(t("{label} 必须是 JSON 对象", { label }));
  }
  return parsed as Record<string, unknown>;
}
