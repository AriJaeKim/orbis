// Friends-Cohort feedback & bug-report bundle builder.
//
// LOCAL ONLY. This module is a pure function of its input: it performs no I/O, imports nothing,
// and never references fetch / XMLHttpRequest / WebSocket / sendBeacon / Tauri IPC. The result is a
// pair of strings (Markdown + JSON) the user previews, then copies or saves themselves.
//
// Redaction is layered and fails closed:
//   1. Structural scrubber  - walks the sanitized app-state object, redacts values under sensitive keys
//                             (token, password, host, email, path, ...), caps depth/size, breaks cycles,
//                             and drops non-JSON values.
//   2. Pattern scrubber     - ordered regexes over every string (keys and values): private keys, auth
//                             headers, bearer tokens, vendor key prefixes, JWTs, key=value secrets,
//                             emails, local file paths, Tailscale / internal hostnames + private IPs,
//                             and long high-entropy tokens.
//   3. Identity pass        - user names / machine names learned from paths, emails and hostnames (plus
//                             caller-supplied terms) are removed everywhere else they appear.
//   4. Verification         - a separate, broader set of tripwires re-scans the scrubbed payload and the
//                             rendered Markdown + JSON. Any hit throws CohortRedactionError (category
//                             names only, never the matched text) and no bundle is produced.

export const COHORT_BUNDLE_SCHEMA = "fleet-watch.cohort-feedback/v1";
export const COHORT_REDACTION_VERSION = 1;

export const COHORT_BUNDLE_LIMITS = {
  maxNotesChars: 20_000,
  maxTitleChars: 200,
  maxStringChars: 2_000,
  maxArrayItems: 200,
  maxObjectKeys: 200,
  maxDepth: 8,
  minLearnedTermChars: 3,
  minTokenChars: 32,
  minBase64Chars: 40,
} as const;

export type CohortReportKind = "feedback" | "bug";

export interface CohortBundleInput {
  kind: CohortReportKind;
  /** Free-text notes written by the user. */
  notes: string;
  title?: string;
  /** Already-sanitized app state (plain JSON-like data). It is scrubbed again here regardless. */
  appState?: Record<string, unknown>;
  /** ISO timestamp; injectable for deterministic output. Defaults to the current time. */
  generatedAt?: string;
  /** Extra literal strings (machine name, account name, ...) to strip everywhere, case-insensitively. */
  extraSensitiveTerms?: readonly string[];
}

export type RedactionCategory =
  | "PRIVATE_KEY"
  | "CREDENTIALS_URL"
  | "AUTH_HEADER"
  | "BEARER"
  | "API_KEY"
  | "SECRET"
  | "EMAIL"
  | "PATH"
  | "HOSTNAME"
  | "IP_ADDRESS"
  | "TOKEN"
  | "IDENTITY"
  | "STRUCTURAL"
  | "TRUNCATED";

export interface RedactionSummary {
  total: number;
  /** Rows (not a keyed object) so category names never sit in a `"secret": 1`-shaped JSON key. */
  categories: { category: RedactionCategory; count: number }[];
}

export interface CohortBundleData {
  schema: typeof COHORT_BUNDLE_SCHEMA;
  kind: CohortReportKind;
  generatedAt: string;
  title: string;
  notes: string;
  appState: unknown;
  privacy: {
    localOnly: true;
    redactionVersion: number;
    redactions: RedactionSummary;
    verified: true;
  };
}

export interface CohortBundle {
  data: CohortBundleData;
  markdown: string;
  json: string;
  redactions: RedactionSummary;
  /** Suggested file names (no directories). */
  markdownFileName: string;
  jsonFileName: string;
}

export type CohortBundleResult =
  | { ok: true; bundle: CohortBundle }
  | { ok: false; error: { code: "redaction_verification_failed" | "invalid_input"; message: string; categories: string[] } };

export class CohortRedactionError extends Error {
  readonly categories: readonly string[];
  constructor(categories: readonly string[]) {
    super(`Redaction verification failed (${categories.join(", ")}); no bundle was produced.`);
    this.name = "CohortRedactionError";
    this.categories = categories;
  }
}

// ---------------------------------------------------------------------------------------------
// Detectors (single source of truth shared by the scrubber and the verifier)
// ---------------------------------------------------------------------------------------------

const MARKER_RE = /\[REDACTED:[A-Z_]+\]/g;
const marker = (c: RedactionCategory): string => `[REDACTED:${c}]`;

// Path segment charsets: quoted paths may contain spaces anywhere (including the filename);
// unquoted paths allow spaces in intermediate directory segments ("Jane Doe") but stop at whitespace in the last segment.
const quotedPath = (prefix: string, bodyTemplate: string): string =>
  `(?<=")${prefix}${bodyTemplate.replace(/Q/g, '"')}(?=")|(?<=')${prefix}${bodyTemplate.replace(/Q/g, "'")}(?=')|(?<=\`)${prefix}${bodyTemplate.replace(/Q/g, "`")}(?=\`)`;

const WIN_PATH_SRC = `${quotedPath(String.raw`[A-Za-z]:[\\/]`, String.raw`[^Q\r\n<>|*?:]*`)}|${String.raw`(?<![A-Za-z0-9])[A-Za-z]:[\\/](?:[^\\/\r\n"'<>|*?:]+[\\/])*[^\\/\r\n"'<>|*?:\s]*`}`;
const UNC_PATH_SRC = `${quotedPath(String.raw`\\\\[\w.$-]+\\`, String.raw`[^Q\r\n<>|*?:]*`)}|${String.raw`(?<![\w\\])\\\\[\w.$-]+(?:\\[^\\\r\n"'<>|*?:]+(?=\\))*\\[^\\\s"'<>|*?:]*`}`;
const UNIX_TOP = "Users|home|root|tmp|var|private|mnt|Volumes|opt|srv|etc|usr|Library|Applications|proc|snap|media";
const UNIX_PATH_SRC = `${quotedPath(String.raw`/(?:${UNIX_TOP})(?![\w-])`, String.raw`(?:/[^Q\r\n<>|]*)?`)}|${String.raw`(?<![\w/.:~%$@-])/(?:${UNIX_TOP})(?![\w-])(?:/(?:[^/\r\n"'<>|:]+/)*[^/\s"'<>|:]*)?`}`;
const TILDE_PATH_SRC = `${quotedPath(String.raw`~[\\/]`, String.raw`[^Q\r\n<>|*?:]*`)}|${String.raw`(?<![\w])~[\\/](?:[^\\/\r\n"'<>|*?:]+[\\/])*[^\\/\r\n"'<>|*?:\s]*`}`;
const ENV_NAMES = "USERPROFILE|APPDATA|LOCALAPPDATA|HOMEPATH|HOMEDRIVE|TEMP|TMP|PROGRAMDATA|HOME|USERNAME";
const ENV_PREFIX = String.raw`(?:%(?:${ENV_NAMES})%|\$\{?HOME\}?|\$env:\w+)`;
const ENV_PATH_SRC = `${quotedPath(ENV_PREFIX, String.raw`(?:[\\/][^Q\r\n<>|*?:]*)?`)}|${String.raw`${ENV_PREFIX}(?:[\\/](?:[^\\/\r\n"'<>|*?:]+[\\/])*[^\\/\r\n"'<>|*?:\s]*)?`}`;
const FILE_URL_SRC = `${quotedPath(String.raw`file:/{1,3}`, String.raw`[^Q\r\n<>]*`)}|${String.raw`file:/{1,3}[^\s"'<>]*`}`;

const PRIVATE_KEY_SRC =
  String.raw`-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|$)`;
const CREDS_URL_SRC = String.raw`\b[A-Za-z][A-Za-z0-9+.-]*://[^\s/@:"']+:[^\s/@"']*@`;
const PLAIN_HEADER_END = String.raw`(?=[ \t]*(?:$|[\r\n]))`;
const PLAIN_HEADER_REDACTED_LA =
  String.raw`(?!\\"\[REDACTED:[A-Z_]+\]\\"${PLAIN_HEADER_END}|"(?:\[REDACTED:[A-Z_]+\])"${PLAIN_HEADER_END}|'(?:\[REDACTED:[A-Z_]+\])'${PLAIN_HEADER_END}|\[REDACTED:[A-Z_]+\]${PLAIN_HEADER_END})`;
const JSON_HEADER_END = String.raw`(?=(?:[ \t]|\\t)*(?:$|[\r\n,}\]"]|\\[rn]))`;
const JSON_HEADER_REDACTED_LA =
  String.raw`(?!\\"\[REDACTED:[A-Z_]+\]\\"${JSON_HEADER_END}|"(?:\[REDACTED:[A-Z_]+\])"${JSON_HEADER_END}|'(?:\[REDACTED:[A-Z_]+\])'${JSON_HEADER_END}|\[REDACTED:[A-Z_]+\]${JSON_HEADER_END})`;
// Groups: 1 header name, 2 separator, 3 optional opening quote when value is cleanly quoted to end-of-line.
const AUTH_HEADER_SRC = String.raw`((?:Proxy-)?Authorization|(?:Set-)?Cookie|X-Api-Key|X-Auth-Token)(["']?[ \t]*[:=][ \t]*)${PLAIN_HEADER_REDACTED_LA}(?:(\\?["'])[^\r\n"']*(?=\\?["']${PLAIN_HEADER_END})|()[^\r\n]*)`;
const BEARER_SRC = String.raw`\bBearer[ \t]+(?!\[REDACTED:[A-Z_]+\](?=$|[\s"',;]))[^\s"',;]+`;
const WEBHOOK_SRC = String.raw`\b(?:hooks\.slack\.com/services|discord(?:app)?\.com/api/webhooks)/[^\s"'<>]+`;

const API_KEY_PATTERNS: readonly string[] = [
  String.raw`\bsk-[A-Za-z0-9_-]{8,}`,
  String.raw`\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}`,
  String.raw`\bgithub_pat_[A-Za-z0-9_]{20,}`,
  String.raw`\bglpat-[\w-]{16,}`,
  String.raw`\bxox[abprs]-[A-Za-z0-9-]{10,}`,
  String.raw`\b(?:AKIA|ASIA)[0-9A-Z]{12,}`,
  String.raw`\bAIza[\w-]{30,}`,
  String.raw`\bnpm_[A-Za-z0-9]{30,}`,
  String.raw`\bhf_[A-Za-z0-9]{30,}`,
  String.raw`\bpypi-[\w-]{20,}`,
  String.raw`\bdop_v1_[a-f0-9]{20,}`,
  String.raw`\b[sr]k_(?:live|test)_[A-Za-z0-9]{10,}`,
  String.raw`\bwhsec_[A-Za-z0-9]{10,}`,
  String.raw`\b\d{8,10}:[A-Za-z0-9_-]{35}\b`,
  String.raw`\b[MNO][A-Za-z\d_-]{23,25}\.[\w-]{6}\.[\w-]{27,}`,
  String.raw`\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*`,
];
const API_KEY_SRC = `(?:${API_KEY_PATTERNS.join("|")})`;

const SECRET_KEY_NAMES =
  String.raw`(?:api[_-]?key|access[_-]?key|secret[_-]?key|private[_-]?key|client[_-]?secret|secret|passw(?:or)?d|pwd|credential|signature|token)`;
// Groups: 1 key, 2 separator, then quoted (escaped double, double, single) or unquoted value.
// The lookahead is placed BEFORE the optional quote so backtracking can never skip an existing marker (keeps the replacer idempotent).
const SECRET_VALUE_SRC = String.raw`(?:(\\")((?:\\[^"\r\n]|[^"\\\r\n])+)(\\"?)|(")((?:\\.|[^"\\\r\n])+)("?)|(')((?:\\.|[^'\\\r\n])+)('?)|([^\s"',;&}\]]+))`;
const COMPLETE_REDACTED_VALUE_LA =
  String.raw`(?!\\"\[REDACTED:[A-Z_]+\]\\"|"(?:\[REDACTED:[A-Z_]+\])"|'(?:\[REDACTED:[A-Z_]+\])'|\[REDACTED:[A-Z_]+\](?=$|[\s"',;&}\]]))`;
const SECRET_ASSIGN_SRC =
  String.raw`(?<![\w.-])([\w.-]*?${SECRET_KEY_NAMES})(?![A-Za-z0-9])(["']?[ \t]*[:=][ \t]*)${COMPLETE_REDACTED_VALUE_LA}${SECRET_VALUE_SRC}`;

// Left-edge lookbehinds keep both patterns linear on long runs (no O(n^2) rescans from every position).
const EMAIL_SRC = String.raw`(?<![A-Za-z0-9._%+'-])[A-Za-z0-9._%+'-]+@(?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,}`;
const USER_AT_IP_SRC = String.raw`(?<![\w.-])[\w.-]+@(?:\d{1,3}\.){3}\d{1,3}`;

// Default Windows machine names (DESKTOP-K3J9QZ1, LAPTOP-..., WIN-...). Matched case-insensitively.
const WIN_MACHINE_SRC = String.raw`\b(?:DESKTOP|LAPTOP|WIN)-[A-Z0-9]{5,15}\b`;

const INTERNAL_TLDS = "ts\\.net|tailscale\\.net|tailnet|tailscale|local|localdomain|internal|lan|home\\.arpa|corp|intranet";
const HOSTNAME_SRC =
  String.raw`(?<![\w.-])(?:[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?\.)+(?:${INTERNAL_TLDS})(?![\w-]|\.[A-Za-z0-9])`;
const PRIVATE_IPV4_SRC =
  String.raw`(?<![\d.])(?:10(?:\.\d{1,3}){3}|172\.(?:1[6-9]|2\d|3[01])(?:\.\d{1,3}){2}|192\.168(?:\.\d{1,3}){2}|169\.254(?:\.\d{1,3}){2}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])(?:\.\d{1,3}){2})(?!\d|\.\d)`;
const PRIVATE_IPV6_SRC =
  String.raw`(?<![0-9A-Fa-f:])(?:f[cd][0-9a-f]{2}|fe80)(?::[0-9a-f]{0,4}){2,7}(?![0-9A-Fa-f:])`;

const TOKEN_RUN_SRC = String.raw`(?<![A-Za-z0-9_-])[A-Za-z0-9_-]{${COHORT_BUNDLE_LIMITS.minTokenChars},}(?![A-Za-z0-9_-])`;
const B64_RUN_SRC = String.raw`(?<![A-Za-z0-9+/_-])[A-Za-z0-9+/]{${COHORT_BUNDLE_LIMITS.minBase64Chars},}={0,2}(?![A-Za-z0-9+/=_-])`;

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const GIT_HASH_RE = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i;

/** Long run that looks like a secret: mixed letters+digits, not a UUID / full git or sha256 hash. */
export function isTokenLike(run: string): boolean {
  if (UUID_RE.test(run) || GIT_HASH_RE.test(run)) return false;
  return /[A-Za-z]/.test(run) && /\d/.test(run);
}
function isBase64Like(run: string): boolean {
  return /[a-z]/.test(run) && /[A-Z]/.test(run) && /\d/.test(run);
}

const rx = (src: string, flags = "g"): RegExp => new RegExp(src, flags);

// Learned-identity extraction: the account/machine name embedded in a path, email or MagicDNS host.
const GENERIC_NAMES = new Set(["users", "user", "public", "default", "shared", "admin", "administrator", "guest", "root", "home", "all"]);
function learnFromPath(p: string, sink: Set<string>): void {
  const m = /(?:^|[\\/])(?:Users|home)[\\/]([^\\/\r\n]+)/i.exec(p);
  if (m) addLearned(m[1].replace(/\s+$/, ""), sink);
}
function addLearned(name: string, sink: Set<string>): void {
  const t = name.trim();
  if (t.length < COHORT_BUNDLE_LIMITS.minLearnedTermChars) return;
  if (GENERIC_NAMES.has(t.toLowerCase()) || t.startsWith("[REDACTED")) return;
  sink.add(t);
  // "Jane Doe" is also referred to as "Jane" / "Doe" elsewhere: learn each long-enough part too.
  const parts = t.split(/\s+/);
  if (parts.length > 1) {
    for (const part of parts) {
      if (part.length < COHORT_BUNDLE_LIMITS.minLearnedTermChars) continue;
      if (GENERIC_NAMES.has(part.toLowerCase()) || part.startsWith("[REDACTED")) continue;
      sink.add(part);
    }
  }
}

// ---------------------------------------------------------------------------------------------
// Text scrubber
// ---------------------------------------------------------------------------------------------

class Scrubber {
  readonly counts: Partial<Record<RedactionCategory, number>> = {};
  readonly learned = new Set<string>();
  private readonly extra: string[];

  constructor(extraTerms: readonly string[] = []) {
    this.extra = extraTerms.map((t) => t.trim()).filter((t) => t.length > 0);
  }

  bump(c: RedactionCategory, n = 1): void {
    this.counts[c] = (this.counts[c] ?? 0) + n;
  }

  private sub(text: string, src: string, c: RedactionCategory, onMatch?: (m: string) => void, flags = "g"): string {
    return text.replace(rx(src, flags), (m) => {
      onMatch?.(m);
      this.bump(c);
      return marker(c);
    });
  }

  /** Pass A: pattern scrubber. Idempotent. */
  text(input: string): string {
    let t = input;
    t = this.sub(t, PRIVATE_KEY_SRC, "PRIVATE_KEY");
    t = this.sub(t, CREDS_URL_SRC, "CREDENTIALS_URL");
    t = this.sub(t, WEBHOOK_SRC, "API_KEY");
    t = t.replace(rx(AUTH_HEADER_SRC, "gi"), (_m, key: string, sep: string, q1?: string, q2?: string) => {
      this.bump("AUTH_HEADER");
      return `${key}${sep}${q1 ?? q2 ?? ""}${marker("AUTH_HEADER")}`;
    });
    t = t.replace(rx(BEARER_SRC, "gi"), () => {
      this.bump("BEARER");
      return `Bearer ${marker("BEARER")}`;
    });
    t = this.sub(t, API_KEY_SRC, "API_KEY");
    t = t.replace(
      rx(SECRET_ASSIGN_SRC, "gi"),
      (
        _m,
        key: string,
        sep: string,
        eqOpen?: string,
        _eqVal?: string,
        eqClose?: string,
        dqOpen?: string,
        _dqVal?: string,
        dqClose?: string,
        sqOpen?: string,
        _sqVal?: string,
        sqClose?: string,
      ) => {
        this.bump("SECRET");
        const open = eqOpen ?? dqOpen ?? sqOpen ?? "";
        const close = eqClose ?? dqClose ?? sqClose ?? "";
        return `${key}${sep}${open}${marker("SECRET")}${close}`;
      },
    );
    const learnEmail = (m: string): void => {
      const local = m.split("@")[0];
      addLearned(local, this.learned);
      addLearned(local.split("+")[0], this.learned);
    };
    t = this.sub(t, EMAIL_SRC, "EMAIL", learnEmail);
    t = this.sub(t, USER_AT_IP_SRC, "EMAIL", learnEmail);
    for (const src of [FILE_URL_SRC, UNC_PATH_SRC, WIN_PATH_SRC, UNIX_PATH_SRC, TILDE_PATH_SRC, ENV_PATH_SRC]) {
      t = this.sub(t, src, "PATH", (m) => learnFromPath(m.replace(/^file:\/+/i, "/"), this.learned), "gi");
    }
    t = this.sub(
      t,
      HOSTNAME_SRC,
      "HOSTNAME",
      (m) => {
        const first = m.split(".")[0];
        if (/(?:ts\.net|tailscale\.net|tailnet|tailscale|\.local)$/i.test(m) && first.toLowerCase() !== "localhost") {
          addLearned(first, this.learned);
        }
      },
      "gi",
    );
    t = this.sub(t, WIN_MACHINE_SRC, "HOSTNAME", (m) => addLearned(m, this.learned), "gi");
    t = this.sub(t, PRIVATE_IPV4_SRC, "IP_ADDRESS");
    t = this.sub(t, PRIVATE_IPV6_SRC, "IP_ADDRESS", undefined, "gi");
    t = t.replace(rx(TOKEN_RUN_SRC), (m) => {
      if (!isTokenLike(m)) return m;
      this.bump("TOKEN");
      return marker("TOKEN");
    });
    t = t.replace(rx(B64_RUN_SRC), (m) => {
      if (!isBase64Like(m)) return m;
      this.bump("TOKEN");
      return marker("TOKEN");
    });
    return t;
  }

  /** Run pass A only to learn identity terms from `text`, without touching the redaction counts. */
  learnFrom(text: string): void {
    const saved = { ...this.counts };
    this.text(text);
    for (const k of Object.keys(this.counts) as RedactionCategory[]) delete this.counts[k];
    Object.assign(this.counts, saved);
  }

  /** Pass B: strip learned + caller-supplied identity terms outside existing markers. */
  identity(input: string): string {
    const terms = [...new Set([...this.learned, ...this.extra])].sort((a, b) => b.length - a.length);
    if (terms.length === 0) return input;
    const alt = terms.map(escapeRegExp).join("|");
    const re = new RegExp(`${MARKER_RE.source}|(?<![A-Za-z0-9])(?:${alt})(?![A-Za-z0-9])`, "gi");
    return input.replace(re, (m) => {
      if (m.startsWith("[REDACTED:")) return m;
      this.bump("IDENTITY");
      return marker("IDENTITY");
    });
  }
}

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Convenience: scrub one string with the pattern scrubber (+ identity pass for its own learned terms). */
export function redactText(input: string, extraSensitiveTerms: readonly string[] = []): string {
  const s = new Scrubber(extraSensitiveTerms);
  return s.identity(s.text(input));
}

// ---------------------------------------------------------------------------------------------
// Structural scrubber
// ---------------------------------------------------------------------------------------------

const SENSITIVE_KEY_RE =
  /apikey|accesskey|secretkey|privatekey|clientsecret|authorization|bearer|cookie|credential|password|passwd|pwd|passphrase|secret|sessionid|signature|token$|^(?:key|auth|pin|otp)$/;
const IDENTITY_KEY_RE =
  /^(?:host|hostid|hostname|machine|machineid|machinename|computer|computername|device|deviceid|devicename|username|userid|user|login|email|mail|home|homedir|cwd|path|filepath|dir|directory|displayname|fullname|realname|accountid|accountname|owner|ip|ipaddress|tailnet|tailscalehost|tailscalehosts)$/;

function normalizeKey(k: string): string {
  return k.toLowerCase().replace(/[^a-z0-9]/g, "");
}

class Walker {
  constructor(private readonly s: Scrubber) {}

  clean(value: unknown, depth: number, seen: WeakSet<object>): unknown {
    const L = COHORT_BUNDLE_LIMITS;
    if (value === null || typeof value === "boolean") return value;
    if (typeof value === "number") return Number.isFinite(value) ? value : null;
    if (typeof value === "string") return this.str(value);
    if (typeof value === "undefined" || typeof value === "function" || typeof value === "symbol") return undefined;
    if (typeof value === "bigint") return value.toString();
    if (value instanceof Date) return Number.isNaN(value.getTime()) ? null : value.toISOString();
    if (value instanceof Error) return { name: this.str(value.name), message: this.str(value.message) };
    if (typeof value !== "object") return undefined;
    if (seen.has(value)) {
      this.s.bump("STRUCTURAL");
      return "[Circular]";
    }
    if (depth >= L.maxDepth) {
      this.s.bump("TRUNCATED");
      return "[Truncated: max depth]";
    }
    seen.add(value);
    try {
      if (Array.isArray(value)) {
        const out = value.slice(0, L.maxArrayItems).map((v) => {
          const c = this.clean(v, depth + 1, seen);
          return c === undefined ? null : c;
        });
        if (value.length > L.maxArrayItems) {
          this.s.bump("TRUNCATED");
          out.push(`[Truncated: ${value.length - L.maxArrayItems} more items]`);
        }
        return out;
      }
      const out: Record<string, unknown> = {};
      const keys = Object.keys(value as Record<string, unknown>);
      for (const key of keys.slice(0, L.maxObjectKeys)) {
        const raw = (value as Record<string, unknown>)[key];
        const safeKey = this.str(key);
        const nk = normalizeKey(key);
        const sensitive = SENSITIVE_KEY_RE.test(nk);
        const identity = IDENTITY_KEY_RE.test(nk) && typeof raw !== "boolean";
        if (sensitive || identity) {
          if (raw !== undefined && raw !== null && raw !== "") {
            this.s.bump("STRUCTURAL");
            out[safeKey] = marker(sensitive ? "SECRET" : "IDENTITY");
            // Learn identity values so they are also removed wherever else they appear.
            if (typeof raw === "string") this.learnValue(raw, nk);
          } else {
            out[safeKey] = raw === undefined ? null : raw;
          }
          continue;
        }
        const c = this.clean(raw, depth + 1, seen);
        if (c !== undefined) out[safeKey] = c;
      }
      if (keys.length > L.maxObjectKeys) {
        this.s.bump("TRUNCATED");
        out["[truncated]"] = `${keys.length - L.maxObjectKeys} more keys`;
      }
      return out;
    } finally {
      seen.delete(value);
    }
  }

  private learnValue(raw: string, nk: string): void {
    if (SENSITIVE_KEY_RE.test(nk)) return;
    // Scrubbing the raw value teaches the scrubber the names inside paths/emails; bare names are added too.
    this.s.learnFrom(raw);
    if (!/[\\/@]/.test(raw)) addLearned(raw, this.s.learned);
  }

  private str(v: string): string {
    const max = COHORT_BUNDLE_LIMITS.maxStringChars;
    let t = this.s.text(v);
    if (t.length > max) {
      this.s.bump("TRUNCATED");
      t = `${t.slice(0, max)}[Truncated]`;
    }
    return t;
  }
}

/** Apply fn to every string key and value of a JSON-like tree. */
function mapStrings(value: unknown, fn: (s: string) => string): unknown {
  if (typeof value === "string") return fn(value);
  if (Array.isArray(value)) return value.map((v) => mapStrings(v, fn));
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) out[fn(k)] = mapStrings(v, fn);
    return out;
  }
  return value;
}

function collectStrings(value: unknown, sink: string[]): void {
  if (typeof value === "string") sink.push(value);
  else if (Array.isArray(value)) value.forEach((v) => collectStrings(v, sink));
  else if (value && typeof value === "object") {
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
      sink.push(k);
      collectStrings(v, sink);
    }
  }
}

// ---------------------------------------------------------------------------------------------
// Verification tripwires (broader than, and independent of, the replacers)
// ---------------------------------------------------------------------------------------------

interface Tripwire {
  name: string;
  test: (text: string) => boolean;
}

const re = (src: string, flags = ""): ((t: string) => boolean) => {
  const r = new RegExp(src, flags);
  return (t) => r.test(t);
};

const TRIPWIRES: readonly Tripwire[] = [
  { name: "private-key", test: re(String.raw`-----BEGIN [A-Z ]*PRIVATE KEY`) },
  { name: "windows-path", test: re(String.raw`(?<![A-Za-z0-9])[A-Za-z]:[\\/]`) },
  { name: "unc-path", test: re(String.raw`\\\\{1,2}[\w.$-]+\\`) },
  { name: "unix-home-path", test: re(String.raw`(?<![\w/.:~%$@-])/(?:${UNIX_TOP})(?![\w-])`) },
  { name: "tilde-path", test: re(String.raw`(?<![\w])~[\\/]`) },
  { name: "env-path", test: re(`%(?:${ENV_NAMES})%|\\$\\{?HOME\\}?|\\$env:`, "i") },
  { name: "file-url", test: re(String.raw`file:/`, "i") },
  { name: "email", test: re(String.raw`(?<![^\s@])[^\s@]+@[^\s@]+\.[A-Za-z]{2,}`) },
  { name: "user-at-ip", test: re(USER_AT_IP_SRC) },
  { name: "credentials-url", test: re(String.raw`://[^\s/@:"']+:[^\s/@"']*@`) },
  { name: "authorization-header", test: re(String.raw`\b(?:Proxy-)?Authorization["']?[ \t]*[:=][ \t]*${PLAIN_HEADER_REDACTED_LA}\\?["']?\S`, "i") },
  { name: "cookie-header", test: re(String.raw`\b(?:Set-)?Cookie["']?[ \t]*[:=][ \t]*${PLAIN_HEADER_REDACTED_LA}\\?["']?\S`, "i") },
  { name: "bearer", test: re(String.raw`\bBearer[ \t]+(?!\[REDACTED:[A-Z_]+\](?=$|[\s"',;]))\S`, "i") },
  { name: "api-key-prefix", test: re(API_KEY_SRC) },
  { name: "webhook", test: re(WEBHOOK_SRC) },
  { name: "secret-assignment", test: re(SECRET_ASSIGN_SRC, "i") },
  { name: "internal-hostname", test: re(HOSTNAME_SRC, "i") },
  { name: "windows-machine-name", test: re(WIN_MACHINE_SRC, "i") },
  { name: "tailscale-domain", test: re(String.raw`\.(?:ts\.net|tailscale\.net)\b`, "i") },
  { name: "private-ipv4", test: re(PRIVATE_IPV4_SRC) },
  { name: "private-ipv6", test: re(PRIVATE_IPV6_SRC, "i") },
  {
    name: "high-entropy-token",
    test: (t) => (t.match(rx(TOKEN_RUN_SRC)) ?? []).some(isTokenLike) || (t.match(rx(B64_RUN_SRC)) ?? []).some(isBase64Like),
  },
];

/** Tripwires that run on raw (escaped) serialized JSON to catch key-value pairs split across JSON syntax. */
const JSON_RAW_BACKSTOP_TRIPWIRES: readonly Tripwire[] = [
  { name: "secret-assignment", test: re(SECRET_ASSIGN_SRC, "i") },
  { name: "authorization-header", test: re(String.raw`\b(?:Proxy-)?Authorization["']?[ \t]*[:=][ \t]*${JSON_HEADER_REDACTED_LA}\\?["']?\S`, "i") },
  { name: "cookie-header", test: re(String.raw`\b(?:Set-)?Cookie["']?[ \t]*[:=][ \t]*${JSON_HEADER_REDACTED_LA}\\?["']?\S`, "i") },
];

/** Names of every tripwire that still fires after redaction markers are removed. */
export function findResidualSensitiveData(text: string, learnedTerms: readonly string[] = []): string[] {
  // Tripwires see the text as-is (their lookaheads understand markers); only identity terms ignore markers.
  const hits = TRIPWIRES.filter((w) => w.test(text)).map((w) => w.name);
  const stripped = text.replace(MARKER_RE, " ");
  for (const term of learnedTerms) {
    if (new RegExp(`(?<![A-Za-z0-9])${escapeRegExp(term)}(?![A-Za-z0-9])`, "i").test(stripped)) {
      hits.push("learned-identity");
      break;
    }
  }
  return hits;
}

function verifyJsonText(jsonText: string, violations: Set<string>): boolean {
  let parsed: unknown;
  try {
    parsed = JSON.parse(jsonText);
  } catch {
    return false;
  }
  const strings: string[] = [];
  collectStrings(parsed, strings);
  for (const s of strings) for (const hit of findResidualSensitiveData(s)) violations.add(hit);
  for (const w of JSON_RAW_BACKSTOP_TRIPWIRES) if (w.test(jsonText)) violations.add(w.name);
  return true;
}

/** Verify a rendered export string (Markdown, JSON, or plain text) with the same rules used by buildCohortBundle. */
export function verifyExportText(text: string): string[] {
  const violations = new Set<string>();
  const trimmed = text.trim();
  if ((trimmed.startsWith("{") || trimmed.startsWith("[")) && verifyJsonText(trimmed, violations)) {
    return [...violations].sort();
  }

  // Split out top-level fenced ```json blocks so JSON backslash/newline escaping does not false-positive.
  const lines = text.split("\n");
  const plainLines: string[] = [];
  let inFenceLen = 0;
  let inJsonFence = false;
  let fenceLines: string[] = [];

  for (const line of lines) {
    if (inFenceLen === 0) {
      const open = /^(`{3,})([^\r\n]*)$/.exec(line);
      if (open) {
        inFenceLen = open[1].length;
        inJsonFence = open[2].trim().toLowerCase() === "json";
        if (inJsonFence) fenceLines = [];
        else plainLines.push(line);
        continue;
      }
      plainLines.push(line);
    } else {
      const close = /^(`{3,})[ \t]*\r?$/.exec(line);
      if (close && close[1].length >= inFenceLen) {
        if (inJsonFence) {
          const body = fenceLines.join("\n");
          if (!verifyJsonText(body, violations)) {
            for (const hit of findResidualSensitiveData(body)) violations.add(hit);
          }
          fenceLines = [];
        } else {
          plainLines.push(line);
        }
        inFenceLen = 0;
        inJsonFence = false;
      } else if (inJsonFence) {
        fenceLines.push(line);
      } else {
        plainLines.push(line);
      }
    }
  }
  if (inJsonFence && fenceLines.length > 0) plainLines.push(...fenceLines);
  for (const hit of findResidualSensitiveData(plainLines.join("\n"))) violations.add(hit);
  return [...violations].sort();
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

function fence(body: string, lang: string): string {
  const longest = Math.max(0, ...(body.match(/`+/g) ?? []).map((r) => r.length));
  const f = "`".repeat(Math.max(3, longest + 1));
  return `${f}${lang}\n${body}\n${f}`;
}

function summarize(counts: Partial<Record<RedactionCategory, number>>): RedactionSummary {
  const categories: RedactionSummary["categories"] = [];
  let total = 0;
  for (const category of Object.keys(counts).sort() as RedactionCategory[]) {
    const count = counts[category] ?? 0;
    if (count > 0) {
      categories.push({ category, count });
      total += count;
    }
  }
  return { total, categories };
}

/** Count for one category (0 when absent). */
export function redactionCount(summary: RedactionSummary, category: RedactionCategory): number {
  return summary.categories.find((c) => c.category === category)?.count ?? 0;
}

function escapeMarkdownTitle(text: string): string {
  return text.replace(new RegExp(`${MARKER_RE.source}|([\\\\!()\\[\\]])|(<)|(>)`, "g"), (m, md?: string, lt?: string, gt?: string) => {
    if (md) return `\\${md}`;
    if (lt) return "&lt;";
    if (gt) return "&gt;";
    return m;
  });
}

function renderMarkdown(data: CohortBundleData): string {
  const r = data.privacy.redactions;
  const cats = r.categories.map((c) => `${c.count}x ${c.category.toLowerCase()}`).join(", ");
  const lines = [
    `# Fleet Watch ${data.kind === "bug" ? "bug report" : "feedback"}`,
    "",
    `- Schema: \`${data.schema}\``,
    `- Generated: ${data.generatedAt}`,
    `- Title: ${data.title ? escapeMarkdownTitle(data.title) : "(none)"}`,
    `- Redactions applied: ${r.total}${cats ? ` (${cats})` : ""}`,
    "- Privacy: built locally on this device, redacted, and sent nowhere. You choose whether to share it.",
    "",
    "## Notes",
    "",
    data.notes ? fence(data.notes, "text") : "_(no notes)_",
    "",
    "## App state (redacted)",
    "",
    fence(JSON.stringify(data.appState ?? {}, null, 2), "json"),
    "",
  ];
  return lines.join("\n");
}

function isoOrNow(v: string | undefined): string {
  if (v) {
    const d = new Date(v);
    if (!Number.isNaN(d.getTime())) return d.toISOString();
  }
  return new Date().toISOString();
}

function fileStem(kind: CohortReportKind, iso: string): string {
  return `fleet-watch-${kind === "bug" ? "bug-report" : "feedback"}-${iso.slice(0, 10)}`;
}

// ---------------------------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------------------------

function isPlainObject(v: unknown): v is Record<string, unknown> {
  if (v === null || typeof v !== "object" || Array.isArray(v)) return false;
  const proto = Object.getPrototypeOf(v);
  return proto === Object.prototype || proto === null;
}

/** Build the redacted bundle. Throws CohortRedactionError if verification finds anything sensitive. */
export function buildCohortBundle(input: CohortBundleInput): CohortBundle {
  if (!isPlainObject(input)) throw new TypeError("invalid_input: input must be a plain object");
  if (input.kind !== "feedback" && input.kind !== "bug") {
    throw new TypeError("invalid_input: kind must be 'feedback' or 'bug'");
  }
  if (input.notes !== undefined && typeof input.notes !== "string") {
    throw new TypeError("invalid_input: notes must be a string");
  }
  if (input.title !== undefined && typeof input.title !== "string") {
    throw new TypeError("invalid_input: title must be a string");
  }
  if (input.appState !== undefined && !isPlainObject(input.appState)) {
    throw new TypeError("invalid_input: appState must be a plain object");
  }
  if (
    input.extraSensitiveTerms !== undefined &&
    (!Array.isArray(input.extraSensitiveTerms) || !input.extraSensitiveTerms.every((t) => typeof t === "string"))
  ) {
    throw new TypeError("invalid_input: extraSensitiveTerms must be an array of strings");
  }

  const L = COHORT_BUNDLE_LIMITS;
  const kind: CohortReportKind = input.kind;
  const generatedAt = isoOrNow(input.generatedAt);
  const scrubber = new Scrubber(input.extraSensitiveTerms ?? []);
  const walker = new Walker(scrubber);

  const truncate = (s: string, max: number): string => {
    if (s.length <= max) return s;
    scrubber.bump("TRUNCATED");
    return `${s.slice(0, max)}[Truncated]`;
  };

  // Pass A (+ structural): everything user-supplied goes through the same scrubber instance.
  const staged = {
    title: scrubber.text(truncate(input.title ?? "", L.maxTitleChars)).replace(/\s+/g, " ").trim(),
    notes: scrubber.text(truncate(input.notes ?? "", L.maxNotesChars)),
    appState: walker.clean(input.appState ?? {}, 0, new WeakSet()),
  };

  // Pass B: identities learned anywhere are removed everywhere.
  const stagedB = mapStrings(staged, (s) => scrubber.identity(s)) as typeof staged;

  const redactions = summarize(scrubber.counts);
  const data: CohortBundleData = {
    schema: COHORT_BUNDLE_SCHEMA,
    kind,
    generatedAt,
    title: stagedB.title,
    notes: stagedB.notes,
    appState: stagedB.appState,
    privacy: { localOnly: true, redactionVersion: COHORT_REDACTION_VERSION, redactions, verified: true },
  };
  const markdown = renderMarkdown(data);
  const json = JSON.stringify(data, null, 2);

  // Verification: payload strings (unescaped, including learned identities) plus both rendered export
  // formats through the exact same verifier used by the copy/save gate. Fail closed.
  const learned = [...scrubber.learned];
  const strings: string[] = [];
  collectStrings({ title: data.title, notes: data.notes, appState: data.appState }, strings);
  const violations = new Set<string>();
  // Learned identities are checked against payload strings only (not the static template wording).
  for (const text of strings) for (const hit of findResidualSensitiveData(text, learned)) violations.add(hit);
  for (const hit of verifyExportText(markdown)) violations.add(hit);
  for (const hit of verifyExportText(json)) violations.add(hit);
  if (violations.size > 0) throw new CohortRedactionError([...violations].sort());

  const stem = fileStem(kind, generatedAt);
  return { data, markdown, json, redactions, markdownFileName: `${stem}.md`, jsonFileName: `${stem}.json` };
}

/** Non-throwing wrapper for UI code: on any failure no bundle text is exposed. */
export function tryBuildCohortBundle(input: CohortBundleInput): CohortBundleResult {
  try {
    return { ok: true, bundle: buildCohortBundle(input) };
  } catch (err) {
    if (err instanceof CohortRedactionError) {
      return {
        ok: false,
        error: { code: "redaction_verification_failed", message: err.message, categories: [...err.categories] },
      };
    }
    return {
      ok: false,
      error: { code: "invalid_input", message: "The report could not be built from this input.", categories: [] },
    };
  }
}
