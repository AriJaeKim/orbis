// Persistent shell state for commercial Fleet Watch desktop:
// - 3-mode experience system (new / vibe / pro -> New / Vibe Coder / Pro)
// - Guided first-run onboarding + Pro Step 2 operator envelope preview
// - Universal CollapsibleCard minimize/expand map
// - Dismissible GUIDE banner state
// All storage helpers are SSR/Node-safe and validate untrusted localStorage input.

export type ExperienceMode = "new" | "vibe" | "pro";

export const MODE_STORAGE_KEY = "fw_desktop_mode_v1";
export const ONBOARDING_STORAGE_KEY = "fw_desktop_onboarding_v1";
export const MINIMIZED_STORAGE_KEY = "fw_desktop_minimized_v1";
export const GUIDE_DISMISSED_STORAGE_KEY = "fw_desktop_guide_dismissed_v1";

export const EXPERIENCE_MODES: readonly ExperienceMode[] = ["new", "vibe", "pro"];

export const MODE_LABELS: Record<ExperienceMode, string> = {
  new: "New",
  vibe: "Vibe Coder",
  pro: "Pro",
};

export const MODE_META: Record<ExperienceMode, { label: string; badge: string; shortDesc: string; cardDesc: string }> = {
  new: {
    label: "New",
    badge: "Guided",
    shortDesc: "Calm, minimal · Guided defaults",
    cardDesc: "Calm, minimal view with guided defaults and advanced telemetry tucked away.",
  },
  vibe: {
    label: "Vibe Coder",
    badge: "Default",
    shortDesc: "Default · Clean quotas · Auto routing",
    cardDesc: "Clean Pro-style quota bars without pace math, with Auto model routing.",
  },
  pro: {
    label: "Pro",
    badge: "Pro",
    shortDesc: "Full telemetry, pace math, hooks & gates",
    cardDesc: "Full telemetry, pace/burn math, granular hooks, hardware gates, and Tailscale envs.",
  },
};

export type ProHookKey =
  | "preToolSafety"
  | "secretRedaction"
  | "quotaPacing"
  | "resourceMeter"
  | "autoCompact";

export interface ProHookDef {
  key: ProHookKey;
  label: string;
  description: string;
  involves: string;
}

export const PRO_HOOK_DEFS: readonly ProHookDef[] = [
  {
    key: "preToolSafety",
    label: "Pre-Tool Safety Guard",
    description: "Blocks destructive shell ops and path escapes before execution.",
    involves: "git push --force, rm -rf, gh pr merge, chmod/chown, destructive shell ops",
  },
  {
    key: "secretRedaction",
    label: "Secret & PII Redaction Hook",
    description: "Scrubs tokens, keys, and credentials from logs and handoffs.",
    involves: "env, cat .env, Authorization/Bearer tokens, API keys, SSH private keys",
  },
  {
    key: "quotaPacing",
    label: "Quota & Pacing Gate Hook",
    description: "Throttles parallel fan-out when approaching provider quota caps.",
    involves: "claude / codex / gemini dispatch, high-burn fan-out, provider failover",
  },
  {
    key: "resourceMeter",
    label: "Turn-Tail Resource Meter Hook",
    description: "Appends cache-safe RAM, token, latency, and cost telemetry.",
    involves: "every agent turn end — RAM %, token usage, latency & cost receipt",
  },
  {
    key: "autoCompact",
    label: "Context / Auto-Compact Guard",
    description: "Compacts long threads before context window saturation.",
    involves: "context > 85% compact trigger, thread truncation & handoff summary",
  },
];

export const RAM_GATE_PRESETS = [75, 85, 90, 95] as const;
export const CPU_GATE_PRESETS = [70, 80, 90, "off"] as const;
export const DISK_GATE_PRESETS = [10, 25, 50, 100, "auto"] as const;
export const PARALLEL_RUNS_PRESETS = [1, 2, 3, "auto"] as const;
export const OPEN_PR_CAP_PRESETS = [5, 10, 20, "unlimited"] as const;

export interface ProOperatorEnvelope {
  hooks: Record<ProHookKey, boolean>;
  ramGatePct: number;
  cpuGatePct: number | "off";
  diskFreeGb: number | "auto";
  maxParallelRuns: number | "auto";
  openPrQueueCap: number | "unlimited";
  tailscaleEnabled: boolean;
  tailscaleHosts: string;
  tailscalePhoneBridge: boolean;
}

export interface OnboardingState {
  completed: boolean;
  skipped: boolean;
  mode: ExperienceMode;
  proEnvelope: ProOperatorEnvelope;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export function getBrowserStorage(): StorageLike | null {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      return window.localStorage;
    }
  } catch {
    return null;
  }
  return null;
}

export function isExperienceMode(value: unknown): value is ExperienceMode {
  return value === "new" || value === "vibe" || value === "pro";
}

export function createDefaultProEnvelope(): ProOperatorEnvelope {
  return {
    hooks: {
      preToolSafety: true,
      secretRedaction: true,
      quotaPacing: true,
      resourceMeter: true,
      autoCompact: true,
    },
    ramGatePct: 90,
    cpuGatePct: 85,
    diskFreeGb: 25,
    maxParallelRuns: 2,
    openPrQueueCap: 10,
    tailscaleEnabled: false,
    tailscaleHosts: "",
    tailscalePhoneBridge: false,
  };
}

export function createDefaultOnboardingState(): OnboardingState {
  return {
    completed: false,
    skipped: false,
    mode: "vibe",
    proEnvelope: createDefaultProEnvelope(),
  };
}

export function clampInt(value: number, min: number, max: number, fallback: number): number {
  if (!Number.isFinite(value)) return fallback;
  return Math.min(max, Math.max(min, Math.round(value)));
}

function sanitizeProEnvelope(raw: unknown): ProOperatorEnvelope {
  const defaults = createDefaultProEnvelope();
  if (!raw || typeof raw !== "object") return defaults;
  const obj = raw as Record<string, unknown>;
  const rawHooks = obj.hooks && typeof obj.hooks === "object" ? (obj.hooks as Record<string, unknown>) : {};
  const hooks: Record<ProHookKey, boolean> = {
    preToolSafety: typeof rawHooks.preToolSafety === "boolean" ? rawHooks.preToolSafety : defaults.hooks.preToolSafety,
    secretRedaction: typeof rawHooks.secretRedaction === "boolean" ? rawHooks.secretRedaction : defaults.hooks.secretRedaction,
    quotaPacing: typeof rawHooks.quotaPacing === "boolean" ? rawHooks.quotaPacing : defaults.hooks.quotaPacing,
    resourceMeter: typeof rawHooks.resourceMeter === "boolean" ? rawHooks.resourceMeter : defaults.hooks.resourceMeter,
    autoCompact: typeof rawHooks.autoCompact === "boolean" ? rawHooks.autoCompact : defaults.hooks.autoCompact,
  };
  return {
    hooks,
    ramGatePct: typeof obj.ramGatePct === "number" ? clampInt(obj.ramGatePct, 50, 98, defaults.ramGatePct) : defaults.ramGatePct,
    cpuGatePct: obj.cpuGatePct === "off"
      ? "off"
      : typeof obj.cpuGatePct === "number"
        ? clampInt(obj.cpuGatePct, 50, 100, 85)
        : defaults.cpuGatePct,
    diskFreeGb: obj.diskFreeGb === "auto"
      ? "auto"
      : typeof obj.diskFreeGb === "number"
        ? clampInt(obj.diskFreeGb, 5, 500, 25)
        : defaults.diskFreeGb,
    maxParallelRuns: obj.maxParallelRuns === "auto"
      ? "auto"
      : typeof obj.maxParallelRuns === "number"
        ? clampInt(obj.maxParallelRuns, 1, 16, 2)
        : defaults.maxParallelRuns,
    openPrQueueCap: obj.openPrQueueCap === "unlimited"
      ? "unlimited"
      : typeof obj.openPrQueueCap === "number"
        ? clampInt(obj.openPrQueueCap, 1, 50, 10)
        : defaults.openPrQueueCap,
    tailscaleEnabled: typeof obj.tailscaleEnabled === "boolean" ? obj.tailscaleEnabled : defaults.tailscaleEnabled,
    tailscaleHosts: typeof obj.tailscaleHosts === "string" ? obj.tailscaleHosts.slice(0, 500) : defaults.tailscaleHosts,
    tailscalePhoneBridge: typeof obj.tailscalePhoneBridge === "boolean" ? obj.tailscalePhoneBridge : defaults.tailscalePhoneBridge,
  };
}

export function loadMode(storage: StorageLike | null = getBrowserStorage()): ExperienceMode {
  if (!storage) return "vibe";
  try {
    const raw = storage.getItem(MODE_STORAGE_KEY);
    return isExperienceMode(raw) ? raw : "vibe";
  } catch {
    return "vibe";
  }
}

export function saveMode(mode: ExperienceMode, storage: StorageLike | null = getBrowserStorage()): void {
  if (!storage) return;
  try {
    storage.setItem(MODE_STORAGE_KEY, mode);
  } catch {
    // Ignore storage quota/security errors.
  }
}

export function loadOnboardingState(storage: StorageLike | null = getBrowserStorage()): OnboardingState {
  const defaults = createDefaultOnboardingState();
  if (!storage) return defaults;
  try {
    const raw = storage.getItem(ONBOARDING_STORAGE_KEY);
    if (!raw) return defaults;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return defaults;
    const obj = parsed as Record<string, unknown>;
    return {
      completed: obj.completed === true,
      skipped: obj.skipped === true,
      mode: isExperienceMode(obj.mode) ? obj.mode : defaults.mode,
      proEnvelope: sanitizeProEnvelope(obj.proEnvelope),
    };
  } catch {
    return defaults;
  }
}

export function saveOnboardingState(state: OnboardingState, storage: StorageLike | null = getBrowserStorage()): void {
  if (!storage) return;
  try {
    storage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify(state));
  } catch {
    // Ignore storage quota/security errors.
  }
}

export function shouldShowOnboarding(state: OnboardingState, storageAvailable: boolean): boolean {
  return storageAvailable && !state.completed;
}

export function loadMinimizedMap(storage: StorageLike | null = getBrowserStorage()): Record<string, boolean> {
  if (!storage) return {};
  try {
    const raw = storage.getItem(MINIMIZED_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, boolean> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === "boolean") out[k] = v;
    }
    return out;
  } catch {
    return {};
  }
}

export function saveMinimizedMap(map: Record<string, boolean>, storage: StorageLike | null = getBrowserStorage()): void {
  if (!storage) return;
  try {
    storage.setItem(MINIMIZED_STORAGE_KEY, JSON.stringify(map));
  } catch {
    // Ignore storage quota/security errors.
  }
}

export function toggleMinimizedId(map: Record<string, boolean>, id: string): Record<string, boolean> {
  return { ...map, [id]: !map[id] };
}

export function loadGuideDismissed(storage: StorageLike | null = getBrowserStorage()): boolean {
  if (!storage) return false;
  try {
    return storage.getItem(GUIDE_DISMISSED_STORAGE_KEY) === "true";
  } catch {
    return false;
  }
}

export function saveGuideDismissed(dismissed: boolean, storage: StorageLike | null = getBrowserStorage()): void {
  if (!storage) return;
  try {
    storage.setItem(GUIDE_DISMISSED_STORAGE_KEY, dismissed ? "true" : "false");
  } catch {
    // Ignore storage quota/security errors.
  }
}

export function countActiveHooks(hooks: Record<ProHookKey, boolean>): number {
  return PRO_HOOK_DEFS.filter((h) => hooks[h.key]).length;
}
