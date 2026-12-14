// Pure display rules, unit-tested in format.test.ts. Unknown values render as "?", never as 0.

import type { AuthMode, BurnPolicy, Health, LicenseMode, ShellError } from "./types";

/// A single unknown metric. Fail-closed: never 0 or 0%.
export const UNKNOWN = "?";
/// A whole metric, panel or source that could not be read.
export const UNAVAILABLE = "Unavailable";
/// Points either side of even pace that still count as on pace.
export const PACE_TOLERANCE_PTS = 3;
const SECOND_MS = 1000;
const MINUTE_S = 60;
const HOUR_S = 60 * MINUTE_S;
const DAY_S = 24 * HOUR_S;
const KIB = 1024;

export function pct(value: number | null | undefined): string {
  return typeof value === "number" && Number.isFinite(value) ? `${Math.round(value)}%` : UNKNOWN;
}

/// Width for a meter bar, clamped to 0-100; null keeps the bar empty and marked unknown.
export function barWidth(value: number | null | undefined): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return Math.min(100, Math.max(0, value));
}

export function millions(value: number | null | undefined): string {
  return typeof value === "number" && Number.isFinite(value) ? `${value.toFixed(1)}M` : UNKNOWN;
}

/// "2h 05m" style time left until an ISO instant; "now" once passed; unknown for a missing or bad time.
export function countdown(iso: string | null | undefined, nowMs: number): string {
  if (!iso) return UNKNOWN;
  const at = Date.parse(iso);
  if (Number.isNaN(at)) return UNKNOWN;
  const left = Math.floor((at - nowMs) / SECOND_MS);
  if (left <= 0) return "now";
  const d = Math.floor(left / DAY_S);
  const h = Math.floor((left % DAY_S) / HOUR_S);
  const m = Math.floor((left % HOUR_S) / MINUTE_S);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
  return m > 0 ? `${m}m` : "<1m";
}

export function age(seconds: number | null | undefined): string {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) return UNKNOWN;
  if (seconds < MINUTE_S) return `${Math.round(seconds)}s ago`;
  if (seconds < HOUR_S) return `${Math.round(seconds / MINUTE_S)}m ago`;
  return `${Math.round(seconds / HOUR_S)}h ago`;
}

export type Pace = "under" | "even" | "over" | "unknown";

/// Weekly use against even pace (the share of the week elapsed).
export function paceOf(used: number | null | undefined, even: number | null | undefined): Pace {
  if (typeof used !== "number" || typeof even !== "number" || !Number.isFinite(used) || !Number.isFinite(even)) {
    return "unknown";
  }
  const gap = used - even;
  if (gap > PACE_TOLERANCE_PTS) return "over";
  if (gap < -PACE_TOLERANCE_PTS) return "under";
  return "even";
}

export const PACE_LABEL: Record<Pace, string> = {
  under: "Under pace",
  even: "On pace",
  over: "Over pace",
  unknown: "Pace unknown",
};

export const HEALTH_LABEL: Record<Health, string> = {
  running: "Running",
  degraded: "Degraded",
  stale: "Stale",
  unknown: "Unknown",
};

export const AUTH_LABEL: Record<AuthMode, string> = {
  subscription: "Subscription",
  api_key_env: "API Key (env)",
  local: "Local",
};

export const BURN_LABEL: Record<BurnPolicy, string> = {
  task_aligned: "Task-aligned",
  higher_effort: "Higher effort",
  highest: "Highest",
};

export const BURN_POLICIES: BurnPolicy[] = ["task_aligned", "higher_effort", "highest"];

export const LICENSE_LABEL: Record<LicenseMode, string> = {
  unrestricted: "Unrestricted",
  licensed: "Licensed",
  read_only_grace: "Read-only grace",
  unknown: "Unknown",
};

/// "license_valid" -> "License valid".
export function reasonText(code: string): string {
  const words = code.replace(/_/g, " ").trim();
  return words ? words[0].toUpperCase() + words.slice(1) : UNKNOWN;
}

export function bytes(n: number): string {
  if (n < KIB) return `${n} B`;
  if (n < KIB * KIB) return `${(n / KIB).toFixed(1)} KB`;
  return `${(n / (KIB * KIB)).toFixed(1)} MB`;
}

/// A command rejection as the user sees it: the fixed message from Rust, or a generic line for anything else.
export function errorText(error: unknown): string {
  const e = error as Partial<ShellError> | null;
  return e && typeof e.message === "string" && typeof e.code === "string" ? e.message : "Fleet Watch could not be reached.";
}

/// Rejection text for a failed save: the daemon's reason plus its machine code when the page talks to the daemon over HTTP.
export function saveErrorText(error: unknown): string {
  const e = error as { daemon_code?: unknown } | null;
  const base = errorText(error);
  return e && typeof e.daemon_code === "string" ? `${base} (${e.daemon_code})` : base;
}

/// Machine error code from a ShellError rejection, or null for unknown shapes.
export function errorCode(error: unknown): string | null {
  const e = error as Partial<ShellError> | null;
  return e && typeof e.code === "string" && typeof e.message === "string" ? e.code : null;
}
