import { modelEffort } from "../../carbon";
// Pure state model, validation, secret guards, and fail-closed status normalization
// for Fleet Watch Desktop's Provider Connect & Setup panel (Quick Connect + Advanced Granularity).

import { MAX_PARALLEL_STREAMS } from "../provider-pacing/providerPacingModel";
import { looksLikeLocalPath, looksLikeRawSecret } from "../../providerConfig";
import { ENV_NAME } from "../../registry";
import {
  cleanToken,
  normalizeTimedStatus,
  type ProviderConnectOptions,
  type ProviderObservation,
  type ProviderPlatform,
} from "../onboarding/providerConnectModel";

export const PROVIDER_CONNECT_STORAGE_KEY = "fw_desktop_provider_connect_v1";
export const PROVIDER_CONNECT_SCHEMA_VERSION = 1;

export const PROVIDER_CONNECT_TABS = ["quick", "advanced"] as const;
export type ProviderConnectTab = (typeof PROVIDER_CONNECT_TABS)[number];

export const CONNECT_PROVIDER_IDS = [
  "claude",
  "codex",
  "codex_api",
  "gemini",
  "bonsai",
  "ollama",
  "custom_byok",
] as const;
export type ConnectProviderId = (typeof CONNECT_PROVIDER_IDS)[number];

export type ConnectProviderStatus = "connected" | "needs_sign_in" | "offline" | "unknown";
export type ConnectAuthMethod = "cli_oauth" | "api_key_env";
export type ReasoningEffort = "low" | "medium" | "high" | "xhigh";
export type PacingOverride = "auto" | "burn" | "hold";

export const CONNECT_AUTH_METHODS: readonly ConnectAuthMethod[] = ["cli_oauth", "api_key_env"];
export const REASONING_EFFORTS: readonly ReasoningEffort[] = ["low", "medium", "high", "xhigh"];
export const PACING_OVERRIDES: readonly PacingOverride[] = ["auto", "burn", "hold"];

export const MIN_PARALLEL_STREAMS = 1;
export { MAX_PARALLEL_STREAMS };

export const CONNECT_STATUS_LABELS: Readonly<Record<ConnectProviderStatus, string>> = {
  connected: "Connected",
  needs_sign_in: "Sign-in required",
  offline: "Offline",
  unknown: "Unknown",
};

export const CONNECT_AUTH_METHOD_LABELS: Readonly<Record<ConnectAuthMethod, string>> = {
  cli_oauth: "CLI OAuth",
  api_key_env: "API Key Env Var",
};

export const REASONING_EFFORT_LABELS: Readonly<Record<ReasoningEffort, string>> = {
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "XHigh",
};

export const PACING_OVERRIDE_LABELS: Readonly<Record<PacingOverride, string>> = {
  auto: "Auto",
  burn: "Burn",
  hold: "Hold",
};

export interface ConnectProviderObservation extends ProviderObservation {
  status?: unknown;
  checkedAt?: unknown;
}

export type ConnectProviderObservations = Partial<Record<ConnectProviderId, ConnectProviderObservation>>;

export interface ProviderMetadata {
  id: ConnectProviderId;
  name: string;
  badge?: string;
  subtitle: string;
  kind: "cli" | "local" | "byok";
  optIn: boolean;
  defaultEnabled: boolean;
  signInCommand: string | null;
  copyActionLabel: string | null;
  defaultAuthMethod: ConnectAuthMethod;
  envVarPlaceholder: string;
  defaultBaseUrl: string;
  baseUrlPlaceholder: string;
  defaultModel: string;
  modelSuggestions: readonly string[];
  defaultReasoningEffort: ReasoningEffort;
  defaultMaxParallelStreams: number;
  defaultPacingOverride: PacingOverride;
}

export const CONNECT_PROVIDER_CATALOG: Readonly<Record<ConnectProviderId, ProviderMetadata>> = {
  claude: {
    id: "claude",
    name: "Claude Code",
    subtitle: "Anthropic CLI OAuth or env-var API key",
    kind: "cli",
    optIn: false,
    defaultEnabled: true,
    signInCommand: "claude",
    copyActionLabel: "Copy Sign-In Command",
    defaultAuthMethod: "cli_oauth",
    envVarPlaceholder: "ANTHROPIC_API_KEY",
    defaultBaseUrl: "",
    baseUrlPlaceholder: "Provider default endpoint (leave blank)",
    defaultModel: "claude-sonnet-4-6",
    modelSuggestions: [
      "claude-sonnet-5-6",
      "claude-opus-5-6",
      "claude-sonnet-5-5",
      "claude-opus-5-5",
      "claude-sonnet-4-6",
      "claude-opus-4-6",
      "claude-haiku-4-5",
    ],
    defaultReasoningEffort: "medium",
    defaultMaxParallelStreams: 4,
    defaultPacingOverride: "auto",
  },
  codex: {
    id: "codex",
    name: "Codex",
    subtitle: "OpenAI Codex CLI subscription",
    kind: "cli",
    optIn: false,
    defaultEnabled: true,
    signInCommand: "codex login",
    copyActionLabel: "Copy Sign-In Command",
    defaultAuthMethod: "cli_oauth",
    envVarPlaceholder: "OPENAI_API_KEY",
    defaultBaseUrl: "",
    baseUrlPlaceholder: "Provider default endpoint (leave blank)",
    defaultModel: "gpt-5.3-codex",
    modelSuggestions: ["gpt-5.3-codex", "gpt-5.2-codex", "gpt-5-mini"],
    defaultReasoningEffort: "high",
    defaultMaxParallelStreams: 4,
    defaultPacingOverride: "auto",
  },
  codex_api: {
    id: "codex_api",
    name: "Codex API Key",
    subtitle: "Separate API billing through the Codex CLI",
    kind: "cli",
    optIn: true,
    defaultEnabled: false,
    signInCommand: null,
    copyActionLabel: null,
    defaultAuthMethod: "api_key_env",
    envVarPlaceholder: "CODEX_API_KEY",
    defaultBaseUrl: "",
    baseUrlPlaceholder: "Provider default endpoint (leave blank)",
    defaultModel: "gpt-5.3-codex",
    modelSuggestions: ["gpt-5.3-codex", "gpt-5.2-codex", "gpt-5-mini"],
    defaultReasoningEffort: "high",
    defaultMaxParallelStreams: 4,
    defaultPacingOverride: "auto",
  },
  gemini: {
    id: "gemini",
    name: "Gemini",
    badge: "Opt-in",
    subtitle: "Opt-in Antigravity / Gemini CLI or env-var API key",
    kind: "cli",
    optIn: true,
    defaultEnabled: false,
    signInCommand: 'agy -p "/usage"',
    copyActionLabel: "Copy Sign-In Command",
    defaultAuthMethod: "cli_oauth",
    envVarPlaceholder: "GEMINI_API_KEY",
    defaultBaseUrl: "",
    baseUrlPlaceholder: "Provider default endpoint (leave blank)",
    defaultModel: "gemini-2.5-pro",
    modelSuggestions: ["gemini-2.5-pro", "gemini-2.5-flash"],
    defaultReasoningEffort: "medium",
    defaultMaxParallelStreams: 2,
    defaultPacingOverride: "auto",
  },
  bonsai: {
    id: "bonsai",
    name: "Local Bonsai",
    badge: ":8089",
    subtitle: "Local llama-server OpenAI-compatible endpoint on :8089",
    kind: "local",
    optIn: false,
    defaultEnabled: true,
    signInCommand: "llama-server --port 8089",
    copyActionLabel: "Copy Sign-In Command",
    defaultAuthMethod: "api_key_env",
    envVarPlaceholder: "BONSAI_API_KEY (optional)",
    defaultBaseUrl: "http://127.0.0.1:8089/v1",
    baseUrlPlaceholder: "http://127.0.0.1:8089/v1",
    defaultModel: "bonsai-2.5-27b",
    modelSuggestions: ["bonsai-2.5-27b", "local-default"],
    defaultReasoningEffort: "medium",
    defaultMaxParallelStreams: 2,
    defaultPacingOverride: "auto",
  },
  ollama: {
    id: "ollama",
    name: "Ollama",
    badge: ":11434",
    subtitle: "Local Ollama OpenAI-compatible server on :11434",
    kind: "local",
    optIn: false,
    defaultEnabled: true,
    signInCommand: "ollama serve",
    copyActionLabel: "Copy Sign-In Command",
    defaultAuthMethod: "api_key_env",
    envVarPlaceholder: "OLLAMA_API_KEY (optional)",
    defaultBaseUrl: "http://127.0.0.1:11434/v1",
    baseUrlPlaceholder: "http://127.0.0.1:11434/v1",
    defaultModel: "qwen2.5-coder:7b",
    modelSuggestions: ["qwen2.5-coder:7b", "llama3.3:70b", "deepseek-r1:14b"],
    defaultReasoningEffort: "medium",
    defaultMaxParallelStreams: 2,
    defaultPacingOverride: "auto",
  },
  custom_byok: {
    id: "custom_byok",
    name: "Custom BYOK",
    badge: "Env Var Only",
    subtitle: "Custom HTTPS gateway or loopback endpoint with env-var key reference",
    kind: "byok",
    optIn: false,
    defaultEnabled: false,
    signInCommand: null,
    copyActionLabel: null,
    defaultAuthMethod: "api_key_env",
    envVarPlaceholder: "CUSTOM_PROVIDER_API_KEY",
    defaultBaseUrl: "",
    baseUrlPlaceholder: "Custom HTTPS endpoint",
    defaultModel: "",
    modelSuggestions: [],
    defaultReasoningEffort: "medium",
    defaultMaxParallelStreams: 4,
    defaultPacingOverride: "auto",
  },
};

export interface ProviderGranularityConfig {
  id: ConnectProviderId;
  enabled: boolean;
  authMethod: ConnectAuthMethod;
  apiKeyEnv: string;
  baseUrl: string;
  defaultModel: string;
  reasoningEffort: ReasoningEffort;
  maxParallelStreams: number;
  pacingOverride: PacingOverride;
}

export type ProviderConfigMap = Record<ConnectProviderId, ProviderGranularityConfig>;

export type GranularityField = "apiKeyEnv" | "baseUrl" | "defaultModel";

export interface ProviderFieldError {
  field: GranularityField | "maxParallelStreams";
  code:
    | "raw_secret_rejected"
    | "invalid_env_var_name"
    | "missing_env_var_name"
    | "invalid_base_url"
    | "missing_base_url"
    | "local_path_rejected"
    | "invalid_model";
  message: string;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

const TERMINALS: Record<ProviderPlatform, string> = {
  windows: "PowerShell",
  macos: "Terminal",
  linux: "your terminal",
};

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]"]);
const UNSPECIFIED_HOSTS = new Set(["0.0.0.0", "[::]"]);
const MAX_URL_CHARS = 512;
const MAX_MODEL_CHARS = 128;

const EXTRA_SECRET_ENV_PATTERNS: readonly RegExp[] = [
  /^(?:sk|rk|pk|ak)-/i,
  /\bbearer\b/i,
  /^\s*basic\s+\S/i,
  /\bauthorization\b/i,
  /^[0-9a-f]{32,}$/i,
];

function hasControlChars(value: string): boolean {
  for (const ch of value) {
    const code = ch.charCodeAt(0);
    if (code < 32 || code === 127) return true;
  }
  return false;
}

/**
 * Returns true if the input resembles a raw API key, Bearer token, or credential assignment.
 * Used as a fail-closed guard so raw secrets never enter component state or storage.
 */
export function isSecretLikeEnvInput(value: string): boolean {
  if (!value) return false;
  if (looksLikeRawSecret(value, true)) return true;
  const trimmed = value.trim();
  return EXTRA_SECRET_ENV_PATTERNS.some((pattern) => pattern.test(trimmed));
}

export function isSecretLikeTextInput(value: string): boolean {
  if (!value) return false;
  if (looksLikeRawSecret(value, false)) return true;
  return /\bbearer\s+\S/i.test(value);
}

export function clampParallelStreams(value: unknown, fallback: number): number {
  const numeric = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(numeric)) return fallback;
  return Math.min(MAX_PARALLEL_STREAMS, Math.max(MIN_PARALLEL_STREAMS, Math.round(numeric)));
}

export function createDefaultProviderConfig(id: ConnectProviderId): ProviderGranularityConfig {
  const meta = CONNECT_PROVIDER_CATALOG[id];
  return {
    id,
    enabled: meta.defaultEnabled,
    authMethod: meta.defaultAuthMethod,
    apiKeyEnv: id === "codex_api" ? meta.envVarPlaceholder : "",
    baseUrl: meta.defaultBaseUrl,
    defaultModel: meta.defaultModel,
    reasoningEffort: meta.defaultReasoningEffort,
    maxParallelStreams: meta.defaultMaxParallelStreams,
    pacingOverride: meta.defaultPacingOverride,
  };
}

export function createDefaultProviderConfigs(
  overrides?: Partial<Record<ConnectProviderId, Partial<ProviderGranularityConfig>>>,
): ProviderConfigMap {
  const result = {} as ProviderConfigMap;
  for (const id of CONNECT_PROVIDER_IDS) {
    const base = createDefaultProviderConfig(id);
    const patch = overrides?.[id];
    result[id] = patch ? sanitizeProviderConfig(id, { ...base, ...patch }) : base;
  }
  return result;
}

function isLoopbackBaseUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl.trim());
    return LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase());
  } catch {
    return false;
  }
}

const ENV_DRAFT_NAME = /^[A-Z][A-Z0-9_]{0,127}$/;

/** True if the URL embeds credentials (`user:pass@host`), including unparsable drafts. */
export function urlHasCredentials(rawUrl: string): boolean {
  const trimmed = rawUrl.trim();
  if (/^[a-z][a-z0-9+.-]*:\/\/[^/?#]*@/i.test(trimmed)) return true;
  try {
    const parsed = new URL(trimmed);
    return parsed.username !== "" || parsed.password !== "";
  } catch {
    return false;
  }
}

/** Env var field is persistable only when empty or shaped like an env var name (never a raw key). */
function isSafeEnvDraft(value: string): boolean {
  const trimmed = value.trim();
  return trimmed === "" || (!isSecretLikeEnvInput(trimmed) && ENV_DRAFT_NAME.test(trimmed));
}

/** Returns a URL safe to persist, or "" (credentials, query/fragment, unspecified host, non-http(s), unparsable, plain http off loopback, or non-loopback for local providers). */
function persistableBaseUrl(id: ConnectProviderId, rawUrl: string): string {
  const trimmed = rawUrl.trim();
  if (trimmed === "") return "";
  if (isSecretLikeTextInput(trimmed) || looksLikeLocalPath(trimmed) || urlHasCredentials(trimmed)) return "";
  if (trimmed.length > MAX_URL_CHARS || hasControlChars(trimmed) || /\s|\\/.test(trimmed)) return "";
  if (trimmed.includes("?") || trimmed.includes("#")) return "";
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return "";
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return "";
  const host = parsed.hostname.toLowerCase();
  if (!host || UNSPECIFIED_HOSTS.has(host)) return "";
  if (parsed.protocol === "http:" && !LOOPBACK_HOSTS.has(host)) return "";
  if (CONNECT_PROVIDER_CATALOG[id].kind === "local" && !LOOPBACK_HOSTS.has(host)) return "";
  return trimmed;
}

export function sanitizeProviderConfig(
  id: ConnectProviderId,
  candidate: Partial<ProviderGranularityConfig>,
): ProviderGranularityConfig {
  const def = createDefaultProviderConfig(id);
  const authMethod = id !== "codex_api" && CONNECT_AUTH_METHODS.includes(candidate.authMethod as ConnectAuthMethod)
    ? (candidate.authMethod as ConnectAuthMethod)
    : def.authMethod;
  const rawEnv = typeof candidate.apiKeyEnv === "string" ? candidate.apiKeyEnv : def.apiKeyEnv;
  const safeEnv = isSafeEnvDraft(rawEnv) ? rawEnv.trim() : "";

  const rawUrl = typeof candidate.baseUrl === "string" ? candidate.baseUrl : def.baseUrl;
  const safeUrl = persistableBaseUrl(id, rawUrl);

  const rawModel = typeof candidate.defaultModel === "string" ? candidate.defaultModel : def.defaultModel;
  const safeModel =
    isSecretLikeTextInput(rawModel) || looksLikeLocalPath(rawModel) ? "" : rawModel.trim();

  const reasoningEffort = REASONING_EFFORTS.includes(candidate.reasoningEffort as ReasoningEffort)
    ? (candidate.reasoningEffort as ReasoningEffort)
    : def.reasoningEffort;

  const pacingOverride = PACING_OVERRIDES.includes(candidate.pacingOverride as PacingOverride)
    ? (candidate.pacingOverride as PacingOverride)
    : def.pacingOverride;

  return {
    id,
    enabled: typeof candidate.enabled === "boolean" ? candidate.enabled : def.enabled,
    authMethod,
    apiKeyEnv: safeEnv,
    baseUrl: safeUrl,
    defaultModel: safeModel,
    reasoningEffort: modelEffort(safeModel, reasoningEffort),
    // Preserve legacy limits across hydration and unrelated saves. The reducer bounds edits.
    maxParallelStreams: typeof candidate.maxParallelStreams === "number"
      && Number.isSafeInteger(candidate.maxParallelStreams) && candidate.maxParallelStreams >= MIN_PARALLEL_STREAMS
      ? candidate.maxParallelStreams
      : clampParallelStreams(candidate.maxParallelStreams, def.maxParallelStreams),
    pacingOverride,
  };
}

export function validateProviderConfig(config: ProviderGranularityConfig): ProviderFieldError[] {
  const errors: ProviderFieldError[] = [];
  const meta = CONNECT_PROVIDER_CATALOG[config.id];

  // 1. Secret-free env-var-only validation
  const envRaw = config.apiKeyEnv.trim();
  if (isSecretLikeEnvInput(envRaw)) {
    errors.push({
      field: "apiKeyEnv",
      code: "raw_secret_rejected",
      message:
        "Raw API keys and Bearer tokens are never stored. Enter an environment variable name only (e.g. OPENAI_API_KEY).",
    });
  } else if (config.authMethod === "api_key_env") {
    if (envRaw === "") {
      const optionalForLocal = meta.kind === "local" && (config.baseUrl.trim() === "" || isLoopbackBaseUrl(config.baseUrl));
      if (config.enabled && !optionalForLocal) {
        errors.push({
          field: "apiKeyEnv",
          code: "missing_env_var_name",
          message: `Enter an environment variable name such as ${meta.envVarPlaceholder.split(" ")[0]}.`,
        });
      }
    } else if (!ENV_NAME.test(envRaw)) {
      errors.push({
        field: "apiKeyEnv",
        code: "invalid_env_var_name",
        message: "Use an uppercase environment variable name like OPENAI_API_KEY.",
      });
    }
  }

  // 2. Loopback / gateway URL validation
  const urlRaw = config.baseUrl.trim();
  if (urlRaw === "") {
    if (config.enabled && (meta.kind === "local" || meta.kind === "byok")) {
      errors.push({
        field: "baseUrl",
        code: "missing_base_url",
        message: `Enter a ${meta.kind === "local" ? "loopback" : "gateway"} URL such as ${meta.baseUrlPlaceholder}.`,
      });
    }
  } else if (isSecretLikeTextInput(urlRaw)) {
    errors.push({
      field: "baseUrl",
      code: "raw_secret_rejected",
      message: "Remove any API key or token from the URL.",
    });
  } else if (urlHasCredentials(urlRaw)) {
    errors.push({
      field: "baseUrl",
      code: "raw_secret_rejected",
      message: "Remove credentials from the URL.",
    });
  } else if (urlRaw.length > MAX_URL_CHARS || hasControlChars(urlRaw) || /\s|\\/.test(urlRaw)) {
    errors.push({
      field: "baseUrl",
      code: "invalid_base_url",
      message: "Enter a single URL without spaces or backslashes.",
    });
  } else if (urlRaw.includes("?") || urlRaw.includes("#")) {
    errors.push({
      field: "baseUrl",
      code: "invalid_base_url",
      message: "Gateway URLs must not include query strings or fragments.",
    });
  } else {
    let parsed: URL | null = null;
    try {
      parsed = new URL(urlRaw);
    } catch {
      parsed = null;
    }
    if (!parsed) {
      errors.push({
        field: "baseUrl",
        code: "invalid_base_url",
        message: "Enter a full URL starting with https:// (or http:// on loopback).",
      });
    } else if (parsed.username !== "" || parsed.password !== "") {
      errors.push({
        field: "baseUrl",
        code: "raw_secret_rejected",
        message: "Remove credentials from the URL.",
      });
    } else {
      const scheme = parsed.protocol.replace(/:$/, "");
      const host = parsed.hostname.toLowerCase();
      if (scheme !== "http" && scheme !== "https") {
        errors.push({
          field: "baseUrl",
          code: "invalid_base_url",
          message: "Use https:// for remote gateways or http:// for loopback.",
        });
      } else if (!host || UNSPECIFIED_HOSTS.has(host)) {
        errors.push({
          field: "baseUrl",
          code: "invalid_base_url",
          message: "Use a specific host (unspecified bind addresses like 0.0.0.0 are blocked).",
        });
      } else if (meta.kind === "local" && !LOOPBACK_HOSTS.has(host)) {
        errors.push({
          field: "baseUrl",
          code: "invalid_base_url",
          message: "Local providers must use a loopback URL (127.0.0.1, localhost or [::1]).",
        });
      } else if (scheme === "http" && !LOOPBACK_HOSTS.has(host)) {
        errors.push({
          field: "baseUrl",
          code: "invalid_base_url",
          message: "Remote gateway URLs must use https:// (plain http:// is allowed on loopback only).",
        });
      }
    }
  }

  // 3. Default model validation
  const modelRaw = config.defaultModel.trim();
  if (modelRaw !== "") {
    if (isSecretLikeTextInput(modelRaw)) {
      errors.push({
        field: "defaultModel",
        code: "raw_secret_rejected",
        message: "Model name must not contain a credential.",
      });
    } else if (looksLikeLocalPath(modelRaw)) {
      errors.push({
        field: "defaultModel",
        code: "local_path_rejected",
        message: "Model name must not contain a local filesystem path.",
      });
    } else if (modelRaw.length > MAX_MODEL_CHARS || hasControlChars(modelRaw)) {
      errors.push({
        field: "defaultModel",
        code: "invalid_model",
        message: `Use a model identifier of at most ${MAX_MODEL_CHARS} characters.`,
      });
    }
  }

  return errors;
}

/**
 * Fail-closed status normalizer: any missing, stale, future-skewed, unrecognized, or
 * invisible-character-polluted observation collapses to "unknown". Never fakes green.
 */
export function normalizeConnectStatus(
  observation?: ConnectProviderObservation,
  options: ProviderConnectOptions = {},
): ConnectProviderStatus {
  const token = cleanToken(observation?.status, 16);
  if (token === undefined) return "unknown";
  return normalizeTimedStatus<ConnectProviderStatus>(
    observation,
    ["connected", "needs_sign_in", "offline"],
    "unknown",
    options,
  );
}

export interface QuickConnectProviderRow extends ProviderMetadata {
  config: ProviderGranularityConfig;
  status: ConnectProviderStatus;
  statusLabel: string;
  terminal: string;
  errors: ProviderFieldError[];
}

export function buildProviderConnectPanelModel(
  configs: ProviderConfigMap,
  observations: ConnectProviderObservations = {},
  options: ProviderConnectOptions = {},
): QuickConnectProviderRow[] {
  const platform = options.platform;
  const terminal =
    platform && Object.prototype.hasOwnProperty.call(TERMINALS, platform)
      ? TERMINALS[platform]
      : "your terminal";
  const nowMs = options.nowMs ?? Number.NaN;

  return CONNECT_PROVIDER_IDS.map((id) => {
    const meta = CONNECT_PROVIDER_CATALOG[id];
    const config = configs[id];
    const status = normalizeConnectStatus(observations[id], { ...options, nowMs });
    return {
      ...meta,
      config,
      status,
      statusLabel: CONNECT_STATUS_LABELS[status],
      terminal,
      errors: validateProviderConfig(config),
    };
  });
}

// ---------------------------------------------------------------------------------------------- state reducer

export interface ProviderConnectPanelState {
  configs: ProviderConfigMap;
  /** Latest rejection notice per provider/field when a raw secret was pasted and discarded. */
  secretRejections: Partial<Record<ConnectProviderId, string>>;
  /** Which field raised each rejection, so the UI only marks that field invalid. */
  secretRejectionFields: Partial<Record<ConnectProviderId, GranularityField>>;
}

export type ProviderConnectPanelAction =
  | { type: "toggle_enabled"; id: ConnectProviderId }
  | { type: "set_enabled"; id: ConnectProviderId; enabled: boolean }
  | { type: "set_auth_method"; id: ConnectProviderId; authMethod: ConnectAuthMethod }
  | { type: "set_text_field"; id: ConnectProviderId; field: GranularityField; value: string }
  | { type: "set_reasoning_effort"; id: ConnectProviderId; reasoningEffort: ReasoningEffort }
  | { type: "set_max_parallel_streams"; id: ConnectProviderId; maxParallelStreams: number }
  | { type: "set_pacing_override"; id: ConnectProviderId; pacingOverride: PacingOverride }
  | { type: "dismiss_secret_rejection"; id: ConnectProviderId }
  | { type: "reset_configs"; configs: ProviderConfigMap };

export function createInitialPanelState(configs: ProviderConfigMap): ProviderConnectPanelState {
  return { configs, secretRejections: {}, secretRejectionFields: {} };
}

export function providerConnectPanelReducer(
  state: ProviderConnectPanelState,
  action: ProviderConnectPanelAction,
): ProviderConnectPanelState {
  switch (action.type) {
    case "reset_configs":
      return { configs: action.configs, secretRejections: {}, secretRejectionFields: {} };

    case "dismiss_secret_rejection": {
      if (!state.secretRejections[action.id]) return state;
      const nextRejections = { ...state.secretRejections };
      delete nextRejections[action.id];
      const nextFields = { ...state.secretRejectionFields };
      delete nextFields[action.id];
      return { ...state, secretRejections: nextRejections, secretRejectionFields: nextFields };
    }

    case "toggle_enabled": {
      const current = state.configs[action.id];
      return {
        ...state,
        configs: {
          ...state.configs,
          [action.id]: { ...current, enabled: !current.enabled },
        },
      };
    }

    case "set_enabled": {
      const current = state.configs[action.id];
      return {
        ...state,
        configs: {
          ...state.configs,
          [action.id]: { ...current, enabled: action.enabled },
        },
      };
    }

    case "set_auth_method": {
      if (action.id === "codex_api") return state;
      const current = state.configs[action.id];
      const nextRejections = { ...state.secretRejections };
      const nextFields = { ...state.secretRejectionFields };
      if (action.authMethod === "cli_oauth") {
        delete nextRejections[action.id];
        delete nextFields[action.id];
      }
      return {
        ...state,
        secretRejections: nextRejections,
        secretRejectionFields: nextFields,
        configs: {
          ...state.configs,
          [action.id]: { ...current, authMethod: action.authMethod },
        },
      };
    }

    case "set_text_field": {
      const current = state.configs[action.id];
      const rejected =
        action.field === "apiKeyEnv"
          ? !isSafeEnvDraft(action.value)
          : isSecretLikeTextInput(action.value) ||
            (action.field === "baseUrl" && urlHasCredentials(action.value));

      if (rejected) {
        return {
          ...state,
          secretRejections: {
            ...state.secretRejections,
            [action.id]:
              action.field === "apiKeyEnv"
                ? "Raw secret rejected. Enter an uppercase environment variable name only (e.g. OPENAI_API_KEY) — never paste sk- keys or Bearer tokens."
                : "Raw secret rejected and discarded before saving.",
          },
          secretRejectionFields: { ...state.secretRejectionFields, [action.id]: action.field },
          configs: {
            ...state.configs,
            [action.id]: { ...current, [action.field]: "" },
          },
        };
      }

      const nextRejections = { ...state.secretRejections };
      delete nextRejections[action.id];
      const nextFields = { ...state.secretRejectionFields };
      delete nextFields[action.id];
      return {
        ...state,
        secretRejections: nextRejections,
        secretRejectionFields: nextFields,
        configs: {
          ...state.configs,
          [action.id]: {
            ...current, [action.field]: action.value,
            reasoningEffort: modelEffort(action.field === "defaultModel" ? action.value : current.defaultModel, current.reasoningEffort),
          },
        },
      };
    }

    case "set_reasoning_effort": {
      const current = state.configs[action.id];
      if (!REASONING_EFFORTS.includes(action.reasoningEffort)) return state;
      return {
        ...state,
        configs: {
          ...state.configs,
          [action.id]: { ...current, reasoningEffort: modelEffort(current.defaultModel, action.reasoningEffort) },
        },
      };
    }

    case "set_max_parallel_streams": {
      const current = state.configs[action.id];
      const clamped = clampParallelStreams(action.maxParallelStreams, current.maxParallelStreams);
      return {
        ...state,
        configs: {
          ...state.configs,
          [action.id]: { ...current, maxParallelStreams: clamped },
        },
      };
    }

    case "set_pacing_override": {
      const current = state.configs[action.id];
      if (!PACING_OVERRIDES.includes(action.pacingOverride)) return state;
      return {
        ...state,
        configs: {
          ...state.configs,
          [action.id]: { ...current, pacingOverride: action.pacingOverride },
        },
      };
    }
  }
}

// ---------------------------------------------------------------------------------------------- persistence

interface PersistedProviderConnectPayload {
  schemaVersion: number;
  providers: Partial<Record<ConnectProviderId, Partial<ProviderGranularityConfig>>>;
}

export function resolveProviderConnectStorage(explicit?: StorageLike | null): StorageLike | null {
  if (explicit !== undefined) return explicit;
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    return null;
  }
  return null;
}

export function loadProviderConnectConfigs(
  storage?: StorageLike | null,
  overrides?: Partial<Record<ConnectProviderId, Partial<ProviderGranularityConfig>>>,
): ProviderConfigMap {
  const defaults = createDefaultProviderConfigs(overrides);
  const store = resolveProviderConnectStorage(storage);
  if (!store) return defaults;
  try {
    const raw = store.getItem(PROVIDER_CONNECT_STORAGE_KEY);
    if (!raw) return defaults;
    const parsed = JSON.parse(raw) as Partial<PersistedProviderConnectPayload>;
    if (parsed.schemaVersion !== PROVIDER_CONNECT_SCHEMA_VERSION || !parsed.providers || typeof parsed.providers !== "object") {
      return defaults;
    }
    const next = { ...defaults };
    for (const id of CONNECT_PROVIDER_IDS) {
      const saved = parsed.providers[id];
      if (saved && typeof saved === "object" && !Array.isArray(saved)) {
        next[id] = sanitizeProviderConfig(id, { ...defaults[id], ...saved });
      }
    }
    return next;
  } catch {
    return defaults;
  }
}

export function saveProviderConnectConfigs(
  configs: ProviderConfigMap,
  storage?: StorageLike | null,
): boolean {
  const store = resolveProviderConnectStorage(storage);
  if (!store) return false;
  const safeProviders = {} as Record<ConnectProviderId, ProviderGranularityConfig>;
  for (const id of CONNECT_PROVIDER_IDS) {
    safeProviders[id] = sanitizeProviderConfig(id, configs[id]);
  }
  const payload: PersistedProviderConnectPayload = {
    schemaVersion: PROVIDER_CONNECT_SCHEMA_VERSION,
    providers: safeProviders,
  };
  const serialized = JSON.stringify(payload);
  if (isSecretLikeTextInput(serialized)) {
    return false;
  }
  try {
    store.setItem(PROVIDER_CONNECT_STORAGE_KEY, serialized);
    return true;
  } catch {
    return false;
  }
}
