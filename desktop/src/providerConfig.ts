// BYOK / BYO-sub provider config editor rules: validate draft entries the way providers.rs does, refuse raw secrets
// before they reach component state, and build a deterministic, redacted config.json snippet. Pure functions,
// unit-tested in providerConfig.test.ts. Nothing here reads a key value or touches disk.

import { ENV_NAME } from "./registry";
import { PROVIDERS_SCHEMA_VERSION, type BurnModelPolicy, type RegistryAuthMode, type RegistryProtocol } from "./types";

/// The editor's auth modes; each maps to one config.json `auth_mode`.
export type EditorAuthMode = "byok" | "byo_sub" | "local";
/// The wire protocols a configured endpoint may speak (OpenAI- or Anthropic-compatible, or a subscription CLI).
export type EditorProtocol = Extract<RegistryProtocol, "openai" | "anthropic" | "cli">;
export type DraftField = keyof ProviderDraft;

/// One provider as typed into the editor: every field is the raw input string (or a closed choice).
export interface ProviderDraft {
  id: string;
  display_name: string;
  auth_mode: EditorAuthMode;
  protocol: EditorProtocol;
  api_key_env: string;
  base_url: string;
  burn_policy: BurnModelPolicy;
  weekly_cap_pct: string;
  five_hour_cap_pct: string;
}

export interface DraftError {
  field: DraftField;
  code: string;
  message: string;
}

/// A validated entry, already in config.json field names.
export interface ValidatedProvider {
  id: string;
  display_name: string | null;
  auth_mode: RegistryAuthMode;
  protocol: EditorProtocol;
  base_url: string | null;
  api_key_env: string | null;
  burn_model_policy: BurnModelPolicy;
  weekly_pct: number | null;
  five_hour_pct: number | null;
}

export const EDITOR_AUTH_MODES: EditorAuthMode[] = ["byok", "byo_sub", "local"];
export const EDITOR_PROTOCOLS: EditorProtocol[] = ["openai", "anthropic", "cli"];
export const EDITOR_BURN_POLICIES: BurnModelPolicy[] = ["task_aligned", "higher_effort", "highest"];

export const AUTH_MODE_CONFIG: Record<EditorAuthMode, RegistryAuthMode> = {
  byok: "api_key",
  byo_sub: "subscription",
  local: "local",
};

export const EDITOR_AUTH_LABEL: Record<EditorAuthMode, string> = {
  byok: "Bring your own key",
  byo_sub: "Bring your own subscription",
  local: "Local endpoint",
};

export const EDITOR_PROTOCOL_LABEL: Record<EditorProtocol, string> = {
  openai: "OpenAI-compatible",
  anthropic: "Anthropic-compatible",
  cli: "Subscription CLI",
};

export const BURN_POLICY_LABEL: Record<BurnModelPolicy, string> = {
  task_aligned: "Task-aligned model",
  higher_effort: "Higher effort",
  highest: "Highest model",
};

export const FIELD_LABEL: Record<DraftField, string> = {
  id: "Provider ID",
  display_name: "Display name",
  auth_mode: "Auth mode",
  protocol: "Protocol",
  api_key_env: "API key env var",
  base_url: "Base URL",
  burn_policy: "Burn policy",
  weekly_cap_pct: "Weekly cap %",
  five_hour_cap_pct: "5-hour cap %",
};

/// Fields typed as free text (the rest are closed choices).
export const TEXT_FIELDS: DraftField[] = ["id", "display_name", "api_key_env", "base_url", "weekly_cap_pct", "five_hour_cap_pct"];

// Limits mirror providers.rs.
const MAX_ID_CHARS = 64;
const MAX_URL_CHARS = 512;
const MAX_DISPLAY_NAME_CHARS = 80;
const MAX_CAP_PCT = 100;
const CAP_DECIMALS = 4;
const PROVIDER_ID = new RegExp(`^[a-z0-9][a-z0-9_-]{0,${MAX_ID_CHARS - 1}}$`);
const LOOPBACK_HOSTS = ["127.0.0.1", "localhost", "[::1]"];
const UNSPECIFIED_HOSTS = ["0.0.0.0", "[::]"];

export function emptyDraft(): ProviderDraft {
  return {
    id: "",
    display_name: "",
    auth_mode: "byok",
    protocol: "openai",
    api_key_env: "",
    base_url: "",
    burn_policy: "task_aligned",
    weekly_cap_pct: "",
    five_hour_cap_pct: "",
  };
}

// ---------------------------------------------------------------------------------------------- secret guard

/// Credential shapes anywhere in a value (providers.rs `looks_like_raw_secret`, non-strict part).
const RAW_SECRET_PATTERNS: RegExp[] = [
  /(?<![A-Za-z0-9])sk-[A-Za-z0-9_-]{12,}/,
  /(?<![A-Za-z0-9])AIza[A-Za-z0-9_-]{16,}/,
  /(?<![A-Za-z0-9])GOCSPX-[A-Za-z0-9_-]{16,}/,
  /\b(?:AKIA|ASIA)[A-Z0-9]{16}(?![A-Za-z0-9_])/,
  /\bgh[pousr]_[A-Za-z0-9]{20,}/,
  /(?<![A-Za-z0-9])github_pat_\w{20,}/,
  /(?<![A-Za-z0-9])xox[abprs]-[A-Za-z0-9-]{10,}/,
  /\b[sr]k_(?:live|test)_[A-Za-z0-9]{12,}/,
  /(?<![A-Za-z0-9])whsec_[A-Za-z0-9]{16,}/,
  /(?<![A-Za-z0-9])(?:hf_|gsk_|pplx-|xai-|r8_|csk-)[A-Za-z0-9]{16,}/,
  /\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{8,}/,
  /-----BEGIN [A-Z ]*PRIVATE KEY/,
  /^\s*(?:bearer|basic)\s+\S/i,
  /\b[A-Z][A-Z0-9_]{0,127}=\S/,
  /(?:^|[^A-Za-z0-9])(?:api[_-]?key|key|secret[_-]?key|secret|token|password|passwd|private[_-]?key|authorization)[ \t]*=[ \t]*\S/i,
];

/// Prefixes that mark a key even when short, checked only in env-var-name fields (the strict part).
const STRICT_ENV_FIELD_PATTERNS: RegExp[] = [
  /^(?:sk-|sk_|rk-|rk_)[A-Za-z0-9_-]{3,}/,
  /^AIza[A-Za-z0-9_-]{4,}/,
  /^GOCSPX-[A-Za-z0-9_-]{4,}/,
  /^(?:gh[pousr]_|github_pat_)\w{4,}/,
  /^xox[abprs]-[A-Za-z0-9-]{4,}/,
  /^(?:hf_|gsk_|r8_|whsec_|pplx-|xai-|csk-)[A-Za-z0-9_-]{4,}/,
  /^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+/,
  /^bearer\b/i,
  /=/,
];

/// True when a value looks like a raw API key, token, auth header or `NAME=value` assignment. `strictEnvField`
/// adds short key prefixes and any `=`, for fields that must hold an environment variable *name* only.
export function looksLikeRawSecret(value: string, strictEnvField = false): boolean {
  if (RAW_SECRET_PATTERNS.some((p) => p.test(value))) return true;
  return strictEnvField && STRICT_ENV_FIELD_PATTERNS.some((p) => p.test(value.trim()));
}

/// Machine-local filesystem paths, which never belong in a shareable snippet.
const LOCAL_PATH_PATTERNS: RegExp[] = [/\\/, /(?:^|[\s"'(])[A-Za-z]:[\\/]/, /(?:^|[\s"'(])~[\\/]/, /(?:^|[\s"'(])\/(?:Users|home|root|tmp|var|etc|mnt|opt)\//i, /\bfile:/i];

export function looksLikeLocalPath(value: string): boolean {
  return LOCAL_PATH_PATTERNS.some((p) => p.test(value));
}

/// Free-text fields where a pasted secret is scrubbed before it is stored (strict for the env-var-name field).
export function secretGuardFor(field: DraftField): ((value: string) => boolean) | null {
  if (field === "api_key_env") return (v) => looksLikeRawSecret(v, true);
  if (TEXT_FIELDS.includes(field)) return (v) => looksLikeRawSecret(v, false);
  return null;
}

// ---------------------------------------------------------------------------------------------- field rules

function err(field: DraftField, code: string, message: string): DraftError {
  return { field, code, message };
}

function hasControlChars(v: string): boolean {
  return [...v].some((c) => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127);
}

function validateApiKeyEnv(d: ProviderDraft, errors: DraftError[]): string | null {
  const raw = d.api_key_env.trim();
  if (raw === "") {
    if (d.auth_mode === "byok") {
      errors.push(err("api_key_env", "missing_api_key_env", "Bring-your-own-key providers need the name of the environment variable that holds the key."));
    }
    return null;
  }
  if (looksLikeRawSecret(raw, true)) {
    errors.push(err("api_key_env", "embedded_secret", "This looks like a raw API key. Enter only the environment variable name, never the key."));
    return null;
  }
  if (d.auth_mode === "byo_sub") {
    errors.push(err("api_key_env", "unexpected_api_key_env", "Subscription providers sign in through their own app; leave the key variable empty."));
    return null;
  }
  if (!ENV_NAME.test(raw)) {
    errors.push(err("api_key_env", "invalid_api_key_env", "Use an uppercase environment variable name like PROVIDER_API_KEY."));
    return null;
  }
  return raw;
}

function validateBaseUrl(d: ProviderDraft, errors: DraftError[]): string | null {
  const raw = d.base_url.trim();
  const fail = (code: string, message: string) => {
    errors.push(err("base_url", code, message));
    return null;
  };
  if (raw === "") {
    return d.auth_mode === "local" ? fail("missing_base_url", "Local providers need a loopback base URL, such as http://127.0.0.1:1234/v1.") : null;
  }
  if (looksLikeRawSecret(raw)) return fail("embedded_secret", "Remove the key or credential from the base URL.");
  if (raw.length > MAX_URL_CHARS || hasControlChars(raw) || /\s|\\/.test(raw)) {
    return fail("invalid_base_url", "Enter a single URL with no spaces or backslashes.");
  }
  if (raw.includes("?") || raw.includes("#")) return fail("invalid_base_url", "The base URL must not include a query string or fragment.");
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return fail("invalid_base_url", "Enter a full URL that starts with https:// and names a host.");
  }
  if (url.username !== "" || url.password !== "") return fail("embedded_secret", "Remove the user name or password from the base URL.");
  const scheme = url.protocol.replace(/:$/, "");
  if (scheme !== "http" && scheme !== "https") return fail("invalid_base_url", "The base URL must use https:// (or http:// on loopback for local).");
  const host = url.hostname.toLowerCase();
  if (host === "") return fail("invalid_base_url", "The base URL must include a host.");
  if (UNSPECIFIED_HOSTS.includes(host)) return fail("invalid_base_url", "The base URL must not use an unspecified bind address.");
  if (d.auth_mode === "local") {
    if (!LOOPBACK_HOSTS.includes(host)) return fail("invalid_base_url", "Local endpoints must be on 127.0.0.1, localhost or [::1].");
  } else if (scheme !== "https") {
    return fail("invalid_base_url", "Remote provider base URLs must use https:// (plain http is allowed on loopback only).");
  }
  // Re-serialize from parsed parts: no trailing junk survives, and the output is stable for the same input.
  const path = url.pathname === "/" && !raw.endsWith("/") ? "" : url.pathname;
  return `${scheme}://${url.host}${path}`;
}

function validateCap(field: "weekly_cap_pct" | "five_hour_cap_pct", raw: string, errors: DraftError[]): number | null {
  const t = raw.trim();
  if (t === "") return null;
  const n = /^\d+(?:\.\d+)?$/.test(t) ? Number(t) : Number.NaN;
  const rounded = Math.round(n * 10 ** CAP_DECIMALS) / 10 ** CAP_DECIMALS;
  if (!Number.isFinite(n) || n <= 0 || n > MAX_CAP_PCT || rounded <= 0) {
    errors.push(err(field, "invalid_cap_value", `${FIELD_LABEL[field]} must be a number above 0 and at most ${MAX_CAP_PCT}, or blank for no cap.`));
    return null;
  }
  return rounded;
}

function validateDisplayName(raw: string, errors: DraftError[]): string | null {
  const t = raw.trim();
  if (t === "") return null;
  if (looksLikeRawSecret(t)) {
    errors.push(err("display_name", "embedded_secret", "The display name looks like it contains a key; use a plain name."));
  } else if (looksLikeLocalPath(t)) {
    errors.push(err("display_name", "local_path", "The display name must not contain a file path."));
  } else if (t.length > MAX_DISPLAY_NAME_CHARS || hasControlChars(t)) {
    errors.push(err("display_name", "invalid_display_name", `Use a plain name of at most ${MAX_DISPLAY_NAME_CHARS} characters.`));
  } else {
    return t;
  }
  return null;
}

export interface DraftResult {
  errors: DraftError[];
  /// Present only when `errors` is empty.
  entry: ValidatedProvider | null;
}

/// Validate one draft. Fail-closed: any error means no entry.
export function validateDraft(d: ProviderDraft): DraftResult {
  const errors: DraftError[] = [];
  const id = d.id.trim();
  if (id === "") errors.push(err("id", "missing_id", "Give the provider an ID, such as my-openai."));
  else if (looksLikeRawSecret(id, true)) errors.push(err("id", "embedded_secret", "The provider ID looks like a key; use a short name."));
  else if (!PROVIDER_ID.test(id)) errors.push(err("id", "invalid_id", `Use lowercase letters, digits, - or _ (at most ${MAX_ID_CHARS} characters).`));
  if (!EDITOR_AUTH_MODES.includes(d.auth_mode)) errors.push(err("auth_mode", "invalid_auth_mode", "Choose an auth mode."));
  if (!EDITOR_PROTOCOLS.includes(d.protocol)) errors.push(err("protocol", "invalid_protocol", "Choose a protocol."));
  else if (d.protocol === "cli" && d.auth_mode !== "byo_sub") {
    errors.push(err("protocol", "invalid_protocol", "The subscription CLI protocol is only for bring-your-own-subscription providers."));
  }
  if (!EDITOR_BURN_POLICIES.includes(d.burn_policy)) errors.push(err("burn_policy", "invalid_burn_policy", "Choose a burn policy."));
  const display_name = validateDisplayName(d.display_name, errors);
  const api_key_env = validateApiKeyEnv(d, errors);
  const base_url = validateBaseUrl(d, errors);
  const weekly_pct = validateCap("weekly_cap_pct", d.weekly_cap_pct, errors);
  const five_hour_pct = validateCap("five_hour_cap_pct", d.five_hour_cap_pct, errors);
  if (errors.length > 0) return { errors, entry: null };
  return {
    errors,
    entry: {
      id, display_name, auth_mode: AUTH_MODE_CONFIG[d.auth_mode], protocol: d.protocol, base_url, api_key_env,
      burn_model_policy: d.burn_policy, weekly_pct, five_hour_pct,
    },
  };
}

export interface ConfigValidation {
  results: DraftResult[];
  errorCount: number;
  /// The snippet, or null when any entry is invalid (or the redaction check refused it).
  preview: string | null;
}

/// Validate every draft, flag duplicate IDs, and build the preview only when all pass.
export function validateConfig(drafts: ProviderDraft[]): ConfigValidation {
  const results = drafts.map(validateDraft);
  const seen = new Map<string, number>();
  drafts.forEach((d, i) => {
    const id = d.id.trim();
    if (id === "") return;
    if (seen.has(id)) {
      results[i] = { errors: [...results[i].errors, err("id", "duplicate_id", "Another provider already uses this ID.")], entry: null };
    } else {
      seen.set(id, i);
    }
  });
  const errorCount = results.reduce((n, r) => n + r.errors.length, 0);
  const entries = results.map((r) => r.entry).filter((e): e is ValidatedProvider => e !== null);
  const preview = errorCount === 0 && entries.length > 0 ? buildPreview(entries) : null;
  return { results, errorCount, preview };
}

// ---------------------------------------------------------------------------------------------- preview

/// One config.json provider object with a fixed key order and nulls omitted.
function configObject(e: ValidatedProvider): Record<string, unknown> {
  const out: Record<string, unknown> = { schema_version: PROVIDERS_SCHEMA_VERSION, enabled: true };
  if (e.display_name !== null) out.display_name = e.display_name;
  out.auth_mode = e.auth_mode;
  out.protocol = e.protocol;
  if (e.base_url !== null) out.base_url = e.base_url;
  if (e.api_key_env !== null) out.api_key_env = e.api_key_env;
  out.burn_model_policy = e.burn_model_policy;
  const caps: Record<string, number> = {};
  if (e.weekly_pct !== null) caps.weekly_pct = e.weekly_pct;
  if (e.five_hour_pct !== null) caps.five_hour_pct = e.five_hour_pct;
  if (Object.keys(caps).length > 0) out.caps = caps;
  return out;
}

/// The `providers` block for config.json, sorted by ID. Returns null (fail-closed) if, despite validation, the
/// text would carry anything secret-shaped or a local path.
export function buildPreview(entries: ValidatedProvider[]): string | null {
  const providers: Record<string, unknown> = {};
  for (const e of [...entries].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))) {
    const rawStrings = [e.id, e.display_name, e.base_url, e.api_key_env].filter((v): v is string => v !== null);
    if (rawStrings.some((v) => looksLikeRawSecret(v) || looksLikeLocalPath(v))) return null;
    providers[e.id] = configObject(e);
  }
  const text = JSON.stringify({ providers }, null, 2);
  return looksLikeRawSecret(text) ? null : text;
}

// ---------------------------------------------------------------------------------------------- editor state

export interface EditorState {
  drafts: ProviderDraft[];
  /// Fields whose last input was discarded as a raw secret, keyed `${index}:${field}`.
  rejected: string[];
}

export type EditorAction =
  | { type: "add" }
  | { type: "remove"; index: number }
  | { type: "edit"; index: number; field: DraftField; value: string }
  | { type: "dismiss" };

export function rejectionKey(index: number, field: DraftField): string {
  return `${index}:${field}`;
}

/// Editor reducer. A pasted raw secret is never stored: the field is cleared and the rejection recorded.
export function editorReducer(state: EditorState, action: EditorAction): EditorState {
  switch (action.type) {
    case "add":
      return { ...state, drafts: [...state.drafts, emptyDraft()] };
    case "remove": {
      // Indexes shift after the removed row, so stale rejection keys are dropped rather than remapped.
      return { drafts: state.drafts.filter((_, i) => i !== action.index), rejected: [] };
    }
    case "dismiss":
      return { ...state, rejected: [] };
    case "edit": {
      const current = state.drafts[action.index];
      if (!current) return state;
      const key = rejectionKey(action.index, action.field);
      const others = state.rejected.filter((k) => k !== key);
      const guard = secretGuardFor(action.field);
      const isSecret = guard !== null && guard(action.value);
      const drafts = state.drafts.slice();
      drafts[action.index] = { ...current, [action.field]: isSecret ? "" : action.value } as ProviderDraft;
      return { drafts, rejected: isSecret ? [...others, key] : others };
    }
  }
}
