// Typed bridge for the "Diagnostics & License" panel (src-tauri/src/license_diag.rs), plus the deterministic demo
// data it falls back to outside the Fleet Watch window. Demo results are always flagged `demo: true`; a live Tauri
// error is never replaced by demo data.

import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri, isOfflineError, OFFLINE } from "./api";
import type { DiagnosticsExport, LicenseStatus } from "./types";

// ------------------------------------------------------------------------------------------------ wire types

/// Display fields of a license document; unverified unless the verifier said `licensed`.
export interface LicenseFields {
  plan: string | null;
  expiry: string | null;
  seats: number | null;
  features: string[];
}

export interface LicenseDetails extends LicenseFields {
  status: LicenseStatus;
  present: boolean;
  verified: boolean;
  verification_reason: string;
  /// SHA-256 fingerprint of the PUBLIC key only; no key material ever crosses the bridge.
  key_fingerprint: string | null;
}

/// Result of checking a pasted token. The token itself is never echoed back.
export interface LicenseTokenCheck extends LicenseFields {
  valid: boolean;
  reason: string;
}

export interface LicenseActivation {
  activated: boolean;
  check: LicenseTokenCheck;
  details: LicenseDetails | null;
}

export interface RedactionSummary {
  included_files: number;
  redacted_files: number;
  truncated_files: number;
  skipped_files: number;
  missing_files: number;
  original_bytes: number;
  included_bytes: number;
}

export interface ReportEntry {
  archive_path: string;
  status: string;
  redacted: boolean;
  truncated: boolean;
}

export interface DiagnosticsReport {
  export: DiagnosticsExport;
  sha256: string;
  sha256_verified: boolean;
  redaction: RedactionSummary;
  entries: ReportEntry[];
}

/// An action's value and whether it came from the offline demo.
export interface Outcome<T> {
  value: T;
  demo: boolean;
}

// ------------------------------------------------------------------------------------------------ commands

export const COMMANDS = {
  details: "get_license_details",
  verify: "verify_license_token",
  activate: "activate_license_token",
  report: "export_diagnostics_report",
} as const;

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isLiveTauri()) throw OFFLINE;
  return invoke<T>(command, args);
}

/// Run a live command; only a truly offline window (no Tauri) gets the demo value.
export async function withDemo<T>(live: () => Promise<T>, demo: () => T): Promise<Outcome<T>> {
  try {
    return { value: await live(), demo: false };
  } catch (err) {
    if (!isLiveTauri() && isOfflineError(err)) return { value: demo(), demo: true };
    throw err;
  }
}

export const licenseDiagApi = {
  details: () => call<LicenseDetails>(COMMANDS.details),
  verify: (token: string) => call<LicenseTokenCheck>(COMMANDS.verify, { token }),
  activate: (token: string) => call<LicenseActivation>(COMMANDS.activate, { token }),
  report: () => call<DiagnosticsReport>(COMMANDS.report),
};

export const verifyToken = (token: string) => withDemo(() => licenseDiagApi.verify(token), () => demoVerify(token));
export const activateToken = (token: string) =>
  withDemo(() => licenseDiagApi.activate(token), () => demoActivate(token));
export const exportReport = () => withDemo(licenseDiagApi.report, () => DEMO_REPORT);

// ------------------------------------------------------------------------------------------------ token screen

/// Mirrors license_diag.rs bounds so the demo rejects exactly what the live screen rejects.
export const MAX_LICENSE_BYTES = 16 * 1024;
export const MAX_TOKEN_CHARS = MAX_LICENSE_BYTES * 2;
export const TOKEN_PREFIX = "FWL1.";
const SECRET_KEY_MARKERS = ["private", "secret", "seed", "password", "passphrase"];
const PEM_PRIVATE_MARKER = "PRIVATE KEY";
const MAX_FEATURES = 16;
const FEATURE_RE = /^[a-z0-9_]{1,32}$/;
const EXPIRY_RE = /^[A-Za-z0-9:+\-. ]{1,40}$/;
const BASE64_RE = /^[A-Za-z0-9+/_-]*={0,2}$/;

export type ScreenResult = { ok: true; fields: LicenseFields } | { ok: false; reason: string };

function decodeBase64(text: string): string | null {
  const clean = text.replace(/\s+/g, "");
  if (!BASE64_RE.test(clean)) return null;
  const body = clean.replace(/=+$/, "").replace(/-/g, "+").replace(/_/g, "/");
  if (body.length % 4 === 1) return null;
  try {
    const binary = atob(body + "=".repeat((4 - (body.length % 4)) % 4));
    return new TextDecoder("utf-8", { fatal: true }).decode(Uint8Array.from(binary, (c) => c.charCodeAt(0)));
  } catch {
    return null;
  }
}

function carriesSecret(value: unknown): boolean {
  if (Array.isArray(value)) return value.some(carriesSecret);
  if (typeof value === "string") return value.toUpperCase().includes(PEM_PRIVATE_MARKER);
  if (value && typeof value === "object") {
    return Object.entries(value).some(
      ([k, v]) => SECRET_KEY_MARKERS.some((m) => k.toLowerCase().includes(m)) || carriesSecret(v),
    );
  }
  return false;
}

/// Decode and screen a pasted token (raw JSON, or base64/base64url JSON with an optional `FWL1.` prefix).
export function screenToken(token: string): ScreenResult {
  const trimmed = token.trim();
  if (!trimmed) return { ok: false, reason: "token_empty" };
  if (trimmed.length > MAX_TOKEN_CHARS) return { ok: false, reason: "token_too_large" };
  const text = trimmed.startsWith("{")
    ? trimmed
    : decodeBase64(trimmed.startsWith(TOKEN_PREFIX) ? trimmed.slice(TOKEN_PREFIX.length) : trimmed);
  if (text === null) return { ok: false, reason: "token_malformed" };
  if (new TextEncoder().encode(text).length > MAX_LICENSE_BYTES) return { ok: false, reason: "token_too_large" };
  let doc: unknown;
  try {
    doc = JSON.parse(text);
  } catch {
    return { ok: false, reason: "token_malformed" };
  }
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { ok: false, reason: "token_malformed" };
  if (carriesSecret(doc)) return { ok: false, reason: "token_contains_secret" };
  const d = doc as Record<string, unknown>;
  const plan = typeof d.edition === "string" && d.edition.trim() ? d.edition.trim().slice(0, 48) : null;
  const expiry = typeof d.expiry === "string" && EXPIRY_RE.test(d.expiry.trim()) ? d.expiry.trim() : null;
  if (!plan || !expiry) return { ok: false, reason: "token_malformed" };
  const seats = Number.isInteger(d.seats) && (d.seats as number) >= 0 ? (d.seats as number) : null;
  const features = Array.isArray(d.features)
    ? d.features.filter((f): f is string => typeof f === "string" && FEATURE_RE.test(f)).slice(0, MAX_FEATURES)
    : [];
  return { ok: true, fields: { plan, expiry, seats, features } };
}

// ------------------------------------------------------------------------------------------------ demo data

const NO_FIELDS: LicenseFields = { plan: null, expiry: null, seats: null, features: [] };

export const DEMO_LICENSE_FIELDS: LicenseFields = {
  plan: "Pro (demo)",
  expiry: "2027-12-31T00:00:00+00:00",
  seats: 5,
  features: ["pacing", "providers", "diagnostics"],
};

/// The only token the demo accepts as signed: base64url of the demo document with the `FWL1.` prefix.
export const DEMO_TOKEN =
  TOKEN_PREFIX +
  btoa(JSON.stringify({ schema: 1, edition: DEMO_LICENSE_FIELDS.plan, seats: DEMO_LICENSE_FIELDS.seats,
    expiry: DEMO_LICENSE_FIELDS.expiry, features: DEMO_LICENSE_FIELDS.features, signature: "demo" }))
    .replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

export const DEMO_LICENSE_DETAILS: LicenseDetails = {
  status: { enforced: false, mode: "unrestricted", reason: "enforcement_disabled" },
  present: true,
  verified: true,
  verification_reason: "license_valid",
  ...DEMO_LICENSE_FIELDS,
  key_fingerprint: "SHA256:3f1c:9a0e:52d4:b7e8:0c61:4a2f:d9b3:7e15",
};

/// Demo verification: structural screen first; only DEMO_TOKEN counts as signed (no signature is checked).
export function demoVerify(token: string): LicenseTokenCheck {
  const screened = screenToken(token);
  if (!screened.ok) return { valid: false, reason: screened.reason, ...NO_FIELDS };
  const valid = token.trim() === DEMO_TOKEN;
  return { valid, reason: valid ? "license_valid" : "demo_signature_not_checked", ...screened.fields };
}

export function demoActivate(token: string): LicenseActivation {
  const check = demoVerify(token);
  return check.valid
    ? { activated: true, check, details: DEMO_LICENSE_DETAILS }
    : { activated: false, check, details: null };
}

export const DEMO_REPORT: DiagnosticsReport = {
  export: {
    file_name: "fleet-watch-diagnostics-1764867600.zip",
    folder_label: "Downloads",
    included_count: 6,
    skipped_count: 1,
    missing_count: 2,
    zip_bytes: 18_432,
  },
  sha256: "9c4b1f7d2e8a6035b1d4c7e9f0a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4",
  sha256_verified: true,
  redaction: {
    included_files: 6,
    redacted_files: 6,
    truncated_files: 1,
    skipped_files: 1,
    missing_files: 2,
    original_bytes: 412_160,
    included_bytes: 61_440,
  },
  entries: [
    { archive_path: "config.json", status: "included", redacted: true, truncated: false },
    { archive_path: "daemon/status.json", status: "included", redacted: true, truncated: false },
    { archive_path: "daemon/events.tail.jsonl", status: "included", redacted: true, truncated: true },
    { archive_path: "license.json", status: "missing", redacted: false, truncated: false },
  ],
};
