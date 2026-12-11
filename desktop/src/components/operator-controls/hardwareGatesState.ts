import { clampInt, readStoredJson, writeStoredJson, type StorageLike } from "./storage";

export const HARDWARE_GATES_STORAGE_KEY = "fw_desktop_hardware_gates_cfg_v1";

export const RAM_GATE_MIN = 50;
export const RAM_GATE_MAX = 98;
export const RAM_GATE_PRESETS = [75, 85, 90, 95] as const;

export const CPU_GATE_MIN = 50;
export const CPU_GATE_MAX = 100;
export const CPU_GATE_PRESETS = [70, 80, 90, "off"] as const;

export const STORAGE_GATE_MIN_GB = 5;
export const STORAGE_GATE_MAX_GB = 500;
export const STORAGE_GATE_PRESETS = [10, 25, 50, 100, "auto"] as const;

export const PARALLEL_RUNS_MIN = 1;
export const PARALLEL_RUNS_MAX = 16;
export const PARALLEL_RUNS_PRESETS = [1, 2, 3, "auto"] as const;

export const PR_QUEUE_CAP_MIN = 1;
export const PR_QUEUE_CAP_MAX = 50;
export const PR_QUEUE_CAP_PRESETS = [5, 10, 20, "unlimited"] as const;

export const PARALLEL_RUNS_SUBTITLE =
  "Limits how many heavy local regression test suites and builds run at once so your computer stays responsive.";

export type CoreConnectionMode = "bundled" | "custom";

export interface TailscaleHost {
  hostname: string;
  label: string;
  online: boolean;
}

const LEGACY_BUNDLED_TAILSCALE_HOSTS: readonly TailscaleHost[] = [
  { hostname: "workstation-win.tail9a21.ts.net", label: "Primary Windows Host", online: true },
  { hostname: "mac-studio-build.tail9a21.ts.net", label: "macOS Build Node", online: true },
  { hostname: "linux-ci-runner.tail9a21.ts.net", label: "Linux Gate Runner", online: false },
];

export interface HardwareGatesConfig {
  ramGatePct: number;
  cpuGateMode: "limit" | "off";
  cpuGatePct: number;
  storageGateMode: "limit" | "auto";
  storageGateFreeGb: number;
  parallelRunsMode: "limit" | "auto";
  parallelRunsMax: number;
  prQueueCapMode: "limit" | "unlimited";
  prQueueCapMax: number;
  coreMode: CoreConnectionMode;
  customCoreEndpoint: string;
  tailscaleEnabled: boolean;
  tailscaleHosts: TailscaleHost[];
}

export const DEFAULT_HARDWARE_GATES_CONFIG: HardwareGatesConfig = {
  ramGatePct: 90,
  cpuGateMode: "limit",
  cpuGatePct: 80,
  storageGateMode: "limit",
  storageGateFreeGb: 25,
  parallelRunsMode: "limit",
  parallelRunsMax: 2,
  prQueueCapMode: "limit",
  prQueueCapMax: 10,
  coreMode: "bundled",
  customCoreEndpoint: "",
  tailscaleEnabled: false,
  tailscaleHosts: [],
};

const MAGIC_DNS_RE = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/i;

export function isValidMagicDnsHost(hostname: string): boolean {
  const trimmed = hostname.trim();
  if (trimmed.length < 4 || trimmed.length > 253) return false;
  return MAGIC_DNS_RE.test(trimmed);
}

function normalizeHosts(raw: unknown): TailscaleHost[] {
  if (!Array.isArray(raw)) return [];
  const cleaned: TailscaleHost[] = [];
  const seen = new Set<string>();
  for (const entry of raw) {
    if (!entry || typeof entry !== "object") continue;
    const rec = entry as Partial<TailscaleHost>;
    if (typeof rec.hostname !== "string" || !isValidMagicDnsHost(rec.hostname)) continue;
    const key = rec.hostname.trim().toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    cleaned.push({
      hostname: key,
      label: typeof rec.label === "string" && rec.label.trim() ? rec.label.trim() : key,
      online: typeof rec.online === "boolean" ? rec.online : true,
    });
  }
  return cleaned;
}

export function normalizeHardwareGatesConfig(raw?: Partial<HardwareGatesConfig> | null): HardwareGatesConfig {
  if (!raw) {
    return {
      ...DEFAULT_HARDWARE_GATES_CONFIG,
      tailscaleHosts: [],
    };
  }
  return {
    ramGatePct: clampInt(raw.ramGatePct, RAM_GATE_MIN, RAM_GATE_MAX, DEFAULT_HARDWARE_GATES_CONFIG.ramGatePct),
    cpuGateMode: raw.cpuGateMode === "off" ? "off" : "limit",
    cpuGatePct: clampInt(raw.cpuGatePct, CPU_GATE_MIN, CPU_GATE_MAX, DEFAULT_HARDWARE_GATES_CONFIG.cpuGatePct),
    storageGateMode: raw.storageGateMode === "auto" ? "auto" : "limit",
    storageGateFreeGb: clampInt(
      raw.storageGateFreeGb,
      STORAGE_GATE_MIN_GB,
      STORAGE_GATE_MAX_GB,
      DEFAULT_HARDWARE_GATES_CONFIG.storageGateFreeGb,
    ),
    parallelRunsMode: raw.parallelRunsMode === "auto" ? "auto" : "limit",
    parallelRunsMax: clampInt(
      raw.parallelRunsMax,
      PARALLEL_RUNS_MIN,
      PARALLEL_RUNS_MAX,
      DEFAULT_HARDWARE_GATES_CONFIG.parallelRunsMax,
    ),
    prQueueCapMode: raw.prQueueCapMode === "unlimited" ? "unlimited" : "limit",
    prQueueCapMax: clampInt(
      raw.prQueueCapMax,
      PR_QUEUE_CAP_MIN,
      PR_QUEUE_CAP_MAX,
      DEFAULT_HARDWARE_GATES_CONFIG.prQueueCapMax,
    ),
    coreMode: raw.coreMode === "custom" ? "custom" : "bundled",
    customCoreEndpoint: typeof raw.customCoreEndpoint === "string" ? raw.customCoreEndpoint.trim().slice(0, 240) : "",
    tailscaleEnabled: typeof raw.tailscaleEnabled === "boolean" ? raw.tailscaleEnabled : false,
    tailscaleHosts: normalizeHosts(raw.tailscaleHosts),
  };
}

export function loadHardwareGatesConfig(storage?: StorageLike | null): HardwareGatesConfig {
  const stored = readStoredJson<HardwareGatesConfig & { schemaVersion: number }>(HARDWARE_GATES_STORAGE_KEY, storage);
  if (stored?.schemaVersion === undefined && Array.isArray(stored?.tailscaleHosts)) {
    // Match before normalization can change fields or deduplicate by hostname.
    stored.tailscaleHosts = stored.tailscaleHosts.filter((host) => !LEGACY_BUNDLED_TAILSCALE_HOSTS.some(
      (sample) => host?.hostname === sample.hostname && host.label === sample.label && host.online === sample.online,
    ));
  }
  return normalizeHardwareGatesConfig(stored);
}

export function saveHardwareGatesConfig(config: HardwareGatesConfig, storage?: StorageLike | null): boolean {
  return writeStoredJson(HARDWARE_GATES_STORAGE_KEY, { ...normalizeHardwareGatesConfig(config), schemaVersion: 2 }, storage);
}

export type HardwareGatesAction =
  | { type: "set_ram_gate"; pct: number | string }
  | { type: "set_cpu_gate_off" }
  | { type: "set_cpu_gate"; pct: number | string }
  | { type: "set_storage_gate_auto" }
  | { type: "set_storage_gate"; gb: number | string }
  | { type: "set_parallel_runs_auto" }
  | { type: "set_parallel_runs"; count: number | string }
  | { type: "set_pr_queue_cap_unlimited" }
  | { type: "set_pr_queue_cap"; count: number | string }
  | { type: "set_core_mode"; mode: CoreConnectionMode }
  | { type: "set_custom_core_endpoint"; endpoint: string }
  | { type: "toggle_tailscale"; enabled?: boolean }
  | { type: "add_tailscale_host"; hostname: string; label?: string }
  | { type: "remove_tailscale_host"; hostname: string }
  | { type: "reset" };

export function reduceHardwareGatesConfig(
  state: HardwareGatesConfig,
  action: HardwareGatesAction,
): HardwareGatesConfig {
  switch (action.type) {
    case "set_ram_gate":
      return {
        ...state,
        ramGatePct: clampInt(action.pct, RAM_GATE_MIN, RAM_GATE_MAX, state.ramGatePct),
      };
    case "set_cpu_gate_off":
      return { ...state, cpuGateMode: "off" };
    case "set_cpu_gate":
      return {
        ...state,
        cpuGateMode: "limit",
        cpuGatePct: clampInt(action.pct, CPU_GATE_MIN, CPU_GATE_MAX, state.cpuGatePct),
      };
    case "set_storage_gate_auto":
      return { ...state, storageGateMode: "auto" };
    case "set_storage_gate":
      return {
        ...state,
        storageGateMode: "limit",
        storageGateFreeGb: clampInt(action.gb, STORAGE_GATE_MIN_GB, STORAGE_GATE_MAX_GB, state.storageGateFreeGb),
      };
    case "set_parallel_runs_auto":
      return { ...state, parallelRunsMode: "auto" };
    case "set_parallel_runs":
      return {
        ...state,
        parallelRunsMode: "limit",
        parallelRunsMax: clampInt(action.count, PARALLEL_RUNS_MIN, PARALLEL_RUNS_MAX, state.parallelRunsMax),
      };
    case "set_pr_queue_cap_unlimited":
      return { ...state, prQueueCapMode: "unlimited" };
    case "set_pr_queue_cap":
      return {
        ...state,
        prQueueCapMode: "limit",
        prQueueCapMax: clampInt(action.count, PR_QUEUE_CAP_MIN, PR_QUEUE_CAP_MAX, state.prQueueCapMax),
      };
    case "set_core_mode":
      return { ...state, coreMode: action.mode };
    case "set_custom_core_endpoint":
      return { ...state, customCoreEndpoint: action.endpoint.trim().slice(0, 240) };
    case "toggle_tailscale":
      return { ...state, tailscaleEnabled: action.enabled ?? !state.tailscaleEnabled };
    case "add_tailscale_host": {
      const normalized = action.hostname.trim().toLowerCase();
      if (!isValidMagicDnsHost(normalized)) return state;
      if (state.tailscaleHosts.some((h) => h.hostname === normalized)) return state;
      const label = action.label?.trim() || normalized;
      return {
        ...state,
        tailscaleHosts: [...state.tailscaleHosts, { hostname: normalized, label, online: true }],
      };
    }
    case "remove_tailscale_host": {
      const target = action.hostname.trim().toLowerCase();
      return {
        ...state,
        tailscaleHosts: state.tailscaleHosts.filter((h) => h.hostname !== target),
      };
    }
    case "reset":
      return normalizeHardwareGatesConfig();
  }
}
