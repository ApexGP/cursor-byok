import { useSyncExternalStore } from "react";
import { api, type CursorHarnessStatus, type Model, type ModelInput, type PortSettings, type TokenPricingSettings } from "../api";
import { applyTheme, isThemeId, type ThemeId } from "../theme/theme";
import { errorMessage } from "../utils/error";

export const DEFAULT_TOKEN_PRICING: TokenPricingSettings = {
  input_per_million: 5.0,
  output_per_million: 25.0,
  cache_read_per_million: 0.5,
  cache_write_per_million: 6.25,
};

export type AppSnapshot = {
  models: Model[];
  defaultModelId: string | null;
  detailed: boolean;
  ports: PortSettings;
  pricing: TokenPricingSettings;
  busy: boolean;
  error: string | null;
  theme: ThemeId;
  cursorHarness: CursorHarnessStatus | null;
  cursorBusy: boolean;
  dataVersion: number;
};

const savedTheme = (): ThemeId => {
  const saved = localStorage.getItem("cursor-byok.theme");
  return isThemeId(saved) ? saved : "default-dark";
};

let snapshot: AppSnapshot = {
  models: [],
  defaultModelId: null,
  detailed: false,
  ports: { proxy_port: 0, service_port: 0 },
  pricing: DEFAULT_TOKEN_PRICING,
  busy: false,
  error: null,
  theme: savedTheme(),
  cursorHarness: null,
  cursorBusy: false,
  dataVersion: 0,
};

const listeners = new Set<() => void>();

function update(patch: Partial<AppSnapshot>) {
  snapshot = { ...snapshot, ...patch };
  listeners.forEach((listener) => listener());
}

async function perform(task: () => Promise<void>) {
  update({ error: null });
  try {
    await task();
  } catch (cause) {
    update({ error: errorMessage(cause) });
  }
}

async function runRefresh(bumpDataVersion: boolean): Promise<void> {
  update({
    busy: true,
    error: null,
    ...(bumpDataVersion ? { dataVersion: snapshot.dataVersion + 1 } : {}),
  });
  try {
    const [models, defaultModel, settings, ports, pricing, cursorHarness] = await Promise.all([
      api.models(),
      api.defaultModel(),
      api.observability(),
      api.ports(),
      api.pricingSettings(),
      api.cursorHarness(),
    ]);
    update({ models, defaultModelId: defaultModel.model_id, detailed: settings.detailed, ports, pricing, cursorHarness });
  } catch (cause) {
    update({ error: errorMessage(cause) });
  } finally {
    update({ busy: false });
  }
}

export const appStore = {
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
  getSnapshot: () => snapshot,

  bumpDataVersion(): void {
    update({ dataVersion: snapshot.dataVersion + 1 });
  },

  async refresh(): Promise<void> {
    await runRefresh(false);
  },

  async refreshAll(): Promise<void> {
    await runRefresh(true);
  },

  async refreshModels(options?: { includeDefault?: boolean }): Promise<void> {
    if (snapshot.error !== null) update({ error: null });
    try {
      if (options?.includeDefault) {
        const [models, defaultModel, cursorHarness] = await Promise.all([
          api.models(),
          api.defaultModel(),
          api.cursorHarness(),
        ]);
        update({ models, defaultModelId: defaultModel.model_id, cursorHarness });
      } else {
        const [models, cursorHarness] = await Promise.all([
          api.models(),
          api.cursorHarness(),
        ]);
        update({ models, cursorHarness });
      }
    } catch (cause) {
      update({ error: errorMessage(cause) });
    }
  },

  async refreshCursorHarness(): Promise<void> {
    update({ cursorBusy: true, error: null });
    try {
      update({ cursorHarness: await api.cursorHarness() });
    } catch (cause) {
      update({ error: errorMessage(cause) });
    } finally {
      update({ cursorBusy: false });
    }
  },

  async deleteModel(modelHash: string) {
    await perform(async () => {
      await api.deleteModel(modelHash);
      await appStore.refreshModels({ includeDefault: true });
    });
  },

  async setDefaultModel(modelId: string | null) {
    update({ cursorBusy: true, error: null });
    try {
      const saved = await api.setDefaultModel(modelId);
      update({ defaultModelId: saved.model_id });
    } catch (cause) {
      update({ error: errorMessage(cause) });
    } finally {
      update({ cursorBusy: false });
    }
  },

  async initializeCursorCa() {
    update({ cursorBusy: true, error: null });
    try {
      const status = await api.initializeCursorCa();
      update({ cursorHarness: status });
      return status;
    } catch (cause) {
      update({ error: errorMessage(cause) });
      return null;
    } finally { update({ cursorBusy: false }); }
  },
  async setCursorEnabled(enabled: boolean) {
    update({ cursorBusy: true, error: null });
    try { update({ cursorHarness: await api.setCursorEnabled(enabled) }); }
    catch (cause) { update({ error: errorMessage(cause) }); }
    finally { update({ cursorBusy: false }); }
  },
  async restartCursor() {
    update({ cursorBusy: true, error: null });
    try { update({ cursorHarness: await api.restartCursor() }); }
    catch (cause) { update({ error: errorMessage(cause) }); }
    finally { update({ cursorBusy: false }); }
  },
  async createModels(models: ModelInput[]) {
    update({ cursorBusy: true, error: null });
    try {
      const created = await api.createModels(models);
      await appStore.refreshModels({ includeDefault: true });
      return created;
    } catch (cause) {
      update({ error: errorMessage(cause) });
      return null;
    } finally { update({ cursorBusy: false }); }
  },
  async updateCursorModel(hash: string, model: ModelInput) {
    update({ cursorBusy: true, error: null });
    try {
      const updated = await api.updateModel(hash, model);
      await appStore.refreshModels();
      return updated;
    } catch (cause) {
      update({ error: errorMessage(cause) });
      return null;
    } finally { update({ cursorBusy: false }); }
  },
  async reorderCursorModels(modelHashes: string[]) {
    const previous = snapshot.models;
    const byHash = new Map(previous.map((model) => [model.model_hash, model]));
    if (modelHashes.length !== previous.length || new Set(modelHashes).size !== previous.length) {
      update({ error: t("模型配置已发生变化，请刷新后重试") });
      return false;
    }
    const reordered: Model[] = [];
    for (const [index, hash] of modelHashes.entries()) {
      const model = byHash.get(hash);
      if (!model) {
        update({ error: t("模型配置已发生变化，请刷新后重试") });
        return false;
      }
      reordered.push({ ...model, sort_order: index + 1 });
    }
    update({ models: reordered, cursorBusy: true, error: null });
    try {
      update({ models: await api.reorderModels(modelHashes) });
      return true;
    } catch (cause) {
      update({
        models: previous,
        error: errorMessage(cause),
      });
      return false;
    } finally {
      update({ cursorBusy: false });
    }
  },

  async openCallDetails(callId: string) {
    await perform(() => api.openCallDetails(callId));
  },
  async updateDetailed(detailed: boolean) {
    await perform(async () => update(await api.setObservability(detailed)));
  },
  async updatePorts(ports: PortSettings) {
    try {
      update({ error: null });
      update({ ports: await api.setPorts(ports) });
      return true;
    } catch (cause) {
      update({ error: errorMessage(cause) });
      return false;
    }
  },
  async updatePricingSettings(pricing: TokenPricingSettings) {
    try {
      update({ error: null });
      update({ pricing: await api.setPricingSettings(pricing) });
      return true;
    } catch (cause) {
      update({ error: errorMessage(cause) });
      return false;
    }
  },
  selectTheme(theme: ThemeId) {
    localStorage.setItem("cursor-byok.theme", theme);
    applyTheme(theme);
    update({ theme });
  },
};

export function useAppStore() {
  return useSyncExternalStore(appStore.subscribe, appStore.getSnapshot);
}
