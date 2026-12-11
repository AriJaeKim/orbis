import { clampInt, readStoredJson, writeStoredJson, type StorageLike } from "./storage";

export const CONTEXT_CFG_STORAGE_KEY = "fw_desktop_context_cfg_v1";

export const AUTO_COMPACT_MIN = 50;
export const AUTO_COMPACT_MAX = 95;
export const AUTO_COMPACT_PRESETS = [70, 80, 85, 90] as const;

export const CONTEXT_WINDOW_MIN_K = 8;
export const CONTEXT_WINDOW_MAX_K = 2000;

export type AutoClearPolicy =
  | "after_task_handoff"
  | "at_95_full"
  | "after_30m_idle"
  | "manual_only";

export interface AutoClearPolicyOption {
  id: AutoClearPolicy;
  label: string;
  description: string;
}

export const AUTO_CLEAR_POLICIES: readonly AutoClearPolicyOption[] = [
  {
    id: "after_task_handoff",
    label: "After Task Handoff",
    description: "Clears working context once the handoff summary is written.",
  },
  {
    id: "at_95_full",
    label: "At 95% Full",
    description: "Emergency clear at 95% capacity after saving handoff state.",
  },
  {
    id: "after_30m_idle",
    label: "After 30m Idle",
    description: "Clears inactive sessions after 30 minutes of idle time.",
  },
  {
    id: "manual_only",
    label: "Manual Only",
    description: "Only clears context when explicitly triggered by the operator.",
  },
] as const;

export type ContextWindowPresetId = "auto" | "32" | "64" | "128" | "200" | "500" | "1000";

export interface ContextWindowPreset {
  id: ContextWindowPresetId;
  label: string;
  tokensK: number | null;
}

export const CONTEXT_WINDOW_PRESETS: readonly ContextWindowPreset[] = [
  { id: "auto", label: "Auto (Model Max)", tokensK: null },
  { id: "32", label: "32K", tokensK: 32 },
  { id: "64", label: "64K", tokensK: 64 },
  { id: "128", label: "128K", tokensK: 128 },
  { id: "200", label: "200K", tokensK: 200 },
  { id: "500", label: "500K", tokensK: 500 },
  { id: "1000", label: "1M", tokensK: 1000 },
] as const;

export interface ContextWindowConfig {
  autoCompactEnabled: boolean;
  autoCompactThresholdPct: number;
  autoClearEnabled: boolean;
  autoClearPolicy: AutoClearPolicy;
  contextWindowMode: "auto" | "custom";
  contextWindowK: number;
}

export const DEFAULT_CONTEXT_WINDOW_CONFIG: ContextWindowConfig = {
  autoCompactEnabled: true,
  autoCompactThresholdPct: 80,
  autoClearEnabled: true,
  autoClearPolicy: "after_task_handoff",
  contextWindowMode: "auto",
  contextWindowK: 200,
};

export interface ContextImpactEstimate {
  tone: "ok" | "info" | "warn";
  cacheHitLabel: string;
  latencyLabel: string;
  summary: string;
}

const VALID_POLICIES = new Set<string>(AUTO_CLEAR_POLICIES.map((p) => p.id));

export function normalizeContextWindowConfig(raw?: Partial<ContextWindowConfig> | null): ContextWindowConfig {
  if (!raw) return { ...DEFAULT_CONTEXT_WINDOW_CONFIG };
  const autoClearPolicy: AutoClearPolicy =
    typeof raw.autoClearPolicy === "string" && VALID_POLICIES.has(raw.autoClearPolicy)
      ? (raw.autoClearPolicy as AutoClearPolicy)
      : DEFAULT_CONTEXT_WINDOW_CONFIG.autoClearPolicy;

  const contextWindowMode: "auto" | "custom" =
    raw.contextWindowMode === "custom" ? "custom" : "auto";

  return {
    autoCompactEnabled:
      typeof raw.autoCompactEnabled === "boolean"
        ? raw.autoCompactEnabled
        : DEFAULT_CONTEXT_WINDOW_CONFIG.autoCompactEnabled,
    autoCompactThresholdPct: clampInt(
      raw.autoCompactThresholdPct,
      AUTO_COMPACT_MIN,
      AUTO_COMPACT_MAX,
      DEFAULT_CONTEXT_WINDOW_CONFIG.autoCompactThresholdPct,
    ),
    autoClearEnabled:
      typeof raw.autoClearEnabled === "boolean"
        ? raw.autoClearEnabled
        : DEFAULT_CONTEXT_WINDOW_CONFIG.autoClearEnabled,
    autoClearPolicy,
    contextWindowMode,
    contextWindowK: clampInt(
      raw.contextWindowK,
      CONTEXT_WINDOW_MIN_K,
      CONTEXT_WINDOW_MAX_K,
      DEFAULT_CONTEXT_WINDOW_CONFIG.contextWindowK,
    ),
  };
}

export function loadContextWindowConfig(storage?: StorageLike | null): ContextWindowConfig {
  return normalizeContextWindowConfig(readStoredJson<ContextWindowConfig>(CONTEXT_CFG_STORAGE_KEY, storage));
}

export function saveContextWindowConfig(config: ContextWindowConfig, storage?: StorageLike | null): boolean {
  return writeStoredJson(CONTEXT_CFG_STORAGE_KEY, normalizeContextWindowConfig(config), storage);
}

export type ContextWindowAction =
  | { type: "toggle_auto_compact"; enabled?: boolean }
  | { type: "set_auto_compact_threshold"; pct: number | string }
  | { type: "toggle_auto_clear"; enabled?: boolean }
  | { type: "set_auto_clear_policy"; policy: AutoClearPolicy }
  | { type: "select_window_preset"; presetId: ContextWindowPresetId }
  | { type: "set_window_custom_k"; tokensK: number | string }
  | { type: "reset" };

export function reduceContextWindowConfig(
  state: ContextWindowConfig,
  action: ContextWindowAction,
): ContextWindowConfig {
  switch (action.type) {
    case "toggle_auto_compact":
      return {
        ...state,
        autoCompactEnabled: action.enabled ?? !state.autoCompactEnabled,
      };
    case "set_auto_compact_threshold":
      return {
        ...state,
        autoCompactThresholdPct: clampInt(
          action.pct,
          AUTO_COMPACT_MIN,
          AUTO_COMPACT_MAX,
          state.autoCompactThresholdPct,
        ),
      };
    case "toggle_auto_clear":
      return {
        ...state,
        autoClearEnabled: action.enabled ?? !state.autoClearEnabled,
      };
    case "set_auto_clear_policy":
      return VALID_POLICIES.has(action.policy)
        ? { ...state, autoClearPolicy: action.policy }
        : state;
    case "select_window_preset": {
      if (action.presetId === "auto") {
        return { ...state, contextWindowMode: "auto" };
      }
      const preset = CONTEXT_WINDOW_PRESETS.find((p) => p.id === action.presetId);
      if (!preset || preset.tokensK === null) return state;
      return {
        ...state,
        contextWindowMode: "custom",
        contextWindowK: clampInt(preset.tokensK, CONTEXT_WINDOW_MIN_K, CONTEXT_WINDOW_MAX_K, state.contextWindowK),
      };
    }
    case "set_window_custom_k":
      return {
        ...state,
        contextWindowMode: "custom",
        contextWindowK: clampInt(action.tokensK, CONTEXT_WINDOW_MIN_K, CONTEXT_WINDOW_MAX_K, state.contextWindowK),
      };
    case "reset":
      return { ...DEFAULT_CONTEXT_WINDOW_CONFIG };
  }
}

export function computeContextImpact(config: ContextWindowConfig): ContextImpactEstimate {
  if (config.contextWindowMode === "auto") {
    return {
      tone: "info",
      cacheHitLabel: "Adaptive cache-hit",
      latencyLabel: "Model-native latency",
      summary: "Adaptive cache-hit · Model-native latency",
    };
  }
  const k = config.contextWindowK;
  if (k <= 64) {
    return {
      tone: "ok",
      cacheHitLabel: "Est. ~90% cache-hit",
      latencyLabel: "Lowest TTFT latency",
      summary: "Est. ~90% cache-hit · Lowest TTFT latency",
    };
  }
  if (k <= 200) {
    return {
      tone: "ok",
      cacheHitLabel: "Est. ~82% cache-hit",
      latencyLabel: "Balanced latency",
      summary: "Est. ~82% cache-hit · Balanced latency",
    };
  }
  if (k <= 500) {
    return {
      tone: "info",
      cacheHitLabel: "Est. ~70% cache-hit",
      latencyLabel: "Moderate latency",
      summary: "Est. ~70% cache-hit · Moderate latency",
    };
  }
  return {
    tone: "warn",
    cacheHitLabel: "Est. ~55% cache-hit",
    latencyLabel: "Higher latency & memory",
    summary: "Est. ~55% cache-hit · Higher latency & memory",
  };
}

export function formatWindowTokens(tokensK: number): string {
  if (tokensK === 1000) return "1M";
  if (tokensK === 2000) return "2M";
  return `${tokensK}K`;
}
