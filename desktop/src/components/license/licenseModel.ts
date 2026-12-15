// Edition status + offline `license.json` import screen for the Desktop license card.
//
// Mirrors rust/crates/fw-core/src/license.rs (and `tools/release.py license verify`): a license is a
// JSON object `{schema, customer, edition, seats, expiry, signature}`; extra fields are allowed.
// This module only SCREENS a pasted file (strict JSON + field shape). It cannot check the Ed25519
// signature, so a screened license is always `unverified` until the Rust verifier says otherwise.
//
// Pricing rule (Ariel): a one-time purchase never locks local features. Expired updates fall back to
// the perpetual license, and an unverified or invalid file only loses the commercial edition label.

/// `LICENSE_SCHEMA_VERSION` in license.rs.
export const LICENSE_SCHEMA_VERSION = 1;
/// `MAX_LICENSE_BYTES` in license.rs and tools/release.py.
export const MAX_LICENSE_BYTES = 16 * 1024;
/// `MAX_DEPTH` in fw-core json.rs (strict parser nesting limit).
export const MAX_JSON_DEPTH = 128;
/// `SIGNATURE_LEN` (64 bytes) in license.rs, as hex digits.
export const SIGNATURE_HEX_DIGITS = 64 * 2;
/// The exact minted expiry form `YYYY-MM-DDTHH:MM:SSZ`.
const EXPIRY_PATTERN = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})Z$/;
const UTF8_BOM = "\uFEFF";
const MS_PER_SECOND = 1000;
/// Python `str.isspace` (license.rs `py_space`): Unicode whitespace plus U+001C..U+001F.
const PY_SPACE = /[\s\u001c-\u001f]/gu;
/// Text that marks a pasted signing key rather than a license; the import refuses it.
/// Key-name fragments that mark secret material (licenseDiagApi.ts + license_diag.rs, plus "signing").
const SECRET_KEY_MARKERS = ["private", "secret", "seed", "password", "passphrase", "signing"];
const PEM_PRIVATE_MARKER = "PRIVATE KEY";
const PRIVATE_KEY_MARKERS = [/PRIVATE KEY/i, /"(?:private_key|secret_key|seed|signing_key)"\s*:/i];

/// The signed, displayable fields of a license (the signature is never kept or shown).
export interface LicenseFields {
  schema: number;
  customer: string;
  edition: string;
  seats: number;
  /// Exactly as signed, e.g. `2030-01-01T00:00:00Z`.
  expiry: string;
  expiryUnixSecs: number;
}

/// The Rust verifier's outcome (`LicenseStatus`), plus `unverified` for a file not yet checked.
export type LicenseVerification = "valid" | "expired" | "invalid" | "unverified";

export interface LicenseSnapshot {
  fields: LicenseFields | null;
  verification: LicenseVerification;
}

/// Shown in place of the customer (a name or e-mail): the card never renders an unverified file's customer.
export const LICENSE_CUSTOMER_HIDDEN = "Not shown";

/// `fields` with the customer replaced by `LICENSE_CUSTOMER_HIDDEN`, for anything kept or displayed.
export function redactLicenseFields(fields: LicenseFields): LicenseFields {
  return { ...fields, customer: LICENSE_CUSTOMER_HIDDEN };
}

export type LicenseStateKind =
  | "personal_fallback"
  | "commercial_active"
  | "updates_expired_fallback"
  | "unverified_invalid";

export interface LicenseState {
  kind: LicenseStateKind;
  label: string;
  detail: string;
  tone: "ok" | "info" | "warn";
  /// Always true: no license outcome removes local features.
  localFeaturesAvailable: true;
  updatesIncluded: boolean;
}

export const LICENSE_STATE_COPY: Record<LicenseStateKind, Omit<LicenseState, "kind" | "localFeaturesAvailable">> = {
  personal_fallback: {
    label: "Personal / Perpetual Fallback",
    detail: "No commercial license installed. Every local feature stays on for personal use.",
    tone: "info",
    updatesIncluded: false,
  },
  commercial_active: {
    label: "Commercial Active",
    detail: "Signed commercial license verified offline. Updates are included until the expiry date.",
    tone: "ok",
    updatesIncluded: true,
  },
  updates_expired_fallback: {
    label: "Updates Expired — Perpetual Fallback Active",
    detail: "Your update window ended. Everything you bought keeps working locally; renew only for new updates.",
    tone: "warn",
    updatesIncluded: false,
  },
  unverified_invalid: {
    label: "Unverified / Invalid",
    detail: "This license could not be verified. Local features stay on; the commercial edition is not applied.",
    tone: "warn",
    updatesIncluded: false,
  },
};

/// Map the verifier's outcome to the card state. `nowUnixSecs` also catches a `valid` result that
/// went stale while the app stayed open; it never moves a license the other way.
export function deriveLicenseState(snapshot: LicenseSnapshot | null, nowUnixSecs: number): LicenseState {
  const kind = stateKind(snapshot, nowUnixSecs);
  return { kind, ...LICENSE_STATE_COPY[kind], localFeaturesAvailable: true };
}

function stateKind(snapshot: LicenseSnapshot | null, nowUnixSecs: number): LicenseStateKind {
  if (!snapshot) return "personal_fallback";
  const { fields, verification } = snapshot;
  if (!fields) return "unverified_invalid";
  if (verification === "expired") return "updates_expired_fallback";
  // Fail closed: only an explicit "valid" with finite timestamps can be commercial_active.
  if (verification !== "valid" || !Number.isFinite(nowUnixSecs) || !Number.isFinite(fields.expiryUnixSecs)) {
    return "unverified_invalid";
  }
  if (nowUnixSecs >= fields.expiryUnixSecs) return "updates_expired_fallback";
  return "commercial_active";
}

/// Walk parsed JSON (keys are already unescaped, so `\u0070rivate` is caught) for secret-looking keys
/// or PEM private-key text in any string value.
function carriesSecret(value: JsonValue): boolean {
  if (Array.isArray(value)) return value.some(carriesSecret);
  if (typeof value === "string") return value.toUpperCase().includes(PEM_PRIVATE_MARKER);
  if (isObject(value)) {
    return Object.entries(value).some(
      ([k, v]) => SECRET_KEY_MARKERS.some((m) => k.toLowerCase().includes(m)) || carriesSecret(v),
    );
  }
  return false;
}

// ---------------------------------------------------------------------------------------------
// Import screen

export type LicenseImportError =
  | "empty"
  | "too_large"
  | "private_key"
  | "malformed_json"
  | "not_an_object"
  | "bad_schema"
  | "bad_customer"
  | "bad_edition"
  | "bad_expiry"
  | "bad_signature_field"
  | "bad_seats"
  | "bad_expiry_format"
  | "bad_signature_encoding"
  | "import_refused"
  | "import_unreachable";

/// Fixed messages; none ever includes any part of the pasted text.
export const LICENSE_IMPORT_MESSAGES: Record<LicenseImportError, string> = {
  empty: "Paste the contents of your license.json file.",
  too_large: `License files are at most ${MAX_LICENSE_BYTES / 1024} KiB.`,
  private_key: "That looks like a signing key, not a license. Never paste private keys here.",
  malformed_json: "This is not valid JSON (check for duplicate keys, trailing commas or extra text).",
  not_an_object: "A license must be a single JSON object.",
  bad_schema: `Unsupported license schema (expected ${LICENSE_SCHEMA_VERSION}).`,
  bad_customer: "The customer field must be a non-empty string.",
  bad_edition: "The edition field must be a non-empty string.",
  bad_expiry: "The expiry field must be a non-empty string.",
  bad_signature_field: "The signature field must be a non-empty string.",
  bad_seats: "Seats must be a whole number of at least 1.",
  bad_expiry_format: "Expiry must look like 2030-01-01T00:00:00Z.",
  bad_signature_encoding: `The signature must be ${SIGNATURE_HEX_DIGITS} hex digits.`,
  import_refused: "The license was not imported: the daemon refused it or could not confirm it. Nothing changed.",
  import_unreachable: "The license was not imported: the Fleet Watch daemon could not be reached. Nothing changed.",
};

/// Error codes (`ShellError` / Tauri `IpcError`) meaning the daemon was never reached, so nothing was checked.
const UNREACHABLE_IMPORT_CODES: ReadonlySet<string> = new Set([
  "offline", "unconfigured", "daemon_absent", "daemon_http_disabled", "daemon_invalid_endpoint", "daemon_unreachable",
]);

/// A failed daemon import as a fixed-text result; the error's own text is never shown.
export function importFailureResult(error: unknown): LicenseImportResult {
  const code = typeof error === "object" && error !== null ? (error as { code?: unknown }).code : undefined;
  return fail(typeof code === "string" && UNREACHABLE_IMPORT_CODES.has(code) ? "import_unreachable" : "import_refused");
}

export type LicenseImportResult =
  | { ok: true; fields: LicenseFields; verification: "unverified" }
  | { ok: false; error: LicenseImportError; message: string };

const fail = (error: LicenseImportError): LicenseImportResult => ({
  ok: false,
  error,
  message: LICENSE_IMPORT_MESSAGES[error],
});

/// Screen a pasted `license.json` in the order license.rs checks it. The result is `unverified`:
/// only the Rust verifier can check the signature.
export function screenLicenseText(text: string): LicenseImportResult {
  if (text.trim() === "") return fail("empty");
  if (new TextEncoder().encode(text).length > MAX_LICENSE_BYTES) return fail("too_large");
  if (PRIVATE_KEY_MARKERS.some((marker) => marker.test(text))) return fail("private_key");
  const body = text.startsWith(UTF8_BOM) ? text.slice(UTF8_BOM.length) : text;
  let doc: JsonValue;
  try {
    doc = parseStrictJson(body);
  } catch {
    return fail("malformed_json");
  }
  if (carriesSecret(doc)) return fail("private_key");
  if (!isObject(doc)) return fail("not_an_object");
  if (jsonUint(doc.schema) !== LICENSE_SCHEMA_VERSION) return fail("bad_schema");
  const seats = jsonUint(doc.seats);
  if (seats === null || seats < 1) return fail("bad_seats");
  const customer = textField(doc.customer);
  if (customer === null) return fail("bad_customer");
  const edition = textField(doc.edition);
  if (edition === null) return fail("bad_edition");
  const expiry = textField(doc.expiry);
  if (expiry === null) return fail("bad_expiry");
  const signature = textField(doc.signature);
  if (signature === null) return fail("bad_signature_field");
  const expiryUnixSecs = parseExpiry(expiry);
  if (expiryUnixSecs === null) return fail("bad_expiry_format");
  if (!isSignatureHex(signature)) return fail("bad_signature_encoding");
  return {
    ok: true,
    verification: "unverified",
    fields: { schema: LICENSE_SCHEMA_VERSION, customer, edition, seats, expiry, expiryUnixSecs },
  };
}

/// license.rs `parse_expiry`: the exact minted form naming a real instant, year 0001..=9999.
export function parseExpiry(raw: string): number | null {
  const m = EXPIRY_PATTERN.exec(raw);
  if (!m) return null;
  const [year, month, day, hour, minute, second] = m.slice(1).map(Number);
  if (year === 0 || hour > 23 || minute > 59 || second > 59) return null;
  const date = new Date(0);
  date.setUTCFullYear(year, month - 1, day);
  date.setUTCHours(hour, minute, second, 0);
  if (date.getUTCFullYear() !== year || date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day) return null;
  return Math.floor(date.getTime() / MS_PER_SECOND);
}

/// Python `ed25519.from_hex` as license.rs uses it: whitespace dropped, then exactly 64 bytes of hex.
function isSignatureHex(raw: string): boolean {
  const compact = raw.replace(PY_SPACE, "");
  return compact.length === SIGNATURE_HEX_DIGITS && /^[0-9a-fA-F]+$/.test(compact);
}

/// license.rs `text_field`: a string that is not blank.
function textField(value: JsonValue | undefined): string | null {
  return typeof value === "string" && value.replace(PY_SPACE, "") !== "" ? value : null;
}

/// license.rs `json_uint`: a non-negative integer token (not `1.0`, `1e0`, a bool or a string).
/// Values past `Number.MAX_SAFE_INTEGER` are refused rather than rounded.
function jsonUint(value: JsonValue | undefined): number | null {
  if (!(value instanceof JsonNumber) || !/^(?:0|[1-9]\d*)$/.test(value.raw)) return null;
  const n = Number(value.raw);
  return Number.isSafeInteger(n) ? n : null;
}

// ---------------------------------------------------------------------------------------------
// Strict JSON (RFC 8259, like fw-core json.rs): no duplicate keys, bounded depth, raw number tokens.

/// A number kept as its source token so integer checks see exactly what was written.
export class JsonNumber {
  constructor(readonly raw: string) {}
}
export type JsonValue = null | boolean | string | JsonNumber | JsonValue[] | { [key: string]: JsonValue };

function isObject(value: JsonValue): value is { [key: string]: JsonValue } {
  return typeof value === "object" && value !== null && !Array.isArray(value) && !(value instanceof JsonNumber);
}

const NUMBER_TOKEN = /-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/y;
const STRING_TOKEN = /"(?:[^"\\\u0000-\u001f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"/y;
const WHITESPACE = /[ \t\n\r]*/y;
const LITERALS: ReadonlyArray<readonly [string, JsonValue]> = [["true", true], ["false", false], ["null", null]];

/// Throws on any deviation from strict JSON. Exported for tests.
export function parseStrictJson(text: string): JsonValue {
  let pos = 0;
  const skip = () => {
    WHITESPACE.lastIndex = pos;
    WHITESPACE.exec(text);
    pos = WHITESPACE.lastIndex;
  };
  const token = (re: RegExp): string => {
    re.lastIndex = pos;
    const m = re.exec(text);
    if (!m) throw new SyntaxError("bad token");
    pos = re.lastIndex;
    return m[0];
  };
  const expect = (char: string) => {
    if (text[pos] !== char) throw new SyntaxError(`expected ${char}`);
    pos += 1;
  };
  const value = (depth: number): JsonValue => {
    if (depth > MAX_JSON_DEPTH) throw new SyntaxError("too deep");
    skip();
    const c = text[pos];
    if (c === "{") {
      pos += 1;
      const obj: { [key: string]: JsonValue } = Object.create(null);
      const seen = new Set<string>();
      skip();
      if (text[pos] === "}") {
        pos += 1;
        return obj;
      }
      for (;;) {
        skip();
        const key = JSON.parse(token(STRING_TOKEN)) as string;
        if (seen.has(key)) throw new SyntaxError("duplicate key");
        seen.add(key);
        skip();
        expect(":");
        obj[key] = value(depth + 1);
        skip();
        if (text[pos] === ",") pos += 1;
        else if (text[pos] === "}") {
          pos += 1;
          return obj;
        } else throw new SyntaxError("expected , or }");
      }
    }
    if (c === "[") {
      pos += 1;
      const arr: JsonValue[] = [];
      skip();
      if (text[pos] === "]") {
        pos += 1;
        return arr;
      }
      for (;;) {
        arr.push(value(depth + 1));
        skip();
        if (text[pos] === ",") pos += 1;
        else if (text[pos] === "]") {
          pos += 1;
          return arr;
        } else throw new SyntaxError("expected , or ]");
      }
    }
    if (c === '"') return JSON.parse(token(STRING_TOKEN)) as string;
    for (const [word, parsed] of LITERALS) {
      if (text.startsWith(word, pos)) {
        pos += word.length;
        return parsed;
      }
    }
    const raw = token(NUMBER_TOKEN);
    if (!Number.isFinite(Number(raw))) throw new SyntaxError("non-finite number");
    return new JsonNumber(raw);
  };
  const doc = value(1);
  skip();
  if (pos !== text.length) throw new SyntaxError("trailing data");
  return doc;
}

// ---------------------------------------------------------------------------------------------
// Tauri bridge

/// Tauri command that runs the Rust Ed25519 verifier on pasted license text.
export const VERIFY_LICENSE_COMMAND = "verify_license_text";
/// Injected transport, normally `invoke` from `@tauri-apps/api/core`; tests pass a stub.
export type LicenseFetcher = (command: string, args: { licenseText: string }) => Promise<unknown>;
const VERIFIED_OUTCOMES: ReadonlySet<string> = new Set(["valid", "expired", "invalid"]);

/// Ask the daemon/Rust verifier for the signature outcome of `rawJson`. Fail-closed: a file that fails
/// screening is `invalid`; an unreachable verifier or an unrecognised reply leaves the screened file
/// `unverified`. None of these outcomes removes a local feature (see `deriveLicenseState`).
export async function verifyLicenseViaDaemon(rawJson: string, fetcher: LicenseFetcher): Promise<LicenseSnapshot> {
  const screened = screenLicenseText(rawJson);
  if (!screened.ok) return { fields: null, verification: "invalid" };
  let reply: unknown;
  try {
    reply = await fetcher(VERIFY_LICENSE_COMMAND, { licenseText: rawJson });
  } catch {
    return { fields: screened.fields, verification: "unverified" };
  }
  const outcome = typeof reply === "string" ? reply : (reply as { verification?: unknown } | null)?.verification;
  const verification =
    typeof outcome === "string" && VERIFIED_OUTCOMES.has(outcome) ? (outcome as LicenseVerification) : "unverified";
  return { fields: screened.fields, verification };
}

/// `2030-01-01T00:00:00Z` → `2030-01-01 00:00 UTC` (fixed, locale-independent).
export function formatExpiry(fields: LicenseFields): string {
  return `${fields.expiry.slice(0, 10)} ${fields.expiry.slice(11, 16)} UTC`;
}
