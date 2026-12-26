import type { Model } from "../api";

export function modelProviderDomain(baseUrl: string): string {
  const value = baseUrl.trim();
  try {
    return new URL(value).hostname.toLowerCase() || value;
  } catch {
    try {
      return new URL(`https://${value}`).hostname.toLowerCase() || value;
    } catch {
      return value;
    }
  }
}

export function modelProviderName(model: Pick<Model, "group_name" | "base_url">): string {
  return model.group_name?.trim() || modelProviderDomain(model.base_url);
}
