/**
 * Provider-Agnostic External Connectors UI model.
 *
 * Pure types, provider catalog, env-var & URL validation, reducer, payload
 * redaction preview, and secret-safe persistence. No React, no network I/O,
 * and zero hardcoded external URLs.
 */

export type ConnectorKind = "notification_sink" | "work_tracker";

export type ConnectorProviderId =
  | "slack"
  | "discord"
  | "telegram"
  | "generic_webhook"
  | "jira"
  | "linear"
  | "github_issues";

export type ConnectorFilter = "all" | ConnectorKind;

export interface ConnectorProviderSpec {
  readonly id: ConnectorProviderId;
  readonly name: string;
  readonly kind: ConnectorKind;
  readonly description: string;
  readonly targetLabel: string;
  readonly targetPlaceholder: string;
  readonly suggestedEnvVar: string;
  readonly supportsEndpointUrl: boolean;
  readonly endpointPlaceholder: string;
}

export const CONNECTOR_PROVIDERS: readonly ConnectorProviderSpec[] = [
  {
    id: "slack",
    name: "Slack",
    kind: "notification_sink",
    description: "Post redacted fleet alerts and approval prompts to a Slack channel.",
    targetLabel: "Channel",
    targetPlaceholder: "#fleet-alerts",
    suggestedEnvVar: "FW_SLACK_WEBHOOK_ENV",
    supportsEndpointUrl: true,
    endpointPlaceholder: "relay.example.internal/slack (optional; keep webhook URL in env var)",
  },
  {
    id: "discord",
    name: "Discord",
    kind: "notification_sink",
    description: "Send redacted status notifications to a Discord webhook channel.",
    targetLabel: "Channel",
    targetPlaceholder: "#ops-feed",
    suggestedEnvVar: "FW_DISCORD_WEBHOOK_ENV",
    supportsEndpointUrl: true,
    endpointPlaceholder: "relay.example.internal/discord (optional; keep webhook URL in env var)",
  },
  {
    id: "telegram",
    name: "Telegram",
    kind: "notification_sink",
    description: "Deliver concise operator alerts to a Telegram chat via bot env token.",
    targetLabel: "Chat ID",
    targetPlaceholder: "-1001234567890",
    suggestedEnvVar: "FW_TELEGRAM_BOT_ENV",
    supportsEndpointUrl: false,
    endpointPlaceholder: "",
  },
  {
    id: "generic_webhook",
    name: "Generic Webhook",
    kind: "notification_sink",
    description: "Dispatch signed, redacted JSON events to any HTTPS or loopback receiver.",
    targetLabel: "Route Label",
    targetPlaceholder: "oncall-receiver",
    suggestedEnvVar: "FW_WEBHOOK_SIGNING_ENV",
    supportsEndpointUrl: true,
    endpointPlaceholder: "http://127.0.0.1:8787/hook or HTTPS host",
  },
  {
    id: "jira",
    name: "Jira",
    kind: "work_tracker",
    description: "Sync issue metadata and status transitions from a Jira project.",
    targetLabel: "Project Key",
    targetPlaceholder: "OPS",
    suggestedEnvVar: "FW_JIRA_AUTH_ENV",
    supportsEndpointUrl: true,
    endpointPlaceholder: "org.example.internal/rest/api/3",
  },
  {
    id: "linear",
    name: "Linear",
    kind: "work_tracker",
    description: "Pull work queue items and cycle updates from a Linear team.",
    targetLabel: "Team Key",
    targetPlaceholder: "ENG",
    suggestedEnvVar: "FW_LINEAR_AUTH_ENV",
    supportsEndpointUrl: false,
    endpointPlaceholder: "",
  },
  {
    id: "github_issues",
    name: "GitHub Issues",
    kind: "work_tracker",
    description: "Track issues and milestones from a repository without storing raw tokens.",
    targetLabel: "Owner / Repo",
    targetPlaceholder: "org/repo",
    suggestedEnvVar: "FW_GITHUB_ISSUES_ENV",
    supportsEndpointUrl: true,
    endpointPlaceholder: "ghe.example.internal/api/v3 (optional)",
  },
] as const;

export const PROVIDER_BY_ID: Readonly<Record<ConnectorProviderId, ConnectorProviderSpec>> =
  Object.fromEntries(CONNECTOR_PROVIDERS.map((p) => [p.id, p])) as Record<
    ConnectorProviderId,
    ConnectorProviderSpec
  >;

export interface ConnectorConfig {
  id: string;
  providerId: ConnectorProviderId;
  kind: ConnectorKind;
  builtin: boolean;
  label: string;
  /** Always disabled by default; enabling requires a valid env var name. */
  enabled: boolean;
  /** Always true by default; human approval gate before dispatch or sync. */
  requireHumanApproval: boolean;
  /** Locked true: payloads are always redacted before leaving the host. */
  readonly redactPayloads: true;
  /** Environment variable NAME only (never a raw secret value). */
  credentialEnv: string;
  /** Provider-agnostic target (channel, chat ID, project key, team key, or owner/repo). */
  target: string;
  /** Optional HTTPS or loopback endpoint URL without query, fragment, or userinfo. */
  endpointUrl: string;
}

export interface PersistedConnectorEntry {
  id: string;
  providerId: ConnectorProviderId;
  kind: ConnectorKind;
  builtin: boolean;
  label: string;
  enabled: boolean;
  requireHumanApproval: boolean;
  redactPayloads: true;
  credentialEnv: string;
  target: string;
  endpointUrl: string;
}

export interface PersistedConnectorsConfig {
  schemaVersion: 1;
  connectors: PersistedConnectorEntry[];
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export const CONNECTORS_STORAGE_KEY = "fw_desktop_connectors_v1";
export const MAX_LABEL_CHARS = 80;
export const MAX_TARGET_CHARS = 120;
export const MAX_URL_CHARS = 240;
export const MAX_CONNECTORS = 32;
export const REDACTED_MARKER = "<redacted>";

// ------------------------------------------------------------------ validation

export type Validation = { ok: true } | { ok: false; error: string };
const ok: Validation = { ok: true };
const fail = (error: string): { ok: false; error: string } => ({ ok: false, error });

const ENV_VAR_NAME_RE = /^[A-Z][A-Z0-9_]{1,127}$/;
const HEX_32_RE = /(?:^|[^0-9a-fA-F])[0-9a-fA-F]{32,}(?:$|[^0-9a-fA-F])/;
const URL_USERINFO_RE = /[a-z][a-z0-9+.-]*:\/\/[^\s/?#@]+@/i;

const RAW_SECRET_PATTERNS: readonly RegExp[] = [
  /(?:^|[^A-Za-z0-9_])sk-(?:ant-|proj-|or-v1-|svcacct-|admin-)?[A-Za-z0-9_-]{6,}/i,
  /(?:^|[^A-Za-z0-9_])(?:gh[pousr]_[A-Za-z0-9]{8,}|github_pat_[A-Za-z0-9_]{8,})/,
  /(?:^|[^A-Za-z0-9_])(?:AKIA|ASIA)[0-9A-Z]{16}(?:$|[^A-Za-z0-9_])/,
  /(?:^|\s)(?:bearer|basic)\s+\S+/i,
  /(?:^|[^A-Za-z0-9_])AIza[0-9A-Za-z_-]{16,}/,
  /(?:^|[^A-Za-z0-9_])xox[abprs]-[A-Za-z0-9-]{8,}/,
  /(?:^|[^A-Za-z0-9_])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}/,
  /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/,
  /https?:\/\/[^\s/?#]+\/services\/[^\s/?#]+/i,
  /https?:\/\/[^\s/?#]+\/api\/(?:v\d+\/)?webhooks\/[^\s/?#]+/i,
  /https?:\/\/[^\s/?#]+\/bot\d+:[^\s/?#]+/i,
  HEX_32_RE,
];

const UNSPECIFIED_HOSTS = new Set<string>(["0.0.0.0", "[::]", "::", "[::ffff:0:0]", "::ffff:0:0"]);

// eslint-disable-next-line no-control-regex
const ASCII_CONTROL_RE = /[\u0000-\u001f\u007f]/;

const CREDENTIAL_WEBHOOK_PATH_PATTERNS: readonly RegExp[] = [
  /\/services(?:\/|$)/i,
  /\/api\/(?:v\d+\/)?webhooks(?:\/|$)/i,
  /\/bot\d+:[^/]+/i,
];

function isOpaqueTokenSegment(segment: string): boolean {
  if (segment.length < 20) return false;
  const hasLower = /[a-z]/.test(segment);
  const hasUpper = /[A-Z]/.test(segment);
  const hasDigit = /[0-9]/.test(segment);
  const classCount = Number(hasLower) + Number(hasUpper) + Number(hasDigit);
  if (classCount >= 2) return true;
  return /^[A-Za-z0-9]{20,}$/.test(segment);
}

/**
 * Extracts the raw pre-normalization path substring from a URL string
 * (everything after `scheme://authority`, before `?` or `#`). If `raw` does not
 * contain `://`, returns `raw` up to `?`/`#`.
 */
function extractRawUrlPath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  const schemeEnd = trimmed.indexOf("://");
  if (schemeEnd === -1) {
    return trimmed.split(/[?#]/, 1)[0] ?? "";
  }
  const afterScheme = trimmed.slice(schemeEnd + 3);
  const pathStart = afterScheme.search(/[/?#\\]/);
  if (pathStart === -1) return "";
  const rest = afterScheme.slice(pathStart);
  if (rest.startsWith("?") || rest.startsWith("#")) return "";
  return rest.split(/[?#]/, 1)[0] ?? "";
}

/**
 * Returns true if a URL path contains any dot-segment (`.` or `..`), including
 * percent-encoded forms (`%2e`, `%2e%2e`) or backslash-delimited segments.
 */
function hasDotPathSegment(rawPath: string): boolean {
  if (!rawPath) return false;
  for (const seg of rawPath.split(/[\\/]/)) {
    if (!seg) continue;
    if (seg === "." || seg === "..") return true;
    try {
      const decoded = decodeURIComponent(seg);
      if (decoded === "." || decoded === "..") return true;
    } catch {
      // Ignore malformed percent-encoding.
    }
  }
  return false;
}

/**
 * Returns true if a URL or pathname contains a known credential-bearing webhook
 * path (Slack `/services/...`, Discord `/api/webhooks/...`, Telegram `/bot<id>:<token>`)
 * or any path segment with a high-entropy/long opaque token (>= 20 chars).
 * Inspects both the raw pre-normalization path substring and the parsed `URL.pathname`.
 */
export function hasCredentialBearingWebhookPath(rawOrUrl: string | URL): boolean {
  const basePaths: string[] = [];
  if (rawOrUrl instanceof URL) {
    basePaths.push(rawOrUrl.pathname);
  } else {
    const trimmed = rawOrUrl.trim();
    if (!trimmed) return false;
    const rawPath = extractRawUrlPath(trimmed);
    if (rawPath) {
      basePaths.push(rawPath);
      const slashNormalized = rawPath.replace(/\\/g, "/");
      if (slashNormalized !== rawPath) basePaths.push(slashNormalized);
    }
    try {
      const parsedPath = new URL(trimmed).pathname;
      if (!basePaths.includes(parsedPath)) {
        basePaths.push(parsedPath);
      }
    } catch {
      // Raw path already captured above.
    }
  }

  const candidates: string[] = [];
  for (const p of basePaths) {
    if (!candidates.includes(p)) candidates.push(p);
    try {
      const decoded = decodeURIComponent(p);
      if (!candidates.includes(decoded)) candidates.push(decoded);
    } catch {
      // Ignore malformed percent-encoding; raw pathname is still inspected.
    }
  }

  for (const path of candidates) {
    if (CREDENTIAL_WEBHOOK_PATH_PATTERNS.some((re) => re.test(path))) {
      return true;
    }
    for (const seg of path.split(/[\\/]/)) {
      if (!seg) continue;
      if (isOpaqueTokenSegment(seg)) return true;
      try {
        const decodedSeg = decodeURIComponent(seg);
        if (decodedSeg !== seg && isOpaqueTokenSegment(decodedSeg)) return true;
      } catch {
        // Ignore malformed percent-encoding.
      }
    }
  }

  return false;
}

const STRICT_ENV_SECRET_PATTERNS: readonly RegExp[] = [
  /^sk[-_]/i,
  /^gh[pousr]_/i,
  /^github_pat_/i,
  /^(?:AKIA|ASIA)[0-9A-Z]{4,}/,
  /^bearer\b/i,
  /^AIza[0-9A-Za-z_-]{4,}/,
  /^xox[abprs]-/i,
  /^eyJ[A-Za-z0-9_-]+\./,
];

/**
 * Returns true if `value` looks like raw credential material (API keys, tokens,
 * AWS access keys, Bearer headers, 32+ hex keys, private keys, or URL userinfo).
 */
export function looksLikeRawSecret(value: string, strictEnvField = false): boolean {
  if (!value) return false;
  if (RAW_SECRET_PATTERNS.some((re) => re.test(value))) return true;
  if (URL_USERINFO_RE.test(value)) return true;
  if (strictEnvField) {
    const trimmed = value.trim();
    if (trimmed.includes("=")) return true;
    if (STRICT_ENV_SECRET_PATTERNS.some((re) => re.test(trimmed))) return true;
  }
  return false;
}

/**
 * Validates that a credential reference is strictly an environment variable name,
 * never a raw secret, URL, query string, or assignment.
 */
export function validateEnvVarName(raw: string, allowEmpty = false): Validation {
  const trimmed = raw.trim();
  if (!trimmed) {
    return allowEmpty ? ok : fail("Environment variable name is required.");
  }
  if (trimmed.includes("?") || trimmed.includes("#")) {
    return fail("Credential field must be an env var name, not a URL with query or fragment.");
  }
  if (trimmed.includes("://") || trimmed.includes("@")) {
    return fail("Credential field must be an env var name, not a URL or credential.");
  }
  if (looksLikeRawSecret(trimmed, true)) {
    return fail("Raw secrets are forbidden. Enter an environment variable name only (e.g. FW_SLACK_WEBHOOK_ENV).");
  }
  if (!ENV_VAR_NAME_RE.test(trimmed)) {
    return fail("Use an uppercase environment variable name (A-Z, 0-9, _, starting with A-Z, 2-128 chars).");
  }
  return ok;
}

const LOOPBACK_HOSTS: ReadonlySet<string> = new Set(["localhost", "127.0.0.1", "[::1]"]);

/**
 * The daemon's `parse_authority`: an ASCII name of letters, digits, '-' and '.', or a bracketed IPv6 literal,
 * then an optional decimal port from 1 to 65535. Non-ASCII (IDN) hosts are refused rather than punycoded.
 */
function daemonAuthorityOk(authority: string): boolean {
  let rest: string;
  if (authority.startsWith("[")) {
    const close = authority.indexOf("]");
    if (close < 0 || !/^[0-9A-Fa-f:.]+$/.test(authority.slice(1, close))) return false;
    try {
      new URL(`http://${authority.slice(0, close + 1)}`);
    } catch {
      return false;
    }
    rest = authority.slice(close + 1);
  } else {
    const colon = authority.indexOf(":");
    const name = colon < 0 ? authority : authority.slice(0, colon);
    if (!/^[A-Za-z0-9.-]+$/.test(name)) return false;
    rest = colon < 0 ? "" : authority.slice(colon);
  }
  if (rest === "") return true;
  const port = /^:([0-9]{1,5})$/.exec(rest);
  if (!port) return false;
  const n = Number(port[1]);
  return n >= 1 && n <= 65535;
}

/**
 * Validates an optional endpoint URL: lowercase `https://`, or lowercase `http://` for loopback only, with an
 * ASCII host and an optional port from 1 to 65535, exactly as the daemon checks it. It also rejects
 * ASCII control characters (`[\u0000-\u001f\u007f]`, including `\t`, `\r`, `\n`), whitespace, '@', backslashes,
 * unspecified/wildcard bind hosts (`0.0.0.0`, `[::]`, `::`), query strings (`?`),
 * fragments (`#`), userinfo (`user:pass@`), dot-segments (`.` / `..`), raw
 * secrets, and credential-bearing webhook URL paths (checked on both raw
 * pre-normalization path and parsed `URL.pathname`).
 */
export function validateEndpointUrl(raw: string): Validation {
  if (ASCII_CONTROL_RE.test(raw)) {
    return fail("Endpoint URL must not contain ASCII control characters (including tabs or newlines).");
  }
  const trimmed = raw.trim();
  if (!trimmed) return ok;
  if (trimmed.length > MAX_URL_CHARS) {
    return fail(`Endpoint URL exceeds ${MAX_URL_CHARS} characters.`);
  }
  if (trimmed.includes("?") || trimmed.includes("#")) {
    return fail("Endpoint URL must not contain query strings (?) or fragments (#).");
  }
  if (URL_USERINFO_RE.test(trimmed)) {
    return fail("Endpoint URL must not contain embedded credentials or raw secrets.");
  }
  // Mirrors the daemon's connector endpoint check (connectors_routes.rs `endpoint_url`): the raw text, before
  // the browser URL parser lowercases the scheme or punycodes the host, must already be acceptable to it.
  if (/[@\\\s]/.test(trimmed)) {
    return fail("Endpoint URL must not contain '@', backslashes or whitespace.");
  }
  const rawUrl = /^(https|http):\/\/([^/]*)/.exec(trimmed);
  if (!rawUrl) {
    return fail("Endpoint URL must start with lowercase https:// (or http:// for localhost / 127.0.0.1).");
  }
  if (!daemonAuthorityOk(rawUrl[2])) {
    return fail("Endpoint URL host must be an ASCII host name or IP address, with an optional port from 1 to 65535.");
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return fail("Endpoint URL must be a valid HTTPS or localhost URL.");
  }
  if (parsed.username || parsed.password || parsed.search || parsed.hash) {
    return fail("Endpoint URL must not contain credentials, query strings, or fragments.");
  }
  const host = parsed.hostname.toLowerCase();
  if (!host) {
    return fail("Endpoint URL must include a hostname.");
  }
  if (UNSPECIFIED_HOSTS.has(host)) {
    return fail("Endpoint URL must not use an unspecified or wildcard bind host (0.0.0.0 or [::]).");
  }
  const rawPath = extractRawUrlPath(trimmed);
  if (hasCredentialBearingWebhookPath(rawPath) || hasCredentialBearingWebhookPath(parsed.pathname)) {
    return fail(
      "Endpoint URL must not contain a secret-bearing webhook path or token; put secret-bearing webhook URLs in an environment variable and enter its name in the Credential Env Var field instead.",
    );
  }
  if (hasDotPathSegment(rawPath) || hasDotPathSegment(parsed.pathname)) {
    return fail("Endpoint URL must not contain dot-segments ('.' or '..') in its path.");
  }
  if (looksLikeRawSecret(trimmed, false)) {
    return fail("Endpoint URL must not contain embedded credentials or raw secrets.");
  }
  if (rawUrl[1] === "https" && parsed.protocol === "https:") {
    return ok;
  }
  const rawHost = rawUrl[2].startsWith("[") ? rawUrl[2].slice(0, rawUrl[2].indexOf("]") + 1) : rawUrl[2].split(":")[0];
  if (
    rawUrl[1] === "http" &&
    parsed.protocol === "http:" &&
    LOOPBACK_HOSTS.has(rawHost.toLowerCase()) &&
    (host === "localhost" || host === "127.0.0.1" || host === "[::1]")
  ) {
    return ok;
  }
  return fail("Endpoint URL must use HTTPS (or HTTP only for localhost / 127.0.0.1).");
}

export function validateTextField(raw: string, fieldName: string, maxChars: number, required = false): Validation {
  const trimmed = raw.trim();
  if (!trimmed) {
    return required ? fail(`${fieldName} is required.`) : ok;
  }
  if (trimmed.length > maxChars) {
    return fail(`${fieldName} exceeds ${maxChars} characters.`);
  }
  if (looksLikeRawSecret(trimmed, false)) {
    return fail(`${fieldName} must not contain raw secrets or credentials.`);
  }
  return ok;
}

// ------------------------------------------------------------------- defaults

export function createDefaultConnectors(): ConnectorConfig[] {
  return CONNECTOR_PROVIDERS.map((spec) => ({
    id: `builtin-${spec.id}`,
    providerId: spec.id,
    kind: spec.kind,
    builtin: true,
    label: spec.name,
    enabled: false,
    requireHumanApproval: true,
    redactPayloads: true,
    credentialEnv: "",
    target: "",
    endpointUrl: "",
  }));
}

export function cloneConnectors(items: readonly ConnectorConfig[]): ConnectorConfig[] {
  return items.map((c) => ({
    ...c,
    redactPayloads: true,
  }));
}

// -------------------------------------------------------------------- reducer

export interface CustomConnectorDraft {
  providerId: ConnectorProviderId;
  label: string;
  credentialEnv: string;
  target: string;
  endpointUrl: string;
}

export type ConnectorPatch = Partial<
  Pick<ConnectorConfig, "label" | "enabled" | "requireHumanApproval" | "credentialEnv" | "target" | "endpointUrl">
> & {
  /** Accepted in type only so callers attempting to disable redaction are safely clamped to true. */
  redactPayloads?: boolean;
};

export interface ConnectorsState {
  baseline: ConnectorConfig[];
  draft: ConnectorConfig[];
  expandedId: string | null;
  filter: ConnectorFilter;
  error: string | null;
}

export type ConnectorsAction =
  | { type: "patch"; id: string; patch: ConnectorPatch }
  | { type: "toggleExpand"; id: string }
  | { type: "setFilter"; filter: ConnectorFilter }
  | { type: "addCustom"; draft: CustomConnectorDraft }
  | { type: "removeCustom"; id: string }
  | { type: "apply" }
  /** The host confirmed these connectors: they become the baseline, and later edits stay unsaved. */
  | { type: "applied"; connectors: readonly ConnectorConfig[] }
  | { type: "discard" }
  | { type: "resetDefaults" }
  | { type: "clearError" };

export function createInitialState(initial?: readonly ConnectorConfig[]): ConnectorsState {
  const seed = initial && initial.length > 0 ? cloneConnectors(initial) : createDefaultConnectors();
  return {
    baseline: cloneConnectors(seed),
    draft: cloneConnectors(seed),
    expandedId: null,
    filter: "all",
    error: null,
  };
}

export function connectorsEqual(a: readonly ConnectorConfig[], b: readonly ConnectorConfig[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (
      x.id !== y.id ||
      x.providerId !== y.providerId ||
      x.kind !== y.kind ||
      x.builtin !== y.builtin ||
      x.label !== y.label ||
      x.enabled !== y.enabled ||
      x.requireHumanApproval !== y.requireHumanApproval ||
      x.redactPayloads !== y.redactPayloads ||
      x.credentialEnv !== y.credentialEnv ||
      x.target !== y.target ||
      x.endpointUrl !== y.endpointUrl
    ) {
      return false;
    }
  }
  return true;
}

export function stateIsDirty(state: ConnectorsState): boolean {
  return !connectorsEqual(state.baseline, state.draft);
}

export function countEnabledConnectors(items: readonly ConnectorConfig[]): number {
  return items.filter((c) => c.enabled).length;
}

export function filterConnectorsByKind(
  items: readonly ConnectorConfig[],
  filter: ConnectorFilter,
): ConnectorConfig[] {
  if (filter === "all") return [...items];
  return items.filter((c) => c.kind === filter);
}

function slugify(text: string): string {
  return text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32) || "connector";
}

export function buildCustomConnector(
  draft: CustomConnectorDraft,
  existing: readonly ConnectorConfig[],
): { ok: true; connector: ConnectorConfig } | { ok: false; error: string } {
  if (existing.length >= MAX_CONNECTORS) {
    return fail(`Maximum of ${MAX_CONNECTORS} connectors reached.`);
  }
  const spec = PROVIDER_BY_ID[draft.providerId];
  if (!spec) {
    return fail("Unknown connector provider.");
  }
  const labelCheck = validateTextField(draft.label, "Label", MAX_LABEL_CHARS, true);
  if (!labelCheck.ok) return labelCheck;

  const envCheck = validateEnvVarName(draft.credentialEnv, true);
  if (!envCheck.ok) return envCheck;

  const targetCheck = validateTextField(draft.target, spec.targetLabel, MAX_TARGET_CHARS, false);
  if (!targetCheck.ok) return targetCheck;

  const urlCheck = spec.supportsEndpointUrl ? validateEndpointUrl(draft.endpointUrl) : ok;
  if (!urlCheck.ok) return urlCheck;

  const baseId = `custom-${spec.id}-${slugify(draft.label)}`;
  const used = new Set(existing.map((c) => c.id));
  let id = baseId;
  let n = 2;
  while (used.has(id)) {
    id = `${baseId}-${n}`;
    n += 1;
  }

  return {
    ok: true,
    connector: {
      id,
      providerId: spec.id,
      kind: spec.kind,
      builtin: false,
      label: draft.label.trim(),
      enabled: false,
      requireHumanApproval: true,
      redactPayloads: true,
      credentialEnv: draft.credentialEnv.trim(),
      target: draft.target.trim(),
      endpointUrl: spec.supportsEndpointUrl ? draft.endpointUrl.trim() : "",
    },
  };
}

export function connectorsReducer(state: ConnectorsState, action: ConnectorsAction): ConnectorsState {
  switch (action.type) {
    case "clearError":
      return { ...state, error: null };

    case "setFilter":
      return { ...state, filter: action.filter };

    case "toggleExpand":
      return {
        ...state,
        expandedId: state.expandedId === action.id ? null : action.id,
        error: null,
      };

    case "patch": {
      const target = state.draft.find((c) => c.id === action.id);
      if (!target) return state;
      const spec = PROVIDER_BY_ID[target.providerId];
      const next: ConnectorConfig = {
        ...target,
        label: action.patch.label !== undefined ? action.patch.label : target.label,
        enabled: action.patch.enabled !== undefined ? Boolean(action.patch.enabled) : target.enabled,
        requireHumanApproval:
          action.patch.requireHumanApproval !== undefined
            ? Boolean(action.patch.requireHumanApproval)
            : target.requireHumanApproval,
        // Payload redaction is strictly locked ON.
        redactPayloads: true,
        credentialEnv:
          action.patch.credentialEnv !== undefined ? action.patch.credentialEnv.trim() : target.credentialEnv,
        target: action.patch.target !== undefined ? action.patch.target : target.target,
        endpointUrl:
          action.patch.endpointUrl !== undefined
            ? spec.supportsEndpointUrl
              ? action.patch.endpointUrl.trim()
              : ""
            : target.endpointUrl,
      };

      if (action.patch.label !== undefined) {
        const v = validateTextField(next.label, "Label", MAX_LABEL_CHARS, true);
        if (!v.ok) return { ...state, error: v.error };
        next.label = next.label.trim();
      }
      if (action.patch.credentialEnv !== undefined) {
        const v = validateEnvVarName(next.credentialEnv, !next.enabled);
        if (!v.ok) return { ...state, error: v.error };
      }
      if (action.patch.target !== undefined) {
        const v = validateTextField(next.target, spec.targetLabel, MAX_TARGET_CHARS, false);
        if (!v.ok) return { ...state, error: v.error };
        next.target = next.target.trim();
      }
      if (action.patch.endpointUrl !== undefined && spec.supportsEndpointUrl) {
        const v = validateEndpointUrl(next.endpointUrl);
        if (!v.ok) return { ...state, error: v.error };
      }
      if (next.enabled) {
        const envCheck = validateEnvVarName(next.credentialEnv, false);
        if (!envCheck.ok) {
          return {
            ...state,
            error: `Cannot enable ${target.label}: ${envCheck.error}`,
          };
        }
        if (spec.supportsEndpointUrl) {
          const urlCheck = validateEndpointUrl(next.endpointUrl);
          if (!urlCheck.ok) {
            return {
              ...state,
              error: `Cannot enable ${target.label}: ${urlCheck.error}`,
            };
          }
        }
      }

      return {
        ...state,
        draft: state.draft.map((c) => (c.id === action.id ? next : c)),
        error: null,
      };
    }

    case "addCustom": {
      const built = buildCustomConnector(action.draft, state.draft);
      if (!built.ok) return { ...state, error: built.error };
      return {
        ...state,
        draft: [...state.draft, built.connector],
        expandedId: built.connector.id,
        error: null,
      };
    }

    case "removeCustom": {
      const existing = state.draft.find((c) => c.id === action.id);
      if (!existing) return state;
      if (existing.builtin) {
        return { ...state, error: "Built-in connector profiles cannot be deleted; disable them instead." };
      }
      return {
        ...state,
        draft: state.draft.filter((c) => c.id !== action.id),
        expandedId: state.expandedId === action.id ? null : state.expandedId,
        error: null,
      };
    }

    case "apply":
      return {
        ...state,
        baseline: cloneConnectors(state.draft),
        error: null,
      };

    case "applied":
      return { ...state, baseline: cloneConnectors(action.connectors), error: null };

    case "discard":
      return {
        ...state,
        draft: cloneConnectors(state.baseline),
        error: null,
      };

    case "resetDefaults":
      return {
        ...state,
        draft: createDefaultConnectors(),
        expandedId: null,
        error: null,
      };
  }
}

// ------------------------------------------------------ redaction dry-run preview

export interface RedactedPreviewEnvelope {
  providerId: ConnectorProviderId;
  kind: ConnectorKind;
  enabled: boolean;
  requireHumanApproval: boolean;
  redactPayloads: true;
  credentialEnv: string;
  target: string;
  previewSummary: string;
  redactedCount: number;
}

/**
 * Redacts any secret-shaped tokens or URL userinfo from a sample text string.
 */
export function redactText(text: string): { redacted: string; count: number } {
  let out = text;
  let count = 0;

  const replacers: readonly RegExp[] = [
    /\bsk-(?:ant-|proj-|or-v1-|svcacct-|admin-)?[A-Za-z0-9_-]{6,}/gi,
    /\b(?:gh[pousr]_[A-Za-z0-9]{8,}|github_pat_[A-Za-z0-9_]{8,})/g,
    /\b(?:AKIA|ASIA)[0-9A-Z]{16}\b/g,
    /\b(?:bearer|basic)\s+\S+/gi,
    /\bAIza[0-9A-Za-z_-]{16,}/g,
    /\bxox[abprs]-[A-Za-z0-9-]{8,}/g,
    /\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]+)?/g,
    /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/g,
    /\b[0-9a-fA-F]{32,}\b/g,
  ];

  out = out.replace(/([a-z][a-z0-9+.-]*:\/\/)[^\s/?#@]+@/gi, (_m, scheme: string) => {
    count += 1;
    return `${scheme}${REDACTED_MARKER}@`;
  });

  for (const re of replacers) {
    out = out.replace(re, () => {
      count += 1;
      return REDACTED_MARKER;
    });
  }

  return { redacted: out, count };
}

export function buildPreviewEnvelope(connector: ConnectorConfig, samplePayload: string): RedactedPreviewEnvelope {
  const { redacted, count } = redactText(samplePayload);
  return {
    providerId: connector.providerId,
    kind: connector.kind,
    enabled: connector.enabled,
    requireHumanApproval: connector.requireHumanApproval,
    redactPayloads: true,
    credentialEnv: validateEnvVarName(connector.credentialEnv, true).ok ? connector.credentialEnv : "",
    target: looksLikeRawSecret(connector.target) ? REDACTED_MARKER : connector.target,
    previewSummary: redacted,
    redactedCount: count,
  };
}

// ------------------------------------------------------ secret-safe persistence

export function getBrowserStorage(): StorageLike | null {
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    return null;
  }
  return null;
}

function sanitizeConnectorForPersistence(item: ConnectorConfig): PersistedConnectorEntry | null {
  const spec = PROVIDER_BY_ID[item.providerId];
  if (!spec) return null;

  const envValid = validateEnvVarName(item.credentialEnv, true).ok;
  const cleanEnv = envValid ? item.credentialEnv.trim() : "";

  const urlValid =
    spec.supportsEndpointUrl &&
    !ASCII_CONTROL_RE.test(item.endpointUrl) &&
    validateEndpointUrl(item.endpointUrl).ok &&
    !hasCredentialBearingWebhookPath(item.endpointUrl);
  const cleanUrl = urlValid ? item.endpointUrl.trim() : "";

  const cleanLabel = validateTextField(item.label, "Label", MAX_LABEL_CHARS, true).ok
    ? item.label.trim()
    : spec.name;

  const cleanTarget = validateTextField(item.target, spec.targetLabel, MAX_TARGET_CHARS, false).ok
    ? item.target.trim()
    : "";

  const canEnable = Boolean(item.enabled) && cleanEnv.length > 0;

  return {
    id: item.id,
    providerId: spec.id,
    kind: spec.kind,
    builtin: Boolean(item.builtin),
    label: cleanLabel,
    enabled: canEnable,
    requireHumanApproval: item.requireHumanApproval !== false,
    redactPayloads: true,
    credentialEnv: cleanEnv,
    target: cleanTarget,
    endpointUrl: cleanUrl,
  };
}

/**
 * Persists ONLY non-secret connector metadata (env var names, flags, sanitized targets/URLs).
 * Raw secrets are strictly excluded and never written to storage.
 */
export function saveConnectorsConfig(
  connectors: readonly ConnectorConfig[],
  storage: StorageLike | null = getBrowserStorage(),
): PersistedConnectorsConfig {
  const sanitized = connectors
    .slice(0, MAX_CONNECTORS)
    .map(sanitizeConnectorForPersistence)
    .filter((entry): entry is PersistedConnectorEntry => entry !== null);

  const payload: PersistedConnectorsConfig = {
    schemaVersion: 1,
    connectors: sanitized,
  };

  if (storage) {
    const serialized = JSON.stringify(payload);
    if (!looksLikeRawSecret(serialized, false)) {
      try {
        storage.setItem(CONNECTORS_STORAGE_KEY, serialized);
      } catch {
        // Ignore storage quota / privacy mode errors.
      }
    }
  }

  return payload;
}

/**
 * Loads connector metadata from storage, enforcing defaults (`enabled: false`
 * when env var missing, `requireHumanApproval: true` fallback, `redactPayloads: true`
 * locked ON) and rejecting any corrupted or secret-bearing entries.
 */
export function loadConnectorsConfig(
  storage: StorageLike | null = getBrowserStorage(),
): ConnectorConfig[] {
  const defaults = createDefaultConnectors();
  if (!storage) return defaults;

  let raw: string | null = null;
  try {
    raw = storage.getItem(CONNECTORS_STORAGE_KEY);
  } catch {
    return defaults;
  }
  if (!raw) return defaults;

  try {
    const parsed = JSON.parse(raw) as Partial<PersistedConnectorsConfig>;
    if (!parsed || parsed.schemaVersion !== 1 || !Array.isArray(parsed.connectors)) {
      return defaults;
    }

    const byId = new Map<string, ConnectorConfig>();
    for (const d of defaults) {
      byId.set(d.id, d);
    }
    const loadedBuiltinIds = new Set<string>();

    const custom: ConnectorConfig[] = [];
    for (const rawEntry of parsed.connectors.slice(0, MAX_CONNECTORS)) {
      if (!rawEntry || typeof rawEntry !== "object") continue;
      const pid = rawEntry.providerId as ConnectorProviderId;
      const spec = PROVIDER_BY_ID[pid];
      if (!spec || typeof rawEntry.id !== "string" || !rawEntry.id.trim()) continue;

      const sanitized = sanitizeConnectorForPersistence({
        id: rawEntry.id.trim(),
        providerId: spec.id,
        kind: spec.kind,
        builtin: Boolean(rawEntry.builtin) && byId.has(rawEntry.id.trim()),
        label: typeof rawEntry.label === "string" ? rawEntry.label : spec.name,
        enabled: Boolean(rawEntry.enabled),
        requireHumanApproval:
          typeof rawEntry.requireHumanApproval === "boolean" ? rawEntry.requireHumanApproval : true,
        redactPayloads: true,
        credentialEnv: typeof rawEntry.credentialEnv === "string" ? rawEntry.credentialEnv : "",
        target: typeof rawEntry.target === "string" ? rawEntry.target : "",
        endpointUrl: typeof rawEntry.endpointUrl === "string" ? rawEntry.endpointUrl : "",
      });

      if (!sanitized) continue;
      if (byId.has(sanitized.id)) {
        byId.set(sanitized.id, { ...sanitized, builtin: true, redactPayloads: true });
        loadedBuiltinIds.add(sanitized.id);
      } else if (!custom.some((c) => c.id === sanitized.id)) {
        custom.push({ ...sanitized, builtin: false, redactPayloads: true });
      }
    }

    // Every loaded entry is kept. Built-ins the stored list does not hold are filled in from the defaults only
    // while room remains under MAX_CONNECTORS, so the merged list never exceeds the cap and a later save never
    // has to drop a stored connector to fit.
    let room = MAX_CONNECTORS - loadedBuiltinIds.size - custom.length;
    const builtins = [...byId.values()].filter((c) => {
      if (loadedBuiltinIds.has(c.id)) return true;
      if (room <= 0) return false;
      room -= 1;
      return true;
    });
    return [...builtins, ...custom];
  } catch {
    return defaults;
  }
}
