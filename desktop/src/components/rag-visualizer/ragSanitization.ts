import type { RagServerSnapshot, SanitizedRecentQueries } from "./ragVisualizerTypes";

export const UNAVAILABLE_SYMBOL = "—";
export const UNAVAILABLE_LABEL = "Unavailable";

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "::1", "[::1]"]);

const SECRET_PATTERNS: readonly RegExp[] = [
  /\b(?:sk|pk|rk)-[a-z0-9_-]{8,}/i,
  /\b(?:ghp|gho|ghu|ghs|ghr)_[a-z0-9]{12,}/i,
  /\bgithub_pat_[a-z0-9_]{12,}/i,
  /\bxox[baprs]-[a-z0-9-]{10,}/i,
  /\b(?:AKIA|ASIA|AIDA|AROA|AGPA|ANPA|ANVA|APKA)[0-9A-Z]{16}\b/,
  /\bAIza[0-9A-Za-z_-]{20,}\b/,
  /\bBearer\s+\S+/i,
  /\beyJ[a-zA-Z0-9_-]{8,}\.[a-zA-Z0-9_-]{8,}/,
  /\b(?:api[_-]?key|secret|token|password|passwd|auth)\s*[:=]\s*\S+/i,
  /:\/\/[^\s/]*:[^\s/@]*@/,
];

const PATH_PATTERNS: readonly RegExp[] = [
  /[a-zA-Z]:[\\/]/,
  /\\\\[^\s\\]+\\[^\s\\]+/,
  /(?:^|[\s"'])\/(?:Users|home|etc|var|opt|root|tmp|proc|private|Volumes|mnt)\b/i,
  /\.(?:env|pem|key|p12|pfx|crt)\b/i,
];

const GENERIC_PATH_PATTERN = /[\\/]|\.\.|(?:^|\s)\.|(?:^|[^a-zA-Z0-9])[a-zA-Z]:/;
const SAFE_BACKEND_PATTERN = /^[a-zA-Z0-9][a-zA-Z0-9 ._+()-]*$/;

function containsSecret(value: string): boolean {
  return SECRET_PATTERNS.some((pattern) => pattern.test(value));
}

function containsSensitivePath(value: string): boolean {
  return PATH_PATTERNS.some((pattern) => pattern.test(value));
}

function containsGenericPath(value: string): boolean {
  return GENERIC_PATH_PATTERN.test(value);
}

export function isValidCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

/**
 * Strip HTML tags, control characters, and dangerous markup so untrusted
 * strings can only render as plain text.
 */
export function sanitizePlainText(value: unknown, maxLength = 96): string {
  if (typeof value !== "string") {
    return "";
  }
  const withoutScripts = value
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, " ")
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, " ")
    .replace(/<[^>]*>/g, " ");
  const withoutControls = withoutScripts.replace(/[\u0000-\u001f\u007f-\u009f]/g, " ");
  const collapsed = withoutControls.replace(/\s+/g, " ").trim();
  if (!collapsed) {
    return "";
  }
  return collapsed.length > maxLength ? `${collapsed.slice(0, maxLength - 1).trimEnd()}…` : collapsed;
}

function isValidPort(port: unknown): port is number {
  return typeof port === "number" && Number.isInteger(port) && port >= 1 && port <= 65535;
}

/**
 * Validate and normalize an endpoint to a loopback-only HTTP(S) origin.
 * Returns null (fail-closed) for remote hosts, non-HTTP schemes, or malformed URLs.
 */
export function sanitizeLoopbackEndpoint(
  endpoint: string | null | undefined,
  port?: number | null,
): string | null {
  const safePort = isValidPort(port) ? port : null;
  if (typeof endpoint !== "string" || !endpoint.trim()) {
    return safePort !== null ? `http://127.0.0.1:${safePort}` : null;
  }

  const trimmed = endpoint.trim();
  if (/[\u0000-\u001f\u007f<>"'`]/.test(trimmed)) {
    return null;
  }

  const hasScheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed);
  if (!hasScheme) {
    const bareMatch = /^(localhost|127\.0\.0\.1|\[::1\])(?::(\d{1,5}))?(?:[/?#].*)?$/i.exec(trimmed);
    if (!bareMatch) {
      return null;
    }
    let resolvedPort: number | null = null;
    if (bareMatch[2]) {
      const parsedPortNum = Number(bareMatch[2]);
      if (!isValidPort(parsedPortNum)) {
        return null;
      }
      resolvedPort = parsedPortNum;
    } else if (safePort !== null) {
      resolvedPort = safePort;
    }
    const protocol = "http:";
    const normalizedHost = bareMatch[1].toLowerCase();
    return resolvedPort !== null
      ? `${protocol}//${normalizedHost}:${resolvedPort}`
      : `${protocol}//${normalizedHost}`;
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }

  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return null;
  }
  if (parsed.username || parsed.password) {
    return null;
  }

  const hostname = parsed.hostname.toLowerCase();
  if (!LOOPBACK_HOSTS.has(hostname)) {
    return null;
  }

  let resolvedPort: number | null = null;
  if (parsed.port) {
    const parsedPortNum = Number(parsed.port);
    if (!isValidPort(parsedPortNum)) {
      return null;
    }
    resolvedPort = parsedPortNum;
  } else if (safePort !== null) {
    resolvedPort = safePort;
  }

  const normalizedHost = hostname === "::1" || hostname === "[::1]" ? "[::1]" : hostname;
  return resolvedPort !== null
    ? `${parsed.protocol}//${normalizedHost}:${resolvedPort}`
    : `${parsed.protocol}//${normalizedHost}`;
}

export function formatEndpointDisplay(
  endpoint: string | null | undefined,
  port?: number | null,
): string {
  return sanitizeLoopbackEndpoint(endpoint, port) ?? UNAVAILABLE_LABEL;
}

export function formatBackendDisplay(backend: string | null | undefined): string {
  if (typeof backend !== "string") {
    return UNAVAILABLE_LABEL;
  }
  const trimmed = backend.trim();
  if (
    !trimmed ||
    !SAFE_BACKEND_PATTERN.test(trimmed) ||
    containsSecret(trimmed) ||
    containsSensitivePath(trimmed) ||
    containsGenericPath(trimmed)
  ) {
    return UNAVAILABLE_LABEL;
  }
  const stripped = sanitizePlainText(trimmed, Math.max(trimmed.length, 48));
  if (
    !stripped ||
    containsSecret(stripped) ||
    containsSensitivePath(stripped) ||
    containsGenericPath(stripped) ||
    !SAFE_BACKEND_PATTERN.test(stripped)
  ) {
    return UNAVAILABLE_LABEL;
  }
  return stripped.length > 48 ? `${stripped.slice(0, 47).trimEnd()}…` : stripped;
}

/**
 * Sanitize a single query topic tag. Returns null if the input looks like a
 * secret, credential, or filesystem path so sensitive data can never leak.
 */
export function sanitizeTopicTag(raw: unknown): string | null {
  if (typeof raw !== "string") {
    return null;
  }
  if (containsSecret(raw) || containsSensitivePath(raw)) {
    return null;
  }
  const stripped = sanitizePlainText(raw, Math.max(raw.length, 40));
  if (
    !stripped ||
    containsSecret(stripped) ||
    containsSensitivePath(stripped) ||
    containsGenericPath(stripped)
  ) {
    return null;
  }
  const cleaned = stripped
    .replace(/[^a-zA-Z0-9 _.:-]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (
    !cleaned ||
    containsSecret(cleaned) ||
    containsSensitivePath(cleaned) ||
    containsGenericPath(cleaned)
  ) {
    return null;
  }
  const finalTag = cleaned.length > 40 ? `${cleaned.slice(0, 39).trimEnd()}…` : cleaned;
  if (
    containsSecret(finalTag) ||
    containsSensitivePath(finalTag) ||
    containsGenericPath(finalTag)
  ) {
    return null;
  }
  return finalTag;
}

export function sanitizeRecentQueries(
  recentQueries: RagServerSnapshot["recentQueries"] | undefined,
): SanitizedRecentQueries {
  if (recentQueries === null || recentQueries === undefined) {
    return { mode: "unavailable", tags: [], count: null };
  }

  if (typeof recentQueries === "number") {
    if (!isValidCount(recentQueries)) {
      return { mode: "unavailable", tags: [], count: null };
    }
    return { mode: "count", tags: [], count: recentQueries };
  }

  if (!Array.isArray(recentQueries)) {
    return { mode: "unavailable", tags: [], count: null };
  }

  const tags: { tag: string; count: number | null }[] = [];
  const seen = new Set<string>();

  for (const entry of recentQueries) {
    if (tags.length >= 6) {
      break;
    }
    const rawTag = typeof entry === "string" ? entry : entry?.tag;
    const cleanTag = sanitizeTopicTag(rawTag);
    if (!cleanTag) {
      continue;
    }
    const key = cleanTag.toLowerCase();
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);

    let cleanCount: number | null = null;
    if (typeof entry === "object" && entry !== null && isValidCount(entry.count)) {
      cleanCount = entry.count;
    }
    tags.push({ tag: cleanTag, count: cleanCount });
  }

  if (tags.length === 0) {
    return { mode: "unavailable", tags: [], count: null };
  }

  return { mode: "tags", tags, count: tags.length };
}
