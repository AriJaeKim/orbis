// Step 9: opt-in live source over fw-daemon's bearer-authenticated loopback HTTP API.
// Rust (src-tauri/src/daemon_client.rs) is authoritative: it reads local-api.json, dials 127.0.0.1 only and never
// returns the bearer token. When live data is not available it returns the file snapshot plus a fixed reason code.
// Live values are passed through untouched, so an unknown (null) value is never shown as 0.

import { V1_ROUTES } from "./generated/v1-client";
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri, isOfflineError } from "./api";
import { browserGetDaemonLiveView, shouldUseBrowserDaemonTransport } from "./browserDaemonTransport";
import { finite, isObj, text, type Obj } from "./daemonValues";
import type { FailureKind } from "./connectionRuntime";
import type { DashboardSnapshot, Health, MeterRow, WatcherState } from "./types";

export * from "./daemonErrors";
export * from "./daemonThreads";

export type LiveSource = "live" | "snapshot";

export type DaemonFallbackReason =
  | "absent"
  | "http_disabled"
  | "invalid_endpoint"
  | "unreachable"
  | "unauthorized"
  | "http_error"
  | "response_too_large"
  | "malformed_response"
  | "schema_mismatch";

export interface DaemonLiveView {
  source: LiveSource;
  fallback_reason: DaemonFallbackReason | null;
  status: Record<string, unknown> | null;
  pacing: Record<string, unknown> | null;
  providers: unknown;
  snapshot: DashboardSnapshot | null;
}

const FALLBACK_TEXT: Record<DaemonFallbackReason, string> = {
  absent: "Live daemon not running; showing the saved snapshot.",
  http_disabled: "Live daemon API is switched off; showing the saved snapshot.",
  invalid_endpoint: "Live daemon endpoint record is invalid; showing the saved snapshot.",
  unreachable: "Live daemon did not answer; showing the saved snapshot.",
  unauthorized: "Live daemon refused this window; showing the saved snapshot.",
  http_error: "Live daemon reported an error; showing the saved snapshot.",
  response_too_large: "Live daemon reply was too large; showing the saved snapshot.",
  malformed_response: "Live daemon reply was unreadable; showing the saved snapshot.",
  schema_mismatch: "Live daemon version does not match this window; showing the saved snapshot.",
};

/** Opt-in: the existing get_dashboard_snapshot stays the default source. */
export function getDaemonLiveView(): Promise<DaemonLiveView> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetDaemonLiveView();
  }
  return invoke<DaemonLiveView>("get_daemon_live_view");
}

/** One line describing where the shown data came from. */
export function liveSourceText(view: Pick<DaemonLiveView, "source" | "fallback_reason">): string {
  if (view.source === "live") return "Live from the local daemon.";
  return view.fallback_reason ? FALLBACK_TEXT[view.fallback_reason] : "Showing the saved snapshot.";
}

/** A live pacing number, or null when the daemon does not know it. Never coerces unknown to 0. */
export function livePacingNumber(view: DaemonLiveView, field: string): number | null {
  const v = view.pacing?.[field];
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

// Step 10: the dashboard prefers the live view and falls back to the file snapshot. Everything below is pure and
// unit-tested in liveSource.test.tsx.

/** Where the dashboard's numbers came from. "demo" only outside the Fleet Watch window. */
export type DataSourceKind = "live" | "snapshot" | "demo";

export interface DataSource {
  kind: DataSourceKind;
  /** Fixed, user-facing text only (never a token, path or raw error); null for live data. */
  reason: string | null;
}

export interface SourcedSnapshot {
  snapshot: DashboardSnapshot;
  source: DataSource;
  /** Clock used to interpret the live response's age, before other panel requests settle. */
  receivedAtMs?: number;
  /** Raw `/v1/status` object from a live daemon view so release/flowchart panels avoid a second fetch. */
  liveStatus?: Record<string, unknown> | null;
}

/** Badge text per source. */
export const SOURCE_LABEL: Record<DataSourceKind, string> = { live: "Live API", snapshot: "Snapshot", demo: "Demo" };
/** Shown when get_daemon_live_view itself failed and the plain snapshot command was used instead. */
export const LIVE_VIEW_FAILED_TEXT = "Live daemon view could not be read; showing the saved snapshot.";
/** Shown in place of a reason when the data is demo data. */
export const DEMO_SOURCE_TEXT = "Not running inside the Fleet Watch window; showing demo data.";
/** Header line for live data, which has no snapshot file behind it. */
export const LIVE_SNAPSHOT_TEXT = "Live daemon data";
const LIVE_SCHEMA = 1;
const HEALTH_VALUES: readonly Health[] = ["running", "degraded", "stale", "unknown"];
const WATCHER_VALUES: readonly WatcherState[] = ["running", "not_running", "unknown"];


/** Live value for `field`: pacing wins over status only when pacing actually carries the key. */
function liveField(view: DaemonLiveView, field: string): unknown {
  if (view.pacing && Object.prototype.hasOwnProperty.call(view.pacing, field)) return view.pacing[field];
  return view.status && Object.prototype.hasOwnProperty.call(view.status, field) ? view.status[field] : undefined;
}

/** fw-cli status.rs display names for provider keys. */
const PROVIDER_NAMES: Record<string, string> = {
  claude: "Claude", anthropic: "Claude", codex: "Codex", openai: "Codex", gemini: "Gemini",
  antigravity_claude: "Antigravity Claude", openrouter: "OpenRouter",
};
const FIVE_HOUR_MIN = 300;
const WEEK_MIN = 10080;
const MAX_PCT = 100;
const MS_PER_S = 1000;
/** A daemon timestamp more than this far in the future is treated as unknown (clock skew allowance). */
const FUTURE_SKEW_MS = 5_000;
/** fw-cli DEFAULT_INTERVAL_S and the stale floor used by derived live health. */
const DEFAULT_INTERVAL_S = 60;
const STALE_MIN_S = 300;
const STALE_INTERVALS = 3;
/** GUI-only extension (kept out of types.ts, which mirrors contract.rs): true when the live reply had no meters. */
export type LiveDashboardSnapshot = DashboardSnapshot & { meters_unavailable?: boolean };

/** True only for live data whose reply carried no meters at all. */
export function metersUnavailable(s: DashboardSnapshot): boolean {
  return (s as LiveDashboardSnapshot).meters_unavailable === true;
}

/** Shown when the live API reply carries no meters at all (it is not evidence that none are configured). */
export const LIVE_METERS_UNAVAILABLE_TEXT = "Meters unavailable from the live API.";

function providerName(source: string): string {
  const key = source.toLowerCase();
  return PROVIDER_NAMES[key] ?? (key.length > 0 ? key[0].toUpperCase() + key.slice(1) : "Provider");
}

/** Epoch ms of an RFC3339 string, or null. */
function parseTime(v: unknown): number | null {
  const t = text(v);
  if (t === null) return null;
  const ms = Date.parse(t);
  return Number.isFinite(ms) ? ms : null;
}

/** Supported saved-epoch bounds in seconds (0001-01-01..9999-12-31); mirrors status.rs MIN/MAX_SAVED_EPOCH. */
export const MIN_SAVED_EPOCH = -62_135_596_800;
export const MAX_SAVED_EPOCH = 253_402_300_799;

/**
 * Epoch ms of a reset value (epoch seconds or RFC3339), or null when absent, non-finite or outside the supported
 * bounds. An invalid reset makes only its own window unknown; it must never reach Date.toISOString (RangeError).
 */
function resetMs(win: Obj): number | null {
  const raw = win.resets_at_epoch ?? win.resets_at;
  const secs = finite(raw);
  const ms = secs !== null ? secs * MS_PER_S : parseTime(raw);
  if (ms === null || !Number.isFinite(ms)) return null;
  const s = ms / MS_PER_S;
  return s >= MIN_SAVED_EPOCH && s <= MAX_SAVED_EPOCH ? ms : null;
}

/** A window's current percent: in range, not reset, and its reset (when given) still ahead. Mirrors status.rs. */
function windowPct(win: Obj | null, nowMs: number): number | null {
  if (win === null) return null;
  const pct = finite(win.pct);
  if (pct === null || pct < 0 || pct > MAX_PCT) return null;
  if (win.reset_passed !== undefined && win.reset_passed !== false) return null;
  if ((win.resets_at_epoch ?? win.resets_at) != null) {
    const reset = resetMs(win);
    if (reset === null || reset <= nowMs) return null;
  }
  return pct;
}

function firstWindow(entry: Obj, keys: readonly string[]): Obj | null {
  for (const k of keys) {
    const w = entry[k];
    if (isObj(w)) return w;
  }
  return null;
}

/** Codex: the single primary/secondary window whose window_min matches. */
function codexWindow(entry: Obj, minutes: number): Obj | null {
  const hits = ["primary", "secondary"]
    .map((k) => entry[k])
    .filter((w): w is Obj => isObj(w) && finite(w.window_min) === minutes);
  return hits.length === 1 ? hits[0] : null;
}

function isoOrNull(ms: number | null): string | null {
  if (ms === null || !Number.isFinite(ms)) return null;
  const d = new Date(ms);
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
}

/** One provider-keyed daemon meter entry (fw-cli status.rs meter_rows) as a dashboard row. */
function mapMeterEntry(source: string, entry: unknown, nowMs: number): MeterRow {
  const name = providerName(source);
  if (!isObj(entry)) {
    return { name, source, five_hour: null, week: null, resets_at: null, as_of: null, live: false, note: "not connected yet" };
  }
  const codex = source === "codex";
  const fiveWin = codex ? codexWindow(entry, FIVE_HOUR_MIN) : firstWindow(entry, ["five_hour", "primary"]);
  const weekWin = codex ? codexWindow(entry, WEEK_MIN) : firstWindow(entry, ["seven_day", "weekly", "secondary"]);
  const five = windowPct(fiveWin, nowMs);
  const week = windowPct(weekWin, nowMs);
  const fresh = entry.ok === true && entry.stale === false;
  const live = fresh && (five !== null || week !== null);
  return {
    name,
    source,
    five_hour: five,
    week,
    resets_at: five !== null && fiveWin !== null ? isoOrNull(resetMs(fiveWin)) : null,
    as_of: text(entry.as_of),
    live,
    note: live ? null : fresh ? "no current window" : "not live",
  };
}

/** An already-shaped dashboard row (array form). */
function mapMeterRow(row: unknown): MeterRow[] {
  if (!isObj(row)) return [];
  const name = text(row.name);
  const source = text(row.source);
  if (name === null || source === null) return [];
  return [{
    name,
    source,
    five_hour: finite(row.five_hour),
    week: finite(row.week),
    resets_at: text(row.resets_at),
    as_of: text(row.as_of),
    live: row.live === true,
    note: text(row.note),
  }];
}

/** Meters as an array of rows or as fw-daemon's provider-keyed map; null when the reply carries none. */
function liveMeters(value: unknown, nowMs: number): MeterRow[] | null {
  if (Array.isArray(value)) return value.flatMap(mapMeterRow);
  if (isObj(value)) return Object.entries(value).map(([source, entry]) => mapMeterEntry(source, entry, nowMs));
  return null;
}

/** Seconds since a stamp; small skew clamps to 0, more than FUTURE_SKEW_MS ahead or unparseable is null. */
function ageSeconds(stampMs: number | null, nowMs: number): number | null {
  if (stampMs === null) return null;
  const diff = nowMs - stampMs;
  if (diff < -FUTURE_SKEW_MS) return null;
  return Math.max(0, diff) / MS_PER_S;
}

/** Health from the raw daemon reply when it does not send one. "running" is the dashboard's healthy state. */
function deriveHealth(error: string | null, ageS: number | null, intervalS: number | null): Health {
  if (error !== null && error.trim().length > 0) return "degraded";
  if (ageS === null) return "unknown";
  const interval = intervalS !== null && intervalS > 0 ? intervalS : DEFAULT_INTERVAL_S;
  return ageS > Math.max(STALE_MIN_S, interval * STALE_INTERVALS) ? "stale" : "running";
}

/**
 * Map live daemon JSON onto the dashboard shape. Unknown or malformed values become null (shown as "?"), never 0.
 * fw-daemon's /v1/status sends no health, watcher, now, snapshot_age_s or advice; when absent they are derived from
 * error, pid, interval_s, updated_at and snapshot_at. `nowMs` is injectable for tests.
 */
export function liveViewToSnapshot(view: DaemonLiveView, nowMs: number = Date.now()): LiveDashboardSnapshot {
  const num = (field: string) => finite(liveField(view, field));
  const str = (field: string) => text(liveField(view, field));
  const updatedMs = parseTime(liveField(view, "updated_at"));
  const snapshotMs = parseTime(liveField(view, "snapshot_at"));
  const validUpdated = ageSeconds(updatedMs, nowMs) !== null ? updatedMs : null;
  const pid = num("pid");
  const ageS = num("snapshot_age_s") ?? ageSeconds(snapshotMs ?? updatedMs, nowMs);
  const error = str("error");
  const health = liveField(view, "health");
  const watcher = liveField(view, "watcher");
  const derivedWatcher: WatcherState = validUpdated !== null || (pid !== null && pid > 0) ? "running" : "unknown";
  const meters = liveMeters(liveField(view, "meters"), nowMs);
  return {
    schema: LIVE_SCHEMA,
    demo: false,
    now: str("now") ?? isoOrNull(validUpdated ?? nowMs),
    watcher: WATCHER_VALUES.includes(watcher as WatcherState) ? (watcher as WatcherState) : derivedWatcher,
    health: HEALTH_VALUES.includes(health as Health) ? (health as Health) : deriveHealth(error, ageS, num("interval_s")),
    snapshot_age_s: ageS,
    snapshot_text: LIVE_SNAPSHOT_TEXT,
    advice: str("advice"),
    level: str("level"),
    pace_line: str("pace_line"),
    session_window: str("session_window"),
    reset: str("reset"),
    error,
    weekly_pct: num("weekly_pct"),
    weekly_elapsed_pct: num("weekly_elapsed_pct"),
    weekly_left_m: num("weekly_left_m"),
    session_pct: num("session_pct"),
    session_left_m: num("session_left_m"),
    session_budget_m: num("session_budget_m"),
    meters: meters ?? [],
    meters_unavailable: meters === null,
  };
}

/**
 * Prefer the live daemon view; fall back to the snapshot it carries, or to the plain snapshot command when the live
 * view command itself fails. Offline (outside Tauri) is re-thrown so the caller shows demo data.
 */
export async function fetchSourcedDashboard(
  fetchLive: () => Promise<DaemonLiveView>,
  fetchSnapshot: () => Promise<DashboardSnapshot>,
): Promise<SourcedSnapshot> {
  let view: DaemonLiveView;
  try {
    view = await fetchLive();
  } catch (err) {
    if (isOfflineError(err)) throw err;
    try {
      return { snapshot: await fetchSnapshot(), source: { kind: "snapshot", reason: LIVE_VIEW_FAILED_TEXT } };
    } catch (snapshotErr) {
      if (isOfflineError(snapshotErr)) throw err;
      throw snapshotErr;
    }
  }
  if (view.source === "live") {
    const receivedAtMs = Date.now();
    return {
      snapshot: liveViewToSnapshot(view, receivedAtMs),
      source: { kind: "live", reason: null },
      receivedAtMs,
      liveStatus: view.status,
    };
  }
  const reason = liveSourceText(view);
  return { snapshot: view.snapshot ?? (await fetchSnapshot()), source: { kind: "snapshot", reason } };
}

/** Source after a refresh: a failed live refresh keeps the previous source (its data is kept too). */
export function sourceFromResult(
  result: PromiseSettledResult<SourcedSnapshot>,
  previous: DataSource | null,
  offlineEnv: boolean,
): DataSource | null {
  if (result.status === "fulfilled") return result.value.source;
  if (offlineEnv && isOfflineError(result.reason)) return { kind: "demo", reason: DEMO_SOURCE_TEXT };
  // Once a host answers, a failed load clears the demo metrics as well as their badge.
  return previous?.kind === "demo" ? null : previous;
}

// Step 13: feed each dashboard refresh into the connection runtime (connectionRuntime.ts). Pure; unit-tested in
// connectionRuntime.test.ts.

/** Auth or configuration failures: retrying on a timer cannot fix them, so they wait for an explicit wakeup. */
const BLOCKED_REASONS: readonly DaemonFallbackReason[] = ["http_disabled", "invalid_endpoint", "unauthorized", "schema_mismatch"];

/** How a daemon fallback reason is retried; a missing reason (unknown cause) is treated as transient. */
export function fallbackFailureKind(reason: DaemonFallbackReason | null): FailureKind {
  return reason !== null && BLOCKED_REASONS.includes(reason) ? "blocked" : "transient";
}

/** The fallback reason behind a snapshot source's fixed text, or null (FALLBACK_TEXT values are unique). */
export function fallbackReasonOf(source: DataSource): DaemonFallbackReason | null {
  if (source.kind !== "snapshot" || source.reason === null) return null;
  const hit = (Object.entries(FALLBACK_TEXT) as [DaemonFallbackReason, string][]).find(([, t]) => t === source.reason);
  return hit ? hit[0] : null;
}

export type ConnectionOutcome = { ok: true; dataAsOfMs: number | null } | { ok: false; kind: FailureKind };

/**
 * A refresh result as a connection outcome, or null outside the Fleet Watch window (offline: nothing to track).
 * Live data's stamp comes from snapshot_age_s; a missing age stays null so the runtime fails closed to "unknown".
 */
export function connectionOutcome(result: PromiseSettledResult<SourcedSnapshot>, nowMs: number): ConnectionOutcome | null {
  if (result.status === "rejected") {
    if (isOfflineError(result.reason)) return null;
    const code = (result.reason as { code?: unknown } | null)?.code;
    const kind: FailureKind =
      typeof code === "string" && (BLOCKED_REASONS as readonly string[]).includes(code)
        ? "blocked"
        : "transient";
    return { ok: false, kind };
  }
  const { snapshot, source } = result.value;
  if (source.kind === "demo") return null;
  if (source.kind === "live") {
    const age = snapshot.snapshot_age_s;
    const receivedAtMs = result.value.receivedAtMs ?? nowMs;
    const asOf = typeof age === "number" && Number.isFinite(age) && age >= 0 ? receivedAtMs - age * MS_PER_S : null;
    return { ok: true, dataAsOfMs: asOf };
  }
  return { ok: false, kind: fallbackFailureKind(fallbackReasonOf(source)) };
}

// ---------------------------------------------------------------------------
// Fleet Mesh Sharing
// ---------------------------------------------------------------------------

export type FleetCapability = "local_llms" | "rag" | "skills" | "services" | "schedules" | "updates";

export const FLEET_CAPABILITIES: readonly FleetCapability[] = [
  "local_llms",
  "rag",
  "skills",
  "services",
  "schedules",
  "updates",
] as const;

export type PeerSharingOverrides = Partial<Record<FleetCapability, boolean>>;
export type PeerSharingOverridesPatch = Partial<Record<FleetCapability, boolean | null>>;

export interface FleetSharingConfig {
  local_llms: boolean;
  rag: boolean;
  skills: boolean;
  services: boolean;
  schedules: boolean;
  updates: boolean;
  peers: Record<string, PeerSharingOverrides>;
}

export interface FleetSharingPatch {
  local_llms?: boolean;
  rag?: boolean;
  skills?: boolean;
  services?: boolean;
  schedules?: boolean;
  updates?: boolean;
  peers?: Record<string, PeerSharingOverridesPatch | null>;
}

export interface FleetTogglePatchPayload {
  fleet_sharing: FleetSharingPatch;
  share_tailscale_local_llms?: boolean;
}

export interface PeerLocalLlm {
  kind: string;
  port: number;
  endpoint: string;
  reachable: boolean;
}

export interface FleetPeer {
  host: string;
  hostname: string;
  dns: string | null;
  dns_name: string | null;
  os: string;
  online: boolean;
  ip: string | null;
  tailscale_ips: string[];
  last_seen: string | null;
  is_self: boolean;
  local_llms: PeerLocalLlm[];
  effective_sharing?: Record<FleetCapability, boolean>;
}

export interface FleetPeersResponse {
  schema_version?: number;
  ok: boolean;
  /** Peer inventory can be usable even when the daemon omitted sharing settings. */
  sharingAvailable?: boolean;
  share_tailscale_local_llms: boolean;
  fleet_sharing: FleetSharingConfig;
  peers: FleetPeer[];
  legacy: boolean;
}

export function createDefaultFleetSharingConfig(localLlmsDefault = true): FleetSharingConfig {
  return {
    local_llms: localLlmsDefault,
    rag: true,
    skills: true,
    services: true,
    schedules: true,
    updates: true,
    peers: {},
  };
}

export function createEmptyFleetPeersResponse(): FleetPeersResponse {
  return {
    ok: false,
    share_tailscale_local_llms: true,
    fleet_sharing: createDefaultFleetSharingConfig(true),
    peers: [],
    legacy: true,
  };
}

function normalizePeerOverrides(raw: unknown): PeerSharingOverrides {
  if (!isObj(raw)) return {};
  const out: PeerSharingOverrides = {};
  for (const cap of FLEET_CAPABILITIES) {
    if (typeof raw[cap] === "boolean") {
      out[cap] = raw[cap];
    }
  }
  return out;
}

export function normalizeFleetSharingConfig(raw: unknown, legacyLocalLlms?: boolean): FleetSharingConfig {
  const fallbackLocal = typeof legacyLocalLlms === "boolean" ? legacyLocalLlms : true;
  if (!isObj(raw)) {
    return createDefaultFleetSharingConfig(fallbackLocal);
  }
  const peers: Record<string, PeerSharingOverrides> = {};
  if (isObj(raw.peers)) {
    for (const [key, val] of Object.entries(raw.peers)) {
      const normalized = normalizePeerOverrides(val);
      if (Object.keys(normalized).length > 0) {
        peers[key] = normalized;
      }
    }
  }
  return {
    local_llms: typeof raw.local_llms === "boolean" ? raw.local_llms : fallbackLocal,
    rag: typeof raw.rag === "boolean" ? raw.rag : true,
    skills: typeof raw.skills === "boolean" ? raw.skills : true,
    services: typeof raw.services === "boolean" ? raw.services : true,
    schedules: typeof raw.schedules === "boolean" ? raw.schedules : true,
    updates: typeof raw.updates === "boolean" ? raw.updates : true,
    peers,
  };
}

function normalizePeerLocalLlm(raw: unknown): PeerLocalLlm | null {
  if (!isObj(raw)) return null;
  const kind = text(raw.kind);
  const port = finite(raw.port);
  const endpoint = text(raw.endpoint);
  if (kind === null || port === null || endpoint === null) return null;
  return {
    kind,
    port,
    endpoint,
    reachable: typeof raw.reachable === "boolean" ? raw.reachable : true,
  };
}

function normalizeFleetPeer(raw: unknown): FleetPeer | null {
  if (!isObj(raw)) return null;
  const host = text(raw.host) ?? text(raw.hostname);
  if (host === null) return null;
  const hostname = text(raw.hostname) ?? host;
  const localLlms: PeerLocalLlm[] = Array.isArray(raw.local_llms)
    ? raw.local_llms.map(normalizePeerLocalLlm).filter((item): item is PeerLocalLlm => item !== null)
    : [];
  const tailscaleIps = Array.isArray(raw.tailscale_ips)
    ? raw.tailscale_ips.filter((item): item is string => typeof item === "string" && item.length > 0)
    : [];

  let effectiveSharing: Record<FleetCapability, boolean> | undefined;
  if (isObj(raw.effective_sharing)) {
    effectiveSharing = {
      local_llms: typeof raw.effective_sharing.local_llms === "boolean" ? raw.effective_sharing.local_llms : true,
      rag: typeof raw.effective_sharing.rag === "boolean" ? raw.effective_sharing.rag : true,
      skills: typeof raw.effective_sharing.skills === "boolean" ? raw.effective_sharing.skills : true,
      services: typeof raw.effective_sharing.services === "boolean" ? raw.effective_sharing.services : true,
      schedules: typeof raw.effective_sharing.schedules === "boolean" ? raw.effective_sharing.schedules : true,
      updates: typeof raw.effective_sharing.updates === "boolean" ? raw.effective_sharing.updates : true,
    };
  }

  return {
    host,
    hostname,
    dns: text(raw.dns),
    dns_name: text(raw.dns_name),
    os: text(raw.os) ?? "unknown",
    online: typeof raw.online === "boolean" ? raw.online : false,
    ip: text(raw.ip),
    tailscale_ips: tailscaleIps,
    last_seen: text(raw.last_seen),
    is_self: typeof raw.is_self === "boolean" ? raw.is_self : false,
    local_llms: localLlms,
    ...(effectiveSharing ? { effective_sharing: effectiveSharing } : {}),
  };
}

function hasSharingSettings(raw: Obj): boolean {
  const sharing = raw.fleet_sharing;
  if (sharing === undefined) return typeof raw.share_tailscale_local_llms === "boolean";
  if (!isObj(sharing) || !FLEET_CAPABILITIES.every(cap => typeof sharing[cap] === "boolean")) return false;
  const peers = sharing.peers;
  return peers === undefined || (isObj(peers) && Object.values(peers).every(
    overrides => isObj(overrides) && Object.values(overrides).every(value => typeof value === "boolean"),
  ));
}

export function normalizeFleetPeersResponse(raw: unknown): FleetPeersResponse {
  if (!isObj(raw)) {
    return createEmptyFleetPeersResponse();
  }
  const shareLocalLlms = typeof raw.share_tailscale_local_llms === "boolean" ? raw.share_tailscale_local_llms : true;
  const sharingAvailable = hasSharingSettings(raw);
  const rawPeers = Array.isArray(raw.peers) ? raw.peers : Array.isArray(raw.nodes) ? raw.nodes : [];
  const peers = rawPeers.map(normalizeFleetPeer).filter((item): item is FleetPeer => item !== null);
  const schemaVersion = finite(raw.schema_version);
  return {
    ...(schemaVersion !== null ? { schema_version: schemaVersion } : {}),
    ok: raw.ok === undefined ? peers.length > 0 : raw.ok === true,
    sharingAvailable,
    share_tailscale_local_llms: shareLocalLlms,
    fleet_sharing: normalizeFleetSharingConfig(raw.fleet_sharing, shareLocalLlms),
    peers,
    legacy: !isObj(raw.fleet_sharing),
  };
}

export function buildFleetSharingTogglePayload(patch: FleetSharingPatch): FleetTogglePatchPayload {
  const payload: FleetTogglePatchPayload = { fleet_sharing: patch };
  if (typeof patch.local_llms === "boolean") {
    payload.share_tailscale_local_llms = patch.local_llms;
  }
  return payload;
}

function isMissingTauriCommandError(err: unknown): boolean {
  const msg = err instanceof Error ? err.message : typeof err === "string" ? err : JSON.stringify(err ?? "");
  const lower = msg.toLowerCase();
  return lower.includes("not found") || lower.includes("unknown command") || lower.includes("not allowed");
}

export async function fetchFleetPeers(): Promise<FleetPeersResponse> {
  if (isLiveTauri()) {
    try {
      const raw = await invoke<unknown>("daemon_get_fleet_peers");
      return normalizeFleetPeersResponse(raw);
    } catch (err) {
      if (!isMissingTauriCommandError(err)) {
        return createEmptyFleetPeersResponse();
      }
    }
  }
  if (typeof fetch !== "function") {
    return createEmptyFleetPeersResponse();
  }
  try {
    const res = await fetch(V1_ROUTES.getFleetPeers, {
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    });
    if (!res.ok) {
      return createEmptyFleetPeersResponse();
    }
    const raw: unknown = await res.json();
    return normalizeFleetPeersResponse(raw);
  } catch {
    return createEmptyFleetPeersResponse();
  }
}

function toggleSettings(raw: unknown): Obj | null {
  if (!isObj(raw) || (raw.ok !== undefined && raw.ok !== true)) return null;
  const settings = raw.toggles === undefined ? raw : raw.toggles;
  return isObj(settings) && (settings.ok === undefined || settings.ok === true) ? settings : null;
}

function confirmedFleetSharing(raw: unknown, patch: FleetSharingPatch): FleetSharingConfig {
  const settings = toggleSettings(raw);
  if (!settings || !hasSharingSettings(settings) ||
      (settings.fleet_sharing === undefined && settings.share_tailscale_local_llms !== patch.local_llms)) {
    throw new Error("The daemon did not confirm fleet sharing settings.");
  }
  return normalizeFleetSharingConfig(settings.fleet_sharing, settings.share_tailscale_local_llms === true);
}

export async function patchFleetSharing(patch: FleetSharingPatch): Promise<FleetSharingConfig> {
  const payload = buildFleetSharingTogglePayload(patch);
  if (isLiveTauri()) {
    try {
      const raw = await invoke<unknown>("daemon_patch_toggles", { payload });
      return confirmedFleetSharing(raw, patch);
    } catch (err) {
      if (!isMissingTauriCommandError(err)) {
        throw err;
      }
    }
  }
  if (typeof fetch !== "function") {
    throw new Error("Fleet sharing API is unavailable.");
  }
  const res = await fetch(V1_ROUTES.patchToggles, {
    method: "PATCH",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    throw new Error(`Failed to update fleet sharing (${res.status})`);
  }
  return confirmedFleetSharing(await res.json(), patch);
}

// ---------------------------------------------------------------------------
// Per-Model Burn Mode Overrides
// ---------------------------------------------------------------------------

export type BurnModeModelsMap = Record<string, boolean>;
export type BurnModeModelsPatch = Record<string, boolean | null>;

export interface BurnModeModelsResponse {
  ok: boolean;
  burn_mode_models: BurnModeModelsMap;
}

function extractBurnModeModelsFromToggles(raw: unknown): BurnModeModelsMap {
  const models = toggleSettings(raw)?.burn_mode_models;
  if (!isObj(models) || Object.values(models).some(value => typeof value !== "boolean")) {
    throw new Error("The daemon did not confirm per-model burn overrides.");
  }
  return models as BurnModeModelsMap;
}

export async function fetchBurnModeModels(): Promise<BurnModeModelsResponse> {
  const unavailable = { ok: false, burn_mode_models: {} };
  if (isLiveTauri()) {
    try {
      const raw = await invoke<unknown>("daemon_get_toggles");
      return { ok: true, burn_mode_models: extractBurnModeModelsFromToggles(raw) };
    } catch (err) {
      if (!isMissingTauriCommandError(err)) return unavailable;
    }
  }
  if (typeof fetch !== "function") return unavailable;
  try {
    const res = await fetch(V1_ROUTES.getToggles, {
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    });
    if (!res.ok) return unavailable;
    return { ok: true, burn_mode_models: extractBurnModeModelsFromToggles(await res.json()) };
  } catch {
    return unavailable;
  }
}

export async function patchBurnModeModels(patch: BurnModeModelsPatch): Promise<BurnModeModelsMap> {
  const payload = { burn_mode_models: patch };
  if (isLiveTauri()) {
    try {
      const raw = await invoke<unknown>("daemon_patch_toggles", { payload });
      return extractBurnModeModelsFromToggles(raw);
    } catch (err) {
      if (!isMissingTauriCommandError(err)) {
        throw err;
      }
    }
  }
  if (typeof fetch !== "function") {
    throw new Error("Toggles API is unavailable.");
  }
  const res = await fetch(V1_ROUTES.patchToggles, {
    method: "PATCH",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    throw new Error(`Failed to update burn_mode_models (${res.status})`);
  }
  return extractBurnModeModelsFromToggles(await res.json());
}
