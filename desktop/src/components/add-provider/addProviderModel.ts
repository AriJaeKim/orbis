// Pure model, schema builder, secret guard, and validator for the Universal `+ Add Provider`
// Basic/Advanced modal. Mirrors `rust/crates/fw-core/src/provider_capabilities.rs` v1 schema
// (`ProviderCapabilityProbeTemplate` / `ProviderCapabilityReport`) and `secrets.rs` secret guards.
// Pure functions only — never logs secrets or touches disk.

import { looksLikeRawSecret } from "../../providerConfig";

// ------------------------------------------------------------------ Named bounds (no magic numbers)

/** Current capability probe schema version (matches `CAPABILITY_PROBE_SCHEMA_VERSION`). */
export const CAPABILITY_PROBE_SCHEMA_VERSION = 1;
/** Hard UTF-8 byte cap on pasted capability probe JSON (64 KiB). */
export const MAX_CAPABILITY_PROBE_BYTES = 64 * 1024;
/** Maximum JSON nesting depth allowed in pasted capability probe JSON. */
export const MAX_CAPABILITY_PROBE_DEPTH = 16;
/** Maximum length of `provider_id` slug. */
export const MAX_PROVIDER_ID_LEN = 64;
/** Maximum length of Provider Name / `display_name`. */
export const MAX_PROVIDER_NAME_LEN = 128;
/** Maximum length of short descriptive strings (`billing_tier`, `family`, effort levels). */
export const MAX_SHORT_TEXT_LEN = 64;
/** Maximum length of `model_id` / Default Model. */
export const MAX_MODEL_ID_LEN = 128;
/** Maximum length of Host(s) / Base URL field. */
export const MAX_BASE_URL_LEN = 512;
/** Maximum length of a single URL entry in Host(s) / Base URL. */
export const MAX_SINGLE_URL_LEN = 256;
/** Maximum number of hosts allowed in the Host(s) / Base URL field. */
export const MAX_BASE_URL_ENTRIES = 8;
/** Maximum length of Health Endpoint. */
export const MAX_HEALTH_ENDPOINT_LEN = 256;
/** Maximum length of API Key or Env Var input. */
export const MAX_API_KEY_OR_ENV_LEN = 256;
/** Maximum number of models in a pasted capability report. */
export const MAX_PROBE_MODELS = 256;
/** Maximum number of aliases per model. */
export const MAX_MODEL_ALIASES = 32;
/** Maximum number of effort levels. */
export const MAX_EFFORT_LEVELS = 16;
/** Maximum number of rate-limit header names. */
export const MAX_RATE_LIMIT_HEADERS = 32;
/** Maximum length of an HTTP header name. */
export const MAX_HEADER_NAME_LEN = 64;
/** Upper bound on declared context window tokens (100M). */
export const MAX_CONTEXT_WINDOW_TOKENS = 100_000_000;
/** Upper bound on declared max output tokens (10M). */
export const MAX_OUTPUT_TOKENS = 10_000_000;
/** Upper bound on declared thinking budget tokens (10M). */
export const MAX_THINKING_BUDGET_TOKENS = 10_000_000;
/** Upper bound on declared attachment size (512 MiB). */
export const MAX_ATTACHMENT_BYTES_LIMIT = 512 * 1024 * 1024;
/** Upper bound on declared concurrent task slots in capability probe reports. */
export const MAX_PROBE_CONCURRENT_TASKS = 1024;
/** Lower bound on probe timeout (100 ms). */
export const MIN_PROBE_TIMEOUT_MS = 100;
/** Upper bound on probe timeout (5 minutes). */
export const MAX_PROBE_TIMEOUT_MS = 300_000;
/** Default probe timeout used in the v1 template skeleton (10 s). */
export const DEFAULT_PROBE_TIMEOUT_MS = 10_000;
/** Upper bound on typical TTFT (10 minutes). */
export const MAX_TYPICAL_TTFT_MS = 600_000;
/** Default context window placeholder used in the template skeleton. */
export const DEFAULT_TEMPLATE_CONTEXT_WINDOW_TOKENS = 128_000;
/** Default max output tokens placeholder used in the template skeleton. */
export const DEFAULT_TEMPLATE_MAX_OUTPUT_TOKENS = 8_192;
/** Lower bound for Max Concurrent Slots in the Add Provider form. */
export const MIN_CONCURRENT_SLOTS = 1;
/** Upper bound for Max Concurrent Slots in the Add Provider form. */
export const MAX_CONCURRENT_SLOTS = 32;
/** Safe default concurrent slots for Local and Colab runtimes. */
export const DEFAULT_LOCAL_COLAB_SLOTS = 1;
/** Default concurrent slots for Cloud and Custom runtimes. */
export const DEFAULT_CLOUD_CUSTOM_SLOTS = 4;
/** Clipboard "Copied" feedback duration in milliseconds. */
export const COPY_FEEDBACK_MS = 2_000;

export const REDACTED_SECRET_PLACEHOLDER = "<REDACTED_API_KEY>";

// ------------------------------------------------------------------ Types & closed enums

export const PROVIDER_CATEGORIES = ["cloud", "local", "colab", "custom"] as const;
export type ProviderCategory = (typeof PROVIDER_CATEGORIES)[number];

export const PROVIDER_CATEGORY_LABELS: Readonly<Record<ProviderCategory, string>> = {
  cloud: "Cloud",
  local: "Local",
  colab: "Colab",
  custom: "Custom",
};

export const PROVIDER_AUTH_KINDS = [
  "subscription",
  "api_key",
  "oauth",
  "local",
  "none",
  "custom",
] as const;
export type ProviderAuthKind = (typeof PROVIDER_AUTH_KINDS)[number];

export const ADD_PROVIDER_TABS = ["basic", "advanced"] as const;
export type AddProviderTab = (typeof ADD_PROVIDER_TABS)[number];

export interface ProviderIdentity {
  provider_id: string;
  display_name: string;
  tier: ProviderCategory;
  auth_kind: ProviderAuthKind;
  billing_tier?: string | null;
}

export interface ModelCapabilitySpec {
  model_id: string;
  aliases?: string[];
  family?: string | null;
  context_window_tokens: number;
  max_output_tokens: number;
  supports_system_prompt: boolean;
}

export interface ReasoningCapabilities {
  supports_thinking: boolean;
  effort_levels?: string[];
  default_thinking_enabled: boolean;
  thinking_budget_tokens?: number | null;
}

export interface ToolingCapabilities {
  supports_tools: boolean;
  supports_parallel_tools: boolean;
  supports_mcp: boolean;
  supports_json_schema: boolean;
  supports_streaming_sse: boolean;
}

export interface MultimodalCapabilities {
  vision: boolean;
  audio_in: boolean;
  audio_out: boolean;
  video: boolean;
  pdf: boolean;
  max_attachment_bytes?: number | null;
}

export interface ConcurrencyLimits {
  max_concurrent_tasks: number;
  supports_queueing: boolean;
  rate_limit_headers?: string[];
}

export interface HealthMetadata {
  health_endpoint?: string | null;
  typical_ttft_ms?: number | null;
  probe_timeout_ms: number;
}

export interface ProviderCapabilityReport {
  schema_version: number;
  provider: ProviderIdentity;
  models: ModelCapabilitySpec[];
  reasoning: ReasoningCapabilities;
  tooling: ToolingCapabilities;
  multimodal: MultimodalCapabilities;
  concurrency: ConcurrencyLimits;
  health: HealthMetadata;
}

export interface ProviderCapabilityProbeTemplate {
  schema_version: number;
  max_response_bytes: number;
  prompt_instructions: string;
  response_template: ProviderCapabilityReport;
}

export interface AddProviderDraft {
  name: string;
  category: ProviderCategory;
  baseUrl: string;
  apiKeyOrEnv: string;
  defaultModel: string;
  maxConcurrentSlots: number;
  healthEndpoint: string;
  capabilityJson: string;
}

export type AddProviderFieldKey =
  | "name"
  | "category"
  | "baseUrl"
  | "apiKeyOrEnv"
  | "defaultModel"
  | "maxConcurrentSlots"
  | "healthEndpoint";

export type AddProviderFieldErrors = Partial<Record<AddProviderFieldKey, string>>;

export interface SavedProviderPayload {
  providerId: string;
  name: string;
  category: ProviderCategory;
  hosts: string[];
  apiKeyEnvRef: string | null;
  hasMaskedApiKey: boolean;
  defaultModel: string;
  maxConcurrentSlots: number;
  healthEndpoint: string | null;
  capabilityReport: ProviderCapabilityReport | null;
}

export type CapabilityJsonErrorCode =
  | "empty"
  | "too_large"
  | "too_deep"
  | "invalid_json"
  | "secret_detected"
  | "unsupported_version"
  | "invalid_schema"
  | "bounds_violation";

export type CapabilityJsonParseResult =
  | {
      ok: true;
      report: ProviderCapabilityReport;
      autoFill: Partial<Omit<AddProviderDraft, "capabilityJson">>;
    }
  | {
      ok: false;
      code: CapabilityJsonErrorCode;
      message: string;
    };

// ------------------------------------------------------------------ Strict allowlists & secret guards

const FORBIDDEN_SECRET_FIELDS = new Set<string>([
  "key",
  "apikey",
  "secret",
  "token",
  "password",
  "passwd",
  "privatekey",
  "credential",
  "credentials",
  "authorization",
  "headers",
  "cookie",
  "cookies",
  "bearer",
]);

const FORBIDDEN_SECRET_SUFFIXES: readonly string[] = [
  "apikey",
  "token",
  "secret",
  "secretkey",
  "password",
  "passwd",
  "privatekey",
  "credentials",
  "authorization",
  "cookie",
];

const URL_USERINFO_PATTERN = /\b[a-z][a-z0-9+.-]*:\/\/[^\s/?#@]+@/i;
const URL_USERINFO_REPLACE_PATTERN = /(\b[a-z][a-z0-9+.-]*:\/\/)[^\s/?#@]+@/gi;
const ENV_VAR_REF_PATTERN = /^\$?[A-Z][A-Z0-9_]{1,127}$/;
const PROVIDER_ID_PATTERN = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const SLUG_PATTERN = /^[a-z0-9][a-z0-9_-]{0,63}$/;
const MODEL_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,127}$/;
const HEADER_NAME_PATTERN = /^[A-Za-z0-9-]{1,64}$/;
const ASCII_CONTROL_PATTERN = /[\x00-\x1f\x7f]/;

const ALLOWED_REPORT_KEYS = new Set<string>([
  "schema_version",
  "provider",
  "models",
  "reasoning",
  "tooling",
  "multimodal",
  "concurrency",
  "health",
]);

const ALLOWED_PROVIDER_KEYS = new Set<string>([
  "provider_id",
  "display_name",
  "tier",
  "auth_kind",
  "billing_tier",
]);

const ALLOWED_MODEL_KEYS = new Set<string>([
  "model_id",
  "aliases",
  "family",
  "context_window_tokens",
  "max_output_tokens",
  "supports_system_prompt",
]);

const ALLOWED_REASONING_KEYS = new Set<string>([
  "supports_thinking",
  "effort_levels",
  "default_thinking_enabled",
  "thinking_budget_tokens",
]);

const ALLOWED_TOOLING_KEYS = new Set<string>([
  "supports_tools",
  "supports_parallel_tools",
  "supports_mcp",
  "supports_json_schema",
  "supports_streaming_sse",
]);

const ALLOWED_MULTIMODAL_KEYS = new Set<string>([
  "vision",
  "audio_in",
  "audio_out",
  "video",
  "pdf",
  "max_attachment_bytes",
]);

const ALLOWED_CONCURRENCY_KEYS = new Set<string>([
  "max_concurrent_tasks",
  "supports_queueing",
  "rate_limit_headers",
]);

const ALLOWED_HEALTH_KEYS = new Set<string>([
  "health_endpoint",
  "typical_ttft_ms",
  "probe_timeout_ms",
]);

function normalizeFieldKey(key: string): string {
  return key.replace(/[^a-zA-Z0-9]/g, "").toLowerCase();
}

export function isForbiddenSecretField(key: string): boolean {
  const norm = normalizeFieldKey(key);
  if (FORBIDDEN_SECRET_FIELDS.has(norm)) return true;
  return FORBIDDEN_SECRET_SUFFIXES.some((suffix) => norm.endsWith(suffix));
}

export function hasUrlCredentials(value: string): boolean {
  return URL_USERINFO_PATTERN.test(value);
}

export function isEnvVarRef(value: string): boolean {
  const trimmed = value.trim();
  if (!ENV_VAR_REF_PATTERN.test(trimmed)) return false;
  return !looksLikeRawSecret(normalizeEnvVarName(trimmed), true);
}

export function normalizeEnvVarName(value: string): string {
  return value.trim().replace(/^\$/, "");
}

export function defaultSlotsForCategory(category: ProviderCategory): number {
  return category === "local" || category === "colab"
    ? DEFAULT_LOCAL_COLAB_SLOTS
    : DEFAULT_CLOUD_CUSTOM_SLOTS;
}

export function createInitialAddProviderDraft(
  category: ProviderCategory = "cloud",
): AddProviderDraft {
  return {
    name: "",
    category,
    baseUrl: "",
    apiKeyOrEnv: "",
    defaultModel: "",
    maxConcurrentSlots: defaultSlotsForCategory(category),
    healthEndpoint: "/health",
    capabilityJson: "",
  };
}

export function slugifyProviderId(name: string): string {
  const slug = name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^[^a-z0-9]+/, "")
    .replace(/-+$/, "")
    .slice(0, MAX_PROVIDER_ID_LEN);
  return slug.length > 0 && PROVIDER_ID_PATTERN.test(slug) ? slug : "custom-provider";
}

function defaultAuthKindForCategory(category: ProviderCategory): ProviderAuthKind {
  switch (category) {
    case "local":
      return "local";
    case "colab":
      return "none";
    case "cloud":
    case "custom":
      return "api_key";
  }
}

export function clampConcurrentSlots(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_LOCAL_COLAB_SLOTS;
  return Math.max(MIN_CONCURRENT_SLOTS, Math.min(MAX_CONCURRENT_SLOTS, Math.trunc(value)));
}

// ------------------------------------------------------------------ Discovery Prompt & Setup Script

export function buildCapabilityProbeTemplate(
  draft: Pick<AddProviderDraft, "name" | "category" | "defaultModel" | "maxConcurrentSlots" | "healthEndpoint">,
): ProviderCapabilityProbeTemplate {
  const displayName = draft.name.trim() || "Example Provider";
  const providerId = slugifyProviderId(displayName);
  const modelId = draft.defaultModel.trim() || "example-model-v1";
  const slots = clampConcurrentSlots(
    draft.category === "local" || draft.category === "colab"
      ? DEFAULT_LOCAL_COLAB_SLOTS
      : draft.maxConcurrentSlots,
  );
  const healthEndpoint = draft.healthEndpoint.trim() || "/health";

  return {
    schema_version: CAPABILITY_PROBE_SCHEMA_VERSION,
    max_response_bytes: MAX_CAPABILITY_PROBE_BYTES,
    prompt_instructions: [
      "Return ONLY a single UTF-8 JSON object matching response_template (no markdown fences, no commentary).",
      "Rules:",
      `1. Set schema_version to ${CAPABILITY_PROBE_SCHEMA_VERSION} and include only the documented fields (unknown fields are rejected).`,
      "2. Report only proven capabilities; set unproven booleans to false and unknown optional fields to null.",
      "3. Never include API keys, bearer tokens, cookies, passwords, or URL userinfo anywhere in the response.",
      "4. Set concurrency.max_concurrent_tasks honestly (use 1 for single-slot local or Colab runtimes; >1 only when concurrent requests are supported).",
      `5. Keep response size under ${MAX_CAPABILITY_PROBE_BYTES} bytes.`,
    ].join("\n"),
    response_template: {
      schema_version: CAPABILITY_PROBE_SCHEMA_VERSION,
      provider: {
        provider_id: providerId,
        display_name: displayName,
        tier: draft.category,
        auth_kind: defaultAuthKindForCategory(draft.category),
        billing_tier: draft.category === "local" ? "local" : "payg",
      },
      models: [
        {
          model_id: modelId,
          aliases: [],
          family: null,
          context_window_tokens: DEFAULT_TEMPLATE_CONTEXT_WINDOW_TOKENS,
          max_output_tokens: DEFAULT_TEMPLATE_MAX_OUTPUT_TOKENS,
          supports_system_prompt: true,
        },
      ],
      reasoning: {
        supports_thinking: false,
        effort_levels: [],
        default_thinking_enabled: false,
        thinking_budget_tokens: null,
      },
      tooling: {
        supports_tools: false,
        supports_parallel_tools: false,
        supports_mcp: false,
        supports_json_schema: false,
        supports_streaming_sse: true,
      },
      multimodal: {
        vision: false,
        audio_in: false,
        audio_out: false,
        video: false,
        pdf: false,
        max_attachment_bytes: null,
      },
      concurrency: {
        max_concurrent_tasks: slots,
        supports_queueing: false,
        rate_limit_headers: [],
      },
      health: {
        health_endpoint: healthEndpoint,
        typical_ttft_ms: null,
        probe_timeout_ms: DEFAULT_PROBE_TIMEOUT_MS,
      },
    },
  };
}

export function buildDiscoveryPrompt(
  draft: Pick<AddProviderDraft, "name" | "category" | "defaultModel" | "maxConcurrentSlots" | "healthEndpoint">,
): string {
  const template = buildCapabilityProbeTemplate(draft);
  return [
    template.prompt_instructions,
    "",
    "ProviderCapabilityProbeTemplate (v1):",
    JSON.stringify(template, null, 2),
  ].join("\n");
}

function shellQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

function sanitizeScriptValue(value: string): string {
  const withoutUserinfo = value.replace(URL_USERINFO_REPLACE_PATTERN, `$1${REDACTED_SECRET_PLACEHOLDER}@`);
  if (looksLikeRawSecret(withoutUserinfo)) {
    return REDACTED_SECRET_PLACEHOLDER;
  }
  return withoutUserinfo;
}

function sanitizeCommentText(value: string): string {
  return sanitizeScriptValue(value).replace(/[\x00-\x1f\x7f]+/g, " ").trim();
}

/**
 * Generates a safe setup snippet for the configured provider.
 * Never embeds raw API key values: env-var references are preserved as `$VAR_NAME`,
 * while any raw secret input is replaced with `<REDACTED_API_KEY>`.
 * All interpolated CLI flag values are redacted for URL userinfo / raw secrets
 * and POSIX single-quoted so shell metacharacters cannot break or inject into the script.
 */
export function buildSetupScript(draft: AddProviderDraft): string {
  const displayName = sanitizeScriptValue(draft.name.trim() || "Custom Provider");
  const providerId = slugifyProviderId(displayName);
  const commentDisplayName = sanitizeCommentText(draft.name.trim() || "Custom Provider") || "Custom Provider";
  const hosts = parseBaseUrlList(draft.baseUrl);
  const primaryUrl = sanitizeScriptValue(
    hosts[0] ?? (draft.category === "local" ? "http://127.0.0.1:11434" : "http://127.0.0.1:8096/v1"),
  );
  const model = sanitizeScriptValue(draft.defaultModel.trim() || "example-model-v1");
  const slots = clampConcurrentSlots(draft.maxConcurrentSlots);
  const health = sanitizeScriptValue(draft.healthEndpoint.trim() || "/health");

  const rawAuth = draft.apiKeyOrEnv.trim();
  let authLine: string;
  if (!rawAuth) {
    authLine = `# No API key configured (category: ${draft.category})`;
  } else if (isEnvVarRef(rawAuth)) {
    const varName = normalizeEnvVarName(rawAuth);
    authLine = `export ${varName}="\${${varName}:?Set ${varName} before starting Fleet Watch}"`;
  } else {
    authLine = `# Raw secret omitted from script; export an env var instead:\nexport ${providerId.toUpperCase().replace(/[^A-Z0-9]+/g, "_")}_API_KEY="${REDACTED_SECRET_PLACEHOLDER}"`;
  }

  return [
    `# Fleet Watch Provider Setup — ${commentDisplayName} (${draft.category})`,
    authLine,
    `# Register provider metadata (max_concurrent_slots=${slots})`,
    `fw providers add \\`,
    `  --id ${shellQuote(providerId)} \\`,
    `  --name ${shellQuote(displayName)} \\`,
    `  --category ${shellQuote(draft.category)} \\`,
    `  --base-url ${shellQuote(primaryUrl)} \\`,
    `  --default-model ${shellQuote(model)} \\`,
    `  --max-slots ${slots} \\`,
    `  --health-endpoint ${shellQuote(health)}`,
  ].join("\n");
}

// ------------------------------------------------------------------ Capability JSON parser & validator

function isPlainObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function measureDepth(value: unknown, current: number): number {
  if (current > MAX_CAPABILITY_PROBE_DEPTH) return current;
  if (Array.isArray(value)) {
    let deepest = current;
    for (const item of value) {
      deepest = Math.max(deepest, measureDepth(item, current + 1));
      if (deepest > MAX_CAPABILITY_PROBE_DEPTH) return deepest;
    }
    return deepest;
  }
  if (isPlainObject(value)) {
    let deepest = current;
    for (const child of Object.values(value)) {
      deepest = Math.max(deepest, measureDepth(child, current + 1));
      if (deepest > MAX_CAPABILITY_PROBE_DEPTH) return deepest;
    }
    return deepest;
  }
  return current;
}

function scanForSecrets(value: unknown, path: string): string | null {
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i += 1) {
      const hit = scanForSecrets(value[i], `${path}[${i}]`);
      if (hit) return hit;
    }
    return null;
  }
  if (isPlainObject(value)) {
    for (const [key, child] of Object.entries(value)) {
      const childPath = path ? `${path}.${key}` : key;
      if (isForbiddenSecretField(key)) return childPath;
      const hit = scanForSecrets(child, childPath);
      if (hit) return hit;
    }
    return null;
  }
  if (typeof value === "string") {
    if (looksLikeRawSecret(value) || hasUrlCredentials(value)) {
      return path || "<root>";
    }
  }
  return null;
}

function findUnknownKey(obj: Record<string, unknown>, allowed: ReadonlySet<string>): string | null {
  for (const key of Object.keys(obj)) {
    if (!allowed.has(key)) return key;
  }
  return null;
}

function isValidPlainText(value: unknown, maxLen: number): value is string {
  return (
    typeof value === "string" &&
    value.trim().length > 0 &&
    value.length <= maxLen &&
    !ASCII_CONTROL_PATTERN.test(value)
  );
}

export function validateHealthEndpoint(endpoint: string): string | null {
  if (
    endpoint.length === 0 ||
    endpoint.length > MAX_HEALTH_ENDPOINT_LEN ||
    endpoint.includes("\\") ||
    ASCII_CONTROL_PATTERN.test(endpoint) ||
    /\s/.test(endpoint)
  ) {
    return "Health endpoint must be a path or http(s) URL without whitespace, backslashes, or control characters.";
  }
  if (endpoint.includes("?") || endpoint.includes("#")) {
    return "Health endpoint must not include a query string or fragment.";
  }
  if (endpoint.startsWith("/")) return null;
  const schemeIdx = endpoint.indexOf("://");
  if (schemeIdx === -1) {
    return "Health endpoint must start with '/', 'http://', or 'https://'.";
  }
  const scheme = endpoint.slice(0, schemeIdx).toLowerCase();
  if (scheme !== "http" && scheme !== "https") {
    return "Health endpoint URL scheme must be http or https.";
  }
  const rest = endpoint.slice(schemeIdx + 3);
  const authority = rest.split("/")[0] ?? "";
  if (authority.length === 0 || authority.includes("@")) {
    return "Health endpoint URL must include a host without embedded credentials.";
  }
  return null;
}

function extractOriginIfHttpUrl(endpoint: string | null | undefined): string | null {
  if (!endpoint || (!endpoint.startsWith("http://") && !endpoint.startsWith("https://"))) {
    return null;
  }
  try {
    const parsed = new URL(endpoint);
    if ((parsed.protocol === "http:" || parsed.protocol === "https:") && parsed.hostname) {
      return parsed.origin;
    }
  } catch {
    return null;
  }
  return null;
}

export function parseAndValidateCapabilityJson(raw: string): CapabilityJsonParseResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, code: "empty", message: "Paste a v1 capability JSON payload first." };
  }

  const byteLen = new TextEncoder().encode(trimmed).length;
  if (byteLen > MAX_CAPABILITY_PROBE_BYTES) {
    return {
      ok: false,
      code: "too_large",
      message: `Capability JSON is ${byteLen} bytes; max allowed is ${MAX_CAPABILITY_PROBE_BYTES} bytes.`,
    };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch (err) {
    const reason = err instanceof Error ? err.message : "malformed JSON";
    return { ok: false, code: "invalid_json", message: `Invalid JSON: ${reason}` };
  }

  if (!isPlainObject(parsed)) {
    return {
      ok: false,
      code: "invalid_schema",
      message: "Top-level capability JSON must be an object.",
    };
  }

  if (measureDepth(parsed, 1) > MAX_CAPABILITY_PROBE_DEPTH) {
    return {
      ok: false,
      code: "too_deep",
      message: `Capability JSON exceeds max nesting depth of ${MAX_CAPABILITY_PROBE_DEPTH}.`,
    };
  }

  const secretPath = scanForSecrets(parsed, "");
  if (secretPath !== null) {
    return {
      ok: false,
      code: "secret_detected",
      message: `Secret or credential material rejected at ${secretPath}. Remove credentials and retry.`,
    };
  }

  // Allow pasting either a raw ProviderCapabilityReport OR a full ProviderCapabilityProbeTemplate wrapper.
  const candidate: Record<string, unknown> =
    isPlainObject(parsed.response_template) && typeof parsed.prompt_instructions === "string"
      ? parsed.response_template
      : parsed;

  const unknownTop = findUnknownKey(candidate, ALLOWED_REPORT_KEYS);
  if (unknownTop !== null) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `Unknown top-level field "${unknownTop}" is not allowed.`,
    };
  }

  if (candidate.schema_version !== CAPABILITY_PROBE_SCHEMA_VERSION) {
    return {
      ok: false,
      code: "unsupported_version",
      message: `Unsupported schema_version "${String(candidate.schema_version)}"; expected ${CAPABILITY_PROBE_SCHEMA_VERSION}.`,
    };
  }

  if (!isPlainObject(candidate.provider)) {
    return { ok: false, code: "invalid_schema", message: "Missing or invalid provider object." };
  }
  const unknownProv = findUnknownKey(candidate.provider, ALLOWED_PROVIDER_KEYS);
  if (unknownProv !== null) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `Unknown field "provider.${unknownProv}" is not allowed.`,
    };
  }

  const providerId = candidate.provider.provider_id;
  const displayName = candidate.provider.display_name;
  const tier = candidate.provider.tier;
  const authKind = candidate.provider.auth_kind;
  const billingTier = candidate.provider.billing_tier;

  if (typeof providerId !== "string" || !PROVIDER_ID_PATTERN.test(providerId)) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `provider.provider_id must be 1..=${MAX_PROVIDER_ID_LEN} lowercase alphanumeric/._- chars.`,
    };
  }
  if (!isValidPlainText(displayName, MAX_PROVIDER_NAME_LEN)) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `provider.display_name must be 1..=${MAX_PROVIDER_NAME_LEN} non-control characters.`,
    };
  }
  if (typeof tier !== "string" || !(PROVIDER_CATEGORIES as readonly string[]).includes(tier)) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `provider.tier must be one of: ${PROVIDER_CATEGORIES.join(", ")}.`,
    };
  }
  if (typeof authKind !== "string" || !(PROVIDER_AUTH_KINDS as readonly string[]).includes(authKind)) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `provider.auth_kind must be one of: ${PROVIDER_AUTH_KINDS.join(", ")}.`,
    };
  }
  if (billingTier !== undefined && billingTier !== null && !isValidPlainText(billingTier, MAX_SHORT_TEXT_LEN)) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `provider.billing_tier must be 1..=${MAX_SHORT_TEXT_LEN} non-control characters when present.`,
    };
  }

  if (!Array.isArray(candidate.models) || candidate.models.length === 0 || candidate.models.length > MAX_PROBE_MODELS) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `models must contain between 1 and ${MAX_PROBE_MODELS} entries.`,
    };
  }

  const seenModels = new Set<string>();
  const validatedModels: ModelCapabilitySpec[] = [];
  for (let i = 0; i < candidate.models.length; i += 1) {
    const m = candidate.models[i];
    if (!isPlainObject(m)) {
      return { ok: false, code: "invalid_schema", message: `models[${i}] must be an object.` };
    }
    const unknownModel = findUnknownKey(m, ALLOWED_MODEL_KEYS);
    if (unknownModel !== null) {
      return {
        ok: false,
        code: "invalid_schema",
        message: `Unknown field "models[${i}].${unknownModel}" is not allowed.`,
      };
    }
    if (typeof m.model_id !== "string" || !MODEL_ID_PATTERN.test(m.model_id)) {
      return {
        ok: false,
        code: "bounds_violation",
        message: `models[${i}].model_id must be 1..=${MAX_MODEL_ID_LEN} valid identifier characters.`,
      };
    }
    if (seenModels.has(m.model_id)) {
      return { ok: false, code: "bounds_violation", message: `Duplicate model_id "${m.model_id}".` };
    }
    seenModels.add(m.model_id);
    if (
      typeof m.context_window_tokens !== "number" ||
      !Number.isInteger(m.context_window_tokens) ||
      m.context_window_tokens < 1 ||
      m.context_window_tokens > MAX_CONTEXT_WINDOW_TOKENS
    ) {
      return {
        ok: false,
        code: "bounds_violation",
        message: `models[${i}].context_window_tokens must be in 1..=${MAX_CONTEXT_WINDOW_TOKENS}.`,
      };
    }
    if (
      typeof m.max_output_tokens !== "number" ||
      !Number.isInteger(m.max_output_tokens) ||
      m.max_output_tokens < 1 ||
      m.max_output_tokens > MAX_OUTPUT_TOKENS
    ) {
      return {
        ok: false,
        code: "bounds_violation",
        message: `models[${i}].max_output_tokens must be in 1..=${MAX_OUTPUT_TOKENS}.`,
      };
    }
    if (m.max_output_tokens > m.context_window_tokens) {
      return {
        ok: false,
        code: "bounds_violation",
        message: `models[${i}].max_output_tokens cannot exceed context_window_tokens.`,
      };
    }
    if (typeof m.supports_system_prompt !== "boolean") {
      return {
        ok: false,
        code: "invalid_schema",
        message: `models[${i}].supports_system_prompt must be a boolean.`,
      };
    }
    if (m.family !== undefined && m.family !== null && !isValidPlainText(m.family, MAX_SHORT_TEXT_LEN)) {
      return {
        ok: false,
        code: "bounds_violation",
        message: `models[${i}].family must be 1..=${MAX_SHORT_TEXT_LEN} non-control characters when present.`,
      };
    }
    const aliases: string[] = [];
    if (m.aliases !== undefined) {
      if (!Array.isArray(m.aliases) || m.aliases.length > MAX_MODEL_ALIASES) {
        return {
          ok: false,
          code: "bounds_violation",
          message: `models[${i}].aliases must have at most ${MAX_MODEL_ALIASES} entries.`,
        };
      }
      const seenAliases = new Set<string>();
      for (const a of m.aliases) {
        if (typeof a !== "string" || !MODEL_ID_PATTERN.test(a)) {
          return {
            ok: false,
            code: "bounds_violation",
            message: `Invalid alias in models[${i}].aliases.`,
          };
        }
        if (seenAliases.has(a)) {
          return {
            ok: false,
            code: "bounds_violation",
            message: `Duplicate alias "${a}" in models[${i}].aliases.`,
          };
        }
        seenAliases.add(a);
        aliases.push(a);
      }
    }
    validatedModels.push({
      model_id: m.model_id,
      aliases,
      family: typeof m.family === "string" ? m.family : null,
      context_window_tokens: m.context_window_tokens,
      max_output_tokens: m.max_output_tokens,
      supports_system_prompt: m.supports_system_prompt,
    });
  }

  // Validate reasoning, tooling, multimodal, concurrency, health sections strictly against allowlists
  if (!isPlainObject(candidate.reasoning)) {
    return { ok: false, code: "invalid_schema", message: "Missing or invalid reasoning object." };
  }
  const unknownReasoning = findUnknownKey(candidate.reasoning, ALLOWED_REASONING_KEYS);
  if (unknownReasoning !== null) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `Unknown field "reasoning.${unknownReasoning}" is not allowed.`,
    };
  }
  if (
    typeof candidate.reasoning.supports_thinking !== "boolean" ||
    typeof candidate.reasoning.default_thinking_enabled !== "boolean"
  ) {
    return { ok: false, code: "invalid_schema", message: "reasoning boolean flags are required." };
  }
  const effortLevels: string[] = [];
  if (candidate.reasoning.effort_levels !== undefined) {
    if (
      !Array.isArray(candidate.reasoning.effort_levels) ||
      candidate.reasoning.effort_levels.length > MAX_EFFORT_LEVELS
    ) {
      return {
        ok: false,
        code: "bounds_violation",
        message: `reasoning.effort_levels must have at most ${MAX_EFFORT_LEVELS} entries.`,
      };
    }
    const seenEfforts = new Set<string>();
    for (let i = 0; i < candidate.reasoning.effort_levels.length; i += 1) {
      const level = candidate.reasoning.effort_levels[i];
      if (typeof level !== "string" || !SLUG_PATTERN.test(level)) {
        return {
          ok: false,
          code: "bounds_violation",
          message: `reasoning.effort_levels[${i}] must be a lowercase ASCII slug.`,
        };
      }
      if (seenEfforts.has(level)) {
        return {
          ok: false,
          code: "bounds_violation",
          message: `Duplicate effort level "${level}" in reasoning.effort_levels.`,
        };
      }
      seenEfforts.add(level);
      effortLevels.push(level);
    }
  }
  if (
    candidate.reasoning.thinking_budget_tokens !== undefined &&
    candidate.reasoning.thinking_budget_tokens !== null &&
    (typeof candidate.reasoning.thinking_budget_tokens !== "number" ||
      !Number.isInteger(candidate.reasoning.thinking_budget_tokens) ||
      candidate.reasoning.thinking_budget_tokens < 1 ||
      candidate.reasoning.thinking_budget_tokens > MAX_THINKING_BUDGET_TOKENS)
  ) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `reasoning.thinking_budget_tokens must be in 1..=${MAX_THINKING_BUDGET_TOKENS}.`,
    };
  }
  const thinkingBudgetTokens =
    typeof candidate.reasoning.thinking_budget_tokens === "number"
      ? candidate.reasoning.thinking_budget_tokens
      : null;
  if (
    !candidate.reasoning.supports_thinking &&
    (candidate.reasoning.default_thinking_enabled ||
      thinkingBudgetTokens !== null ||
      effortLevels.length > 0)
  ) {
    return {
      ok: false,
      code: "bounds_violation",
      message: "reasoning.effort_levels, default_thinking_enabled, and thinking_budget_tokens require supports_thinking=true.",
    };
  }

  if (!isPlainObject(candidate.tooling)) {
    return { ok: false, code: "invalid_schema", message: "Missing or invalid tooling object." };
  }
  const unknownTooling = findUnknownKey(candidate.tooling, ALLOWED_TOOLING_KEYS);
  if (unknownTooling !== null) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `Unknown field "tooling.${unknownTooling}" is not allowed.`,
    };
  }
  if (
    typeof candidate.tooling.supports_tools !== "boolean" ||
    typeof candidate.tooling.supports_parallel_tools !== "boolean" ||
    typeof candidate.tooling.supports_mcp !== "boolean" ||
    typeof candidate.tooling.supports_json_schema !== "boolean" ||
    typeof candidate.tooling.supports_streaming_sse !== "boolean"
  ) {
    return { ok: false, code: "invalid_schema", message: "All tooling capability flags must be booleans." };
  }
  if (!candidate.tooling.supports_tools && candidate.tooling.supports_parallel_tools) {
    return {
      ok: false,
      code: "bounds_violation",
      message: "tooling.supports_parallel_tools requires supports_tools=true.",
    };
  }

  if (!isPlainObject(candidate.multimodal)) {
    return { ok: false, code: "invalid_schema", message: "Missing or invalid multimodal object." };
  }
  const unknownMulti = findUnknownKey(candidate.multimodal, ALLOWED_MULTIMODAL_KEYS);
  if (unknownMulti !== null) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `Unknown field "multimodal.${unknownMulti}" is not allowed.`,
    };
  }
  if (
    typeof candidate.multimodal.vision !== "boolean" ||
    typeof candidate.multimodal.audio_in !== "boolean" ||
    typeof candidate.multimodal.audio_out !== "boolean" ||
    typeof candidate.multimodal.video !== "boolean" ||
    typeof candidate.multimodal.pdf !== "boolean"
  ) {
    return { ok: false, code: "invalid_schema", message: "All multimodal capability flags must be booleans." };
  }
  if (
    candidate.multimodal.max_attachment_bytes !== undefined &&
    candidate.multimodal.max_attachment_bytes !== null &&
    (typeof candidate.multimodal.max_attachment_bytes !== "number" ||
      !Number.isInteger(candidate.multimodal.max_attachment_bytes) ||
      candidate.multimodal.max_attachment_bytes < 1 ||
      candidate.multimodal.max_attachment_bytes > MAX_ATTACHMENT_BYTES_LIMIT)
  ) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `multimodal.max_attachment_bytes must be in 1..=${MAX_ATTACHMENT_BYTES_LIMIT}.`,
    };
  }

  if (!isPlainObject(candidate.concurrency)) {
    return { ok: false, code: "invalid_schema", message: "Missing or invalid concurrency object." };
  }
  const unknownConc = findUnknownKey(candidate.concurrency, ALLOWED_CONCURRENCY_KEYS);
  if (unknownConc !== null) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `Unknown field "concurrency.${unknownConc}" is not allowed.`,
    };
  }
  const maxConc = candidate.concurrency.max_concurrent_tasks;
  if (
    typeof maxConc !== "number" ||
    !Number.isInteger(maxConc) ||
    maxConc < MIN_CONCURRENT_SLOTS ||
    maxConc > MAX_PROBE_CONCURRENT_TASKS
  ) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `concurrency.max_concurrent_tasks must be in ${MIN_CONCURRENT_SLOTS}..=${MAX_PROBE_CONCURRENT_TASKS}.`,
    };
  }
  if (typeof candidate.concurrency.supports_queueing !== "boolean") {
    return { ok: false, code: "invalid_schema", message: "concurrency.supports_queueing must be a boolean." };
  }
  const rateLimitHeaders: string[] = [];
  if (candidate.concurrency.rate_limit_headers !== undefined) {
    if (
      !Array.isArray(candidate.concurrency.rate_limit_headers) ||
      candidate.concurrency.rate_limit_headers.length > MAX_RATE_LIMIT_HEADERS
    ) {
      return {
        ok: false,
        code: "bounds_violation",
        message: `concurrency.rate_limit_headers must have at most ${MAX_RATE_LIMIT_HEADERS} entries.`,
      };
    }
    const seenHeaders = new Set<string>();
    for (let i = 0; i < candidate.concurrency.rate_limit_headers.length; i += 1) {
      const header = candidate.concurrency.rate_limit_headers[i];
      if (typeof header !== "string" || !HEADER_NAME_PATTERN.test(header)) {
        return {
          ok: false,
          code: "bounds_violation",
          message: `Invalid header name in concurrency.rate_limit_headers (max ${MAX_HEADER_NAME_LEN} chars).`,
        };
      }
      if (isForbiddenSecretField(header)) {
        return {
          ok: false,
          code: "secret_detected",
          message: `Secret or credential header rejected at concurrency.rate_limit_headers[${i}].`,
        };
      }
      const lowerHeader = header.toLowerCase();
      if (seenHeaders.has(lowerHeader)) {
        return {
          ok: false,
          code: "bounds_violation",
          message: `Duplicate rate-limit header "${header}" in concurrency.rate_limit_headers.`,
        };
      }
      seenHeaders.add(lowerHeader);
      rateLimitHeaders.push(header);
    }
  }

  if (!isPlainObject(candidate.health)) {
    return { ok: false, code: "invalid_schema", message: "Missing or invalid health object." };
  }
  const unknownHealth = findUnknownKey(candidate.health, ALLOWED_HEALTH_KEYS);
  if (unknownHealth !== null) {
    return {
      ok: false,
      code: "invalid_schema",
      message: `Unknown field "health.${unknownHealth}" is not allowed.`,
    };
  }
  const probeTimeout = candidate.health.probe_timeout_ms;
  if (
    typeof probeTimeout !== "number" ||
    !Number.isInteger(probeTimeout) ||
    probeTimeout < MIN_PROBE_TIMEOUT_MS ||
    probeTimeout > MAX_PROBE_TIMEOUT_MS
  ) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `health.probe_timeout_ms must be in ${MIN_PROBE_TIMEOUT_MS}..=${MAX_PROBE_TIMEOUT_MS}.`,
    };
  }
  const typicalTtft = candidate.health.typical_ttft_ms;
  if (
    typicalTtft !== undefined &&
    typicalTtft !== null &&
    (typeof typicalTtft !== "number" ||
      !Number.isInteger(typicalTtft) ||
      typicalTtft < 1 ||
      typicalTtft > MAX_TYPICAL_TTFT_MS)
  ) {
    return {
      ok: false,
      code: "bounds_violation",
      message: `health.typical_ttft_ms must be in 1..=${MAX_TYPICAL_TTFT_MS}.`,
    };
  }
  const healthEndpoint = candidate.health.health_endpoint;
  if (healthEndpoint !== undefined && healthEndpoint !== null) {
    if (typeof healthEndpoint !== "string") {
      return { ok: false, code: "invalid_schema", message: "health.health_endpoint must be a string or null." };
    }
    const healthErr = validateHealthEndpoint(healthEndpoint);
    if (healthErr) {
      return { ok: false, code: "bounds_violation", message: healthErr };
    }
  }

  const report: ProviderCapabilityReport = {
    schema_version: CAPABILITY_PROBE_SCHEMA_VERSION,
    provider: {
      provider_id: providerId,
      display_name: displayName,
      tier: tier as ProviderCategory,
      auth_kind: authKind as ProviderAuthKind,
      billing_tier: typeof billingTier === "string" ? billingTier : null,
    },
    models: validatedModels,
    reasoning: {
      supports_thinking: candidate.reasoning.supports_thinking,
      effort_levels: effortLevels,
      default_thinking_enabled: candidate.reasoning.default_thinking_enabled,
      thinking_budget_tokens: thinkingBudgetTokens,
    },
    tooling: {
      supports_tools: candidate.tooling.supports_tools,
      supports_parallel_tools: candidate.tooling.supports_parallel_tools,
      supports_mcp: candidate.tooling.supports_mcp,
      supports_json_schema: candidate.tooling.supports_json_schema,
      supports_streaming_sse: candidate.tooling.supports_streaming_sse,
    },
    multimodal: {
      vision: candidate.multimodal.vision,
      audio_in: candidate.multimodal.audio_in,
      audio_out: candidate.multimodal.audio_out,
      video: candidate.multimodal.video,
      pdf: candidate.multimodal.pdf,
      max_attachment_bytes:
        typeof candidate.multimodal.max_attachment_bytes === "number"
          ? candidate.multimodal.max_attachment_bytes
          : null,
    },
    concurrency: {
      max_concurrent_tasks: maxConc,
      supports_queueing: candidate.concurrency.supports_queueing,
      rate_limit_headers: rateLimitHeaders,
    },
    health: {
      health_endpoint: typeof healthEndpoint === "string" ? healthEndpoint : null,
      typical_ttft_ms: typeof typicalTtft === "number" ? typicalTtft : null,
      probe_timeout_ms: probeTimeout,
    },
  };

  const extractedOrigin = extractOriginIfHttpUrl(report.health.health_endpoint);
  const autoFill: Partial<Omit<AddProviderDraft, "capabilityJson">> = {
    name: report.provider.display_name,
    category: report.provider.tier,
    defaultModel: report.models[0].model_id,
    maxConcurrentSlots: clampConcurrentSlots(report.concurrency.max_concurrent_tasks),
    healthEndpoint: report.health.health_endpoint ?? "",
    ...(extractedOrigin ? { baseUrl: extractedOrigin } : {}),
  };

  return { ok: true, report, autoFill };
}

// ------------------------------------------------------------------ Form field validation

export function parseBaseUrlList(raw: string): string[] {
  return raw
    .split(/[\s,]+/)
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

export function validateBaseUrlField(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.length > MAX_BASE_URL_LEN) {
    return `Host(s) / Base URL exceeds ${MAX_BASE_URL_LEN} characters.`;
  }
  if (ASCII_CONTROL_PATTERN.test(trimmed)) {
    return "Host(s) / Base URL must not contain control characters.";
  }
  const entries = parseBaseUrlList(trimmed);
  if (entries.length > MAX_BASE_URL_ENTRIES) {
    return `At most ${MAX_BASE_URL_ENTRIES} hosts may be listed.`;
  }
  for (const entry of entries) {
    if (entry.length > MAX_SINGLE_URL_LEN) {
      return `Each URL must be at most ${MAX_SINGLE_URL_LEN} characters.`;
    }
    if (!entry.startsWith("http://") && !entry.startsWith("https://")) {
      return `Each host URL must start with http:// or https:// (invalid: "${entry}").`;
    }
    if (hasUrlCredentials(entry)) {
      return "Host URLs must not include embedded credentials (user:pass@host).";
    }
    if (looksLikeRawSecret(entry)) {
      return "Host URLs must not contain a raw secret or token.";
    }
    try {
      const parsed = new URL(entry);
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
        return "Only http:// and https:// URLs are allowed.";
      }
      if (!parsed.hostname) {
        return "Each host URL must include a valid hostname.";
      }
      if (parsed.username || parsed.password) {
        return "Host URLs must not include embedded credentials.";
      }
    } catch {
      return `Invalid URL format: "${entry}".`;
    }
  }
  return null;
}

export function validateAddProviderDraft(draft: AddProviderDraft): AddProviderFieldErrors {
  const errors: AddProviderFieldErrors = {};

  if (!isValidPlainText(draft.name, MAX_PROVIDER_NAME_LEN)) {
    errors.name = `Provider name is required (1..=${MAX_PROVIDER_NAME_LEN} characters).`;
  } else if (looksLikeRawSecret(draft.name)) {
    errors.name = "Provider name must not contain a raw secret or token.";
  }

  if (!(PROVIDER_CATEGORIES as readonly string[]).includes(draft.category)) {
    errors.category = `Category must be one of: ${PROVIDER_CATEGORIES.join(", ")}.`;
  }

  const baseUrlError = validateBaseUrlField(draft.baseUrl);
  if (baseUrlError) {
    errors.baseUrl = baseUrlError;
  }

  if (draft.apiKeyOrEnv.length > MAX_API_KEY_OR_ENV_LEN) {
    errors.apiKeyOrEnv = `API Key / Env Var exceeds ${MAX_API_KEY_OR_ENV_LEN} characters.`;
  } else if (ASCII_CONTROL_PATTERN.test(draft.apiKeyOrEnv)) {
    errors.apiKeyOrEnv = "API Key / Env Var must not contain control characters.";
  }

  const trimmedModel = draft.defaultModel.trim();
  if (trimmedModel.length > 0) {
    if (!MODEL_ID_PATTERN.test(trimmedModel)) {
      errors.defaultModel = `Default model must be 1..=${MAX_MODEL_ID_LEN} valid identifier characters.`;
    } else if (looksLikeRawSecret(trimmedModel)) {
      errors.defaultModel = "Default model must not contain a raw secret.";
    }
  }

  if (
    !Number.isInteger(draft.maxConcurrentSlots) ||
    draft.maxConcurrentSlots < MIN_CONCURRENT_SLOTS ||
    draft.maxConcurrentSlots > MAX_CONCURRENT_SLOTS
  ) {
    errors.maxConcurrentSlots = `Max concurrent slots must be an integer between ${MIN_CONCURRENT_SLOTS} and ${MAX_CONCURRENT_SLOTS}.`;
  }

  const trimmedHealth = draft.healthEndpoint.trim();
  if (trimmedHealth.length > 0) {
    const healthErr = validateHealthEndpoint(trimmedHealth);
    if (healthErr) {
      errors.healthEndpoint = healthErr;
    }
  }

  return errors;
}

export function buildSavedProviderPayload(
  draft: AddProviderDraft,
  capabilityReport: ProviderCapabilityReport | null,
): SavedProviderPayload {
  const rawAuth = draft.apiKeyOrEnv.trim();
  const isEnv = rawAuth.length > 0 && isEnvVarRef(rawAuth);
  return {
    providerId: capabilityReport?.provider.provider_id ?? slugifyProviderId(draft.name),
    name: draft.name.trim(),
    category: draft.category,
    hosts: parseBaseUrlList(draft.baseUrl),
    apiKeyEnvRef: isEnv ? normalizeEnvVarName(rawAuth) : null,
    hasMaskedApiKey: rawAuth.length > 0 && !isEnv,
    defaultModel: draft.defaultModel.trim(),
    maxConcurrentSlots: clampConcurrentSlots(draft.maxConcurrentSlots),
    healthEndpoint: draft.healthEndpoint.trim() || null,
    capabilityReport,
  };
}
