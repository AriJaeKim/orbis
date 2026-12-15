// Step 9: opt-in live source over fw-daemon's bearer-authenticated loopback HTTP API.
// Rust (src-tauri/src/daemon_client.rs) is authoritative: it reads local-api.json, dials 127.0.0.1 only and never
// returns the bearer token. When live data is not available it returns the file snapshot plus a fixed reason code.
// Live values are passed through untouched, so an unknown (null) value is never shown as 0.

import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri, isOfflineError } from "./api";
import {
  browserAppendThreadMessage,
  browserCancelDelegate,
  browserChangeThread,
  browserCreateDelegate,
  browserCreateThread,
  browserGetDaemonLiveView,
  browserGetDelegate,
  browserGetThread,
  browserGetThreadPage,
  browserListDelegates,
  browserListThreads,
  browserSendHarnessPrompt,
  browserSendWebPrompt,
  browserTranscribeAudio,
  browserUploadAttachment,
  shouldUseBrowserDaemonTransport,
  type WebPromptRequest,
} from "./browserDaemonTransport";
import type { FailureKind } from "./connectionRuntime";
import { V1_ROUTES } from "./generated/v1-client";
import type { DashboardSnapshot, Health, MeterRow, WatcherState } from "./types";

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

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);
const finite = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);
const text = (v: unknown): string | null => (typeof v === "string" && v.length > 0 ? v : null);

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
  if (view.source === "live") return { snapshot: liveViewToSnapshot(view), source: { kind: "live", reason: null } };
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
  return previous;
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
    const asOf = typeof age === "number" && Number.isFinite(age) && age >= 0 ? nowMs - age * MS_PER_S : null;
    return { ok: true, dataAsOfMs: asOf };
  }
  return { ok: false, kind: fallbackFailureKind(fallbackReasonOf(source)) };
}

// ------------------------------------------------------------------------------------------------------------
// Migration PR 1: fw-daemon HTTP v1 routes (threads, delegates, harness prompt, and typed SSE stream).

export type ThreadMessageRole = "user" | "assistant" | "system" | "delegate";

export interface DaemonThreadMessage {
  id: string;
  role: ThreadMessageRole;
  content: string;
  created_at: string;
  finish_reason?: string | null;
  partial?: boolean;
  metadata?: Record<string, unknown> | null;
  rag_trace?: unknown;
  rag?: unknown;
  rag_context_preview?: string | null;
}

export interface DaemonThreadClearEvent {
  cleared_at: string;
  cleared_count: number;
  handoff_message_id: string;
}

export interface DaemonThreadRecord {
  id: string;
  title: string;
  provider: string;
  model: string;
  created_at: string;
  updated_at: string;
  messages: DaemonThreadMessage[];
  clear_events?: DaemonThreadClearEvent[];
  /** `"main"` marks the permanent Main Console thread. */
  role?: string;
  pinned?: boolean;
  starred?: boolean;
  archived?: boolean;
}

export type ThreadPatch = Partial<Pick<DaemonThreadRecord, "title" | "pinned" | "starred" | "archived">>;
export type ThreadChange = { type: "update"; patch: ThreadPatch } | { type: "delete" };
export type ThreadPresentation = Required<Pick<DaemonThreadRecord, "id" | "title" | "pinned" | "starred" | "archived">>;

export interface DaemonThreadPage {
  thread: DaemonThreadRecord;
  older_cursor: string | null;
  has_more: boolean;
}

export interface CreateThreadRequest {
  id?: string;
  title: string;
  provider: string;
  model: string;
}

export interface AppendThreadMessageRequest {
  id?: string;
  role: ThreadMessageRole;
  content: string;
  finish_reason?: string;
  partial?: boolean;
  metadata?: Record<string, unknown>;
}

export interface AppendThreadMessageResponse {
  message: DaemonThreadMessage;
  thread: DaemonThreadRecord;
}

export type DelegateState = "starting" | "working" | "completed" | "failed" | "cancelled";

export interface DaemonDelegateRun {
  id: string;
  parent_thread_id: string;
  provider: string;
  model: string;
  title?: string;
  effort?: string;
  started_at?: string;
  completed_at?: string;
  worktree?: string | null;
  state: DelegateState;
  summary?: string | null;
  updated_at: string;
}

export interface CreateDelegateRequest {
  id?: string;
  parent_thread_id: string;
  provider: string;
  model: string;
  prompt: string;
  worktree?: string;
}

export interface CreateDelegateResponse {
  delegate: DaemonDelegateRun;
  command_plan?: unknown;
}

export interface HarnessPromptRequest {
  target: string;
  model: string;
  prompt: string;
  system?: string;
  max_tokens?: number;
  temperature?: number;
  thread_id?: string;
  max_context_bytes?: number;
}

export interface HarnessTokenUsage {
  prompt_tokens: number | null;
  completion_tokens: number | null;
  total_tokens: number | null;
}

export interface HarnessPromptResponse {
  request_id: string;
  target: string;
  model: string;
  content: string;
  finish_reason: string | null;
  usage: HarnessTokenUsage;
  elapsed_ms: number;
  rag_trace?: unknown;
  rag?: unknown;
  rag_context_preview?: string | null;
}

export interface SseWireFrame {
  id: string | null;
  event: string | null;
  data: string;
}

export interface SsePollResult {
  frames: SseWireFrame[];
  last_event_id: string | null;
  eof: boolean;
}

export type DaemonLiveEvent =
  | {
      type: "thread_message_delta";
      thread_id: string;
      message_id: string;
      delta: string;
      done?: boolean;
    }
  | {
      type: "delegate_state_changed";
      task_id: string;
      state: string;
      summary?: string;
    }
  | {
      type: "local_reading_updated";
      snapshot: Record<string, unknown>;
      updated_at?: string;
    }
  | {
      type: "heartbeat";
      timestamp: string;
    }
  | {
      type: "harness_prompt_started";
      request_id: string;
      target: string;
      model: string;
    }
  | {
      type: "harness_prompt_finished";
      request_id: string;
      target: string;
      model: string;
      outcome: string;
      elapsed_ms: number;
      upstream_status?: number;
      prompt_tokens?: number;
      completion_tokens?: number;
      total_tokens?: number;
    }
  | {
      type: "stream_reset";
      reason: string;
    }
  | {
      type: "lagged";
      reason: string;
    };

export interface ParsedSseEvent {
  id: string | null;
  eventName: string | null;
  event: DaemonLiveEvent;
}

export type DaemonNextAction = "wait" | "configure" | "verify_outcome" | "check_status";

export type DaemonErrorCode =
  | "unconfigured"
  | "invalid_input"
  | "absent"
  | "http_disabled"
  | "invalid_endpoint"
  | "unreachable"
  | "unauthorized"
  | "http_error"
  | "response_too_large"
  | "malformed_response"
  | "schema_mismatch";

export interface DaemonClientError {
  code: DaemonErrorCode | string;
  daemon_code?: string;
  next_action: DaemonNextAction;
  message: string;
}

export interface DaemonErrorTriage {
  classification: "busy" | "missing_credentials" | "forbidden" | "timeout" | "unavailable" | "unknown";
  code: DaemonErrorCode | null;
  daemonCode: string | null;
  nextAction: DaemonNextAction;
  guidance: string;
}

type PromptErrorCategory = Exclude<DaemonErrorTriage["classification"], "unknown">;

const PROMPT_ERROR_GUIDANCE: Record<PromptErrorCategory, Pick<DaemonErrorTriage, "nextAction" | "guidance">> = {
  busy: { nextAction: "wait", guidance: "The daemon or model provider is busy. Wait a moment, then try again." },
  missing_credentials: { nextAction: "configure", guidance: "A provider token or API key is missing. Add the credential in Settings, then try again." },
  forbidden: { nextAction: "configure", guidance: "This model or request is above the configured permission ceiling. Choose an allowed model or adjust the permission setting." },
  timeout: { nextAction: "verify_outcome", guidance: "The prompt timed out. Check the thread or daemon status before retrying to avoid duplicates." },
  unavailable: { nextAction: "verify_outcome", guidance: "The model provider was unavailable. Check the thread or daemon status before retrying to avoid duplicates." },
};

function errorStatus(value: unknown, depth = 0): number | null {
  if (!isObj(value) || depth > 2) return null;
  for (const key of ["status", "status_code", "http_status"]) {
    const status = value[key];
    if (typeof status === "number" && Number.isInteger(status)) return status;
    if (typeof status === "string" && /^\d{3}$/.test(status)) return Number(status);
  }
  return errorStatus(value.response, depth + 1) ?? errorStatus(value.error, depth + 1);
}

function errorText(value: unknown): string {
  if (typeof value === "string") return value;
  if (isObj(value)) {
    const pieces = [value.message, value.detail, value.body, value.responseText, value.name]
      .filter((item): item is string => typeof item === "string");
    return pieces.join(" ");
  }
  return "";
}

const HTTP_STATUS = {
  unauthorized: 401,
  forbidden: 403,
  requestTimeout: 408,
  conflict: 409,
  tooManyRequests: 429,
  badGateway: 502,
  gatewayTimeout: 504,
} as const;

function legacyPromptErrorCategory(err: unknown): PromptErrorCategory | null {
  switch (errorStatus(err)) {
    case HTTP_STATUS.conflict:
    case HTTP_STATUS.tooManyRequests:
      return "busy";
    case HTTP_STATUS.unauthorized:
      return "missing_credentials";
    case HTTP_STATUS.forbidden:
      return "forbidden";
    case HTTP_STATUS.requestTimeout:
    case HTTP_STATUS.gatewayTimeout:
      return "timeout";
    case HTTP_STATUS.badGateway:
      return "unavailable";
  }
  const textValue = errorText(err).toLowerCase();
  const name = isObj(err) && typeof err.name === "string" ? err.name : "";
  if (/\bbusy\b|rate.?limit|too many requests/.test(textValue)) return "busy";
  if (/missing (?:provider )?(?:token|credential|api key)|no (?:provider )?(?:token|credential|api key)/.test(textValue)) return "missing_credentials";
  if (/forbidden|permission ceiling|not permitted/.test(textValue)) return "forbidden";
  if (name === "AbortError" || /timeout|timed out|aborted/.test(textValue)) return "timeout";
  return null;
}

const DAEMON_ERROR_CODES = new Set<DaemonErrorCode>([
  "unconfigured",
  "invalid_input",
  "absent",
  "http_disabled",
  "invalid_endpoint",
  "unreachable",
  "unauthorized",
  "http_error",
  "response_too_large",
  "malformed_response",
  "schema_mismatch",
]);

const DAEMON_NEXT_ACTIONS = new Set<DaemonNextAction>([
  "wait",
  "configure",
  "verify_outcome",
  "check_status",
]);

const DAEMON_CODE_TRIAGE: Record<string, Pick<DaemonErrorTriage, "nextAction" | "guidance"> & {
  classification?: PromptErrorCategory;
}> = {
  harness_busy: {
    classification: "busy",
    nextAction: "wait",
    guidance: "The daemon harness is busy right now. Wait a moment before trying again.",
  },
  rate_limited: {
    classification: "busy",
    nextAction: "wait",
    guidance: "The daemon harness is rate-limited right now. Wait a moment before trying again.",
  },
  too_many_requests: {
    classification: "busy",
    nextAction: "wait",
    guidance: "Too many requests were sent to the daemon. Wait a moment before trying again.",
  },
  missing_credential: {
    classification: "missing_credentials",
    nextAction: "configure",
    guidance: "The selected model's provider credential is missing. Configure it in Settings before trying again.",
  },
  harness_secret_missing: {
    classification: "missing_credentials",
    nextAction: "configure",
    guidance: "The selected model's provider credential is missing. Configure it in Settings before trying again.",
  },
  forbidden_model: {
    classification: "forbidden",
    nextAction: "configure",
    guidance: "The selected model is not allowed by your Fleet Watch policy. Choose another model in Settings.",
  },
  harness_disabled: {
    nextAction: "configure",
    guidance: "The daemon harness is disabled. Enable it in Settings before sending prompts.",
  },
  unsupported_transport: {
    nextAction: "configure",
    guidance: "The selected provider transport is not supported. Check your provider configuration.",
  },
  unauthorized: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon refused this window's credential.",
  },
  invalid_request: {
    nextAction: "configure",
    guidance: "The prompt request was rejected as invalid. Check your target and model settings.",
  },
  upstream_timeout: {
    classification: "timeout",
    nextAction: "verify_outcome",
    guidance: "The prompt timed out waiting for the model. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_unavailable: {
    classification: "unavailable",
    nextAction: "verify_outcome",
    guidance: "The model provider was unavailable after dispatch. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_invalid_response: {
    nextAction: "verify_outcome",
    guidance: "The model provider returned an unreadable reply. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_response_too_large: {
    nextAction: "verify_outcome",
    guidance: "The model provider reply exceeded the size limit. Check the thread or daemon status before sending again to avoid duplicates.",
  },
  upstream_http_error: {
    nextAction: "verify_outcome",
    guidance: "The model provider returned an error after dispatch. Check the thread or daemon status before sending again to avoid duplicates.",
  },
};

const ERROR_CODE_TRIAGE: Record<DaemonErrorCode, { nextAction: DaemonNextAction; guidance: string }> = {
  unconfigured: {
    nextAction: "configure",
    guidance: "Fleet Watch is not installed where this window looks.",
  },
  invalid_input: {
    nextAction: "configure",
    guidance: "The request was not valid and was not sent.",
  },
  absent: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon is not running.",
  },
  http_disabled: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon's HTTP API is switched off.",
  },
  invalid_endpoint: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon's endpoint record is not usable.",
  },
  unreachable: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon did not answer in time.",
  },
  unauthorized: {
    nextAction: "configure",
    guidance: "The Fleet Watch daemon refused this window's credential.",
  },
  http_error: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon reported an error. Check daemon status before trying again.",
  },
  response_too_large: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon returned more data than expected.",
  },
  malformed_response: {
    nextAction: "check_status",
    guidance: "The Fleet Watch daemon returned unreadable data.",
  },
  schema_mismatch: {
    nextAction: "configure",
    guidance: "This window does not match the running Fleet Watch daemon.",
  },
};

const NEXT_ACTION_GUIDANCE: Record<DaemonNextAction, string> = {
  wait: "The daemon harness is busy right now. Wait a moment before trying again.",
  configure: "Check your provider, model, or daemon settings before trying again.",
  verify_outcome: "The prompt was sent, but the outcome is uncertain. Check the thread or daemon status before sending again to avoid duplicates.",
  check_status: "Check the Fleet Watch daemon status before trying again.",
};

export function triageDaemonError(err: unknown, fallback: string): DaemonErrorTriage {
  const input = isObj(err) ? err : {};
  const classification = "unknown";

  const rawCode = text(input.code);
  const code = rawCode !== null && DAEMON_ERROR_CODES.has(rawCode as DaemonErrorCode)
    ? (rawCode as DaemonErrorCode)
    : null;

  const rawDaemonCode = text(input.daemon_code);
  const daemonTriage = rawDaemonCode !== null && Object.prototype.hasOwnProperty.call(DAEMON_CODE_TRIAGE, rawDaemonCode)
    ? DAEMON_CODE_TRIAGE[rawDaemonCode]
    : null;
  if (daemonTriage !== null) {
    return { ...daemonTriage, classification: daemonTriage.classification ?? "unknown", code, daemonCode: rawDaemonCode };
  }

  const rawNextAction = text(input.next_action);
  const explicitNextAction = rawNextAction !== null && DAEMON_NEXT_ACTIONS.has(rawNextAction as DaemonNextAction)
    ? (rawNextAction as DaemonNextAction)
    : null;

  if (explicitNextAction !== null) {
    const guidance = explicitNextAction === "verify_outcome"
      ? NEXT_ACTION_GUIDANCE.verify_outcome
      : code !== null && ERROR_CODE_TRIAGE[code].nextAction === explicitNextAction
        ? ERROR_CODE_TRIAGE[code].guidance
        : NEXT_ACTION_GUIDANCE[explicitNextAction];
    return { classification, code, daemonCode: null, nextAction: explicitNextAction, guidance };
  }

  if (code !== null) {
    const fallbackTriage = ERROR_CODE_TRIAGE[code];
    return { classification, code, daemonCode: null, ...fallbackTriage };
  }

  const legacyCategory = legacyPromptErrorCategory(err);
  if (legacyCategory !== null) {
    return { classification: legacyCategory, code: null, daemonCode: null, ...PROMPT_ERROR_GUIDANCE[legacyCategory] };
  }
  return { classification, code: null, daemonCode: null, nextAction: "check_status", guidance: fallback };
}

export function listDaemonThreads(): Promise<DaemonThreadRecord[]> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListThreads();
  }
  return invoke<DaemonThreadRecord[]>("daemon_list_threads");
}

export function createDaemonThread(payload: CreateThreadRequest): Promise<DaemonThreadRecord> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCreateThread(payload);
  }
  return invoke<DaemonThreadRecord>("daemon_create_thread", { payload });
}

export async function changeDaemonThread(id: string, change: ThreadChange): Promise<ThreadPresentation | null> {
  const result: unknown = shouldUseBrowserDaemonTransport(isLiveTauri())
    ? await browserChangeThread(id, change)
    : await invoke("daemon_change_thread", { id, change });
  if (change.type === "delete" && isObj(result) && result.ok === true) return null;
  if (change.type === "update" && isObj(result) && result.id === id && typeof result.title === "string"
    && typeof result.pinned === "boolean" && typeof result.starred === "boolean" && typeof result.archived === "boolean") {
    return { id, title: result.title, pinned: result.pinned, starred: result.starred, archived: result.archived };
  }
  throw new Error("The daemon returned an invalid thread update.");
}

export function getDaemonThread(id: string): Promise<DaemonThreadRecord> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThread(id);
  }
  return invoke<DaemonThreadRecord>("daemon_get_thread", { id });
}

export function getDaemonThreadPage(id: string, cursor: string | null = null): Promise<DaemonThreadPage> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThreadPage(id, cursor);
  }
  return invoke<DaemonThreadPage>("daemon_get_thread_page", { id, cursor });
}

export function appendDaemonThreadMessage(
  id: string,
  payload: AppendThreadMessageRequest,
): Promise<AppendThreadMessageResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserAppendThreadMessage(id, payload);
  }
  return invoke<AppendThreadMessageResponse>("daemon_append_thread_message", { id, payload });
}

export function listDaemonDelegates(): Promise<DaemonDelegateRun[]> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListDelegates();
  }
  return invoke<DaemonDelegateRun[]>("daemon_list_delegates");
}

export function createDaemonDelegate(payload: CreateDelegateRequest): Promise<CreateDelegateResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCreateDelegate(payload);
  }
  return invoke<CreateDelegateResponse>("daemon_create_delegate", { payload });
}

export function getDaemonDelegate(id: string): Promise<DaemonDelegateRun> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetDelegate(id);
  }
  return invoke<DaemonDelegateRun>("daemon_get_delegate", { id });
}

export function cancelDaemonDelegate(id: string, reason?: string): Promise<DaemonDelegateRun> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCancelDelegate(id, reason);
  }
  return invoke<DaemonDelegateRun>("daemon_cancel_delegate", { id, reason: reason ?? null });
}

export function sendDaemonHarnessPrompt(payload: HarnessPromptRequest): Promise<HarnessPromptResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserSendHarnessPrompt(payload);
  }
  return invoke<HarnessPromptResponse>("daemon_harness_prompt", { payload });
}

export function sendDaemonWebPrompt(payload: WebPromptRequest): Promise<Record<string, unknown>> {
  return browserSendWebPrompt(payload);
}

export function uploadDaemonAttachment(dataUrl: string, name?: string) {
  return browserUploadAttachment(dataUrl, name);
}

export function transcribeDaemonAudio(dataUrl: string): Promise<string> {
  return browserTranscribeAudio(dataUrl);
}

export interface PollDaemonEventsOptions {
  lastEventId?: string | null;
  maxEvents?: number;
  timeoutMs?: number;
}

export function pollDaemonEvents(options: PollDaemonEventsOptions = {}): Promise<SsePollResult> {
  return invoke<SsePollResult>("daemon_poll_events", {
    lastEventId: options.lastEventId ?? null,
    maxEvents: options.maxEvents ?? null,
    timeoutMs: options.timeoutMs ?? null,
  });
}

/** Parse complete SSE frames (`\n\n`-delimited) from a wire chunk, returning parsed frames and any trailing tail. */
export function parseSseWireChunk(raw: string): { frames: SseWireFrame[]; rest: string } {
  const normalized = raw.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const frames: SseWireFrame[] = [];
  let offset = 0;
  while (true) {
    const sep = normalized.indexOf("\n\n", offset);
    if (sep === -1) break;
    const block = normalized.slice(offset, sep);
    offset = sep + 2;
    let id: string | null = null;
    let event: string | null = null;
    const dataLines: string[] = [];
    for (const line of block.split("\n")) {
      if (line.length === 0 || line.startsWith(":")) continue;
      const colon = line.indexOf(":");
      const field = colon === -1 ? line : line.slice(0, colon);
      const rawVal = colon === -1 ? "" : line.slice(colon + 1);
      const val = rawVal.startsWith(" ") ? rawVal.slice(1) : rawVal;
      if (field === "id" && !val.includes("\0")) id = val;
      else if (field === "event") event = val;
      else if (field === "data") dataLines.push(val);
    }
    if (dataLines.length > 0 || event !== null || id !== null) {
      frames.push({ id, event, data: dataLines.join("\n") });
    }
  }
  return { frames, rest: normalized.slice(offset) };
}

/** Validate and decode one SSE frame into a typed `DaemonLiveEvent`; returns null on malformed/unknown payloads. */
export function parseDaemonSseFrame(frame: SseWireFrame): ParsedSseEvent | null {
  if (frame.data.length === 0) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(frame.data);
  } catch {
    return null;
  }
  if (!isObj(parsed)) return null;

  if (frame.event === "stream_reset" || frame.event === "lagged") {
    const reason = text(parsed.reason);
    if (reason === null) return null;
    return {
      id: frame.id,
      eventName: frame.event,
      event: { type: frame.event, reason },
    };
  }

  const eventType = text(parsed.type);
  if (eventType === null) return null;
  const id = frame.id;
  const eventName = frame.event;

  switch (eventType) {
    case "thread_message_delta": {
      const threadId = text(parsed.thread_id);
      const messageId = text(parsed.message_id);
      const delta = typeof parsed.delta === "string" ? parsed.delta : null;
      if (threadId === null || messageId === null || delta === null) return null;
      return {
        id,
        eventName,
        event: {
          type: "thread_message_delta",
          thread_id: threadId,
          message_id: messageId,
          delta,
          ...(typeof parsed.done === "boolean" ? { done: parsed.done } : {}),
        },
      };
    }
    case "delegate_state_changed": {
      const taskId = text(parsed.task_id);
      const state = text(parsed.state);
      if (taskId === null || state === null) return null;
      const summary = text(parsed.summary);
      return {
        id,
        eventName,
        event: {
          type: "delegate_state_changed",
          task_id: taskId,
          state,
          ...(summary !== null ? { summary } : {}),
        },
      };
    }
    case "local_reading_updated": {
      if (!isObj(parsed.snapshot)) return null;
      const updatedAt = text(parsed.updated_at);
      return {
        id,
        eventName,
        event: {
          type: "local_reading_updated",
          snapshot: parsed.snapshot,
          ...(updatedAt !== null ? { updated_at: updatedAt } : {}),
        },
      };
    }
    case "heartbeat": {
      const timestamp = text(parsed.timestamp);
      if (timestamp === null) return null;
      return { id, eventName, event: { type: "heartbeat", timestamp } };
    }
    case "harness_prompt_started": {
      const requestId = text(parsed.request_id);
      const target = text(parsed.target);
      const model = text(parsed.model);
      if (requestId === null || target === null || model === null) return null;
      return { id, eventName, event: { type: "harness_prompt_started", request_id: requestId, target, model } };
    }
    case "harness_prompt_finished": {
      const requestId = text(parsed.request_id);
      const target = text(parsed.target);
      const model = text(parsed.model);
      const outcome = text(parsed.outcome);
      const elapsedMs = finite(parsed.elapsed_ms);
      if (requestId === null || target === null || model === null || outcome === null || elapsedMs === null) {
        return null;
      }
      const upstreamStatus = finite(parsed.upstream_status);
      const promptTokens = finite(parsed.prompt_tokens);
      const completionTokens = finite(parsed.completion_tokens);
      const totalTokens = finite(parsed.total_tokens);
      return {
        id,
        eventName,
        event: {
          type: "harness_prompt_finished",
          request_id: requestId,
          target,
          model,
          outcome,
          elapsed_ms: elapsedMs,
          ...(upstreamStatus !== null ? { upstream_status: upstreamStatus } : {}),
          ...(promptTokens !== null ? { prompt_tokens: promptTokens } : {}),
          ...(completionTokens !== null ? { completion_tokens: completionTokens } : {}),
          ...(totalTokens !== null ? { total_tokens: totalTokens } : {}),
        },
      };
    }
    default:
      return null;
  }
}

export interface DaemonEventStreamOptions {
  lastEventId?: string | null;
  maxEvents?: number;
  timeoutMs?: number;
  poll?: (options: PollDaemonEventsOptions) => Promise<SsePollResult>;
  onEvent: (event: ParsedSseEvent) => void;
  onError?: (error: unknown) => void;
}

export interface DaemonEventStreamHandle {
  stop: () => void;
  lastEventId: () => string | null;
}

/**
 * Loopback SSE stream helper backed by `daemon_poll_events`. Tracks `Last-Event-ID` across reconnects
 * and stops cleanly when `stop()` is called.
 */
export function startDaemonEventStream(options: DaemonEventStreamOptions): DaemonEventStreamHandle {
  let active = true;
  let cursor: string | null = options.lastEventId ?? null;
  const pollFn = options.poll ?? pollDaemonEvents;

  const pump = async () => {
    while (active) {
      try {
        const res = await pollFn({
          lastEventId: cursor,
          maxEvents: options.maxEvents,
          timeoutMs: options.timeoutMs,
        });
        if (!active) break;
        if (res.last_event_id !== null && res.last_event_id.length > 0) {
          cursor = res.last_event_id;
        }
        for (const frame of res.frames) {
          if (frame.id !== null && frame.id.length > 0) {
            cursor = frame.id;
          }
          const decoded = parseDaemonSseFrame(frame);
          if (decoded !== null) {
            options.onEvent(decoded);
          }
        }
      } catch (err) {
        if (!active) break;
        options.onError?.(err);
        break;
      }
    }
  };

  void pump();

  return {
    stop: () => {
      active = false;
    },
    lastEventId: () => cursor,
  };
}

// ---------------------------------------------------------------------------
// Fleet Mesh Sharing (GET FLEET_PEERS_ENDPOINT & PATCH TOGGLES_ENDPOINT)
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
  share_tailscale_local_llms: boolean;
  fleet_sharing: FleetSharingConfig;
  peers: FleetPeer[];
  legacy: boolean;
}

export const FLEET_PEERS_ENDPOINT = V1_ROUTES.getFleetPeers;
export const TOGGLES_ENDPOINT = V1_ROUTES.getToggles;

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

export function normalizeFleetPeersResponse(raw: unknown): FleetPeersResponse {
  if (!isObj(raw)) {
    return createEmptyFleetPeersResponse();
  }
  const shareLocalLlms = typeof raw.share_tailscale_local_llms === "boolean" ? raw.share_tailscale_local_llms : true;
  const hasFleetSharing = isObj(raw.fleet_sharing);
  const fleetSharing = normalizeFleetSharingConfig(raw.fleet_sharing, shareLocalLlms);
  const rawPeers = Array.isArray(raw.peers) ? raw.peers : Array.isArray(raw.nodes) ? raw.nodes : [];
  const peers = rawPeers.map(normalizeFleetPeer).filter((item): item is FleetPeer => item !== null);
  const schemaVersion = finite(raw.schema_version);
  return {
    ...(schemaVersion !== null ? { schema_version: schemaVersion } : {}),
    ok: typeof raw.ok === "boolean" ? raw.ok : peers.length > 0,
    share_tailscale_local_llms: shareLocalLlms,
    fleet_sharing: fleetSharing,
    peers,
    legacy: !hasFleetSharing,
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
    const res = await fetch(FLEET_PEERS_ENDPOINT, {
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

export async function patchFleetSharing(patch: FleetSharingPatch): Promise<FleetSharingConfig> {
  const payload = buildFleetSharingTogglePayload(patch);
  if (isLiveTauri()) {
    try {
      const raw = await invoke<unknown>("daemon_patch_toggles", { payload });
      const rawObj = isObj(raw) ? raw : {};
      const container = isObj(rawObj.toggles) ? rawObj.toggles : rawObj;
      const legacyLlms =
        typeof container.share_tailscale_local_llms === "boolean"
          ? container.share_tailscale_local_llms
          : patch.local_llms;
      return normalizeFleetSharingConfig(container.fleet_sharing, legacyLlms);
    } catch (err) {
      if (!isMissingTauriCommandError(err)) {
        throw err;
      }
    }
  }
  if (typeof fetch !== "function") {
    throw new Error("Fleet sharing API is unavailable.");
  }
  const res = await fetch(TOGGLES_ENDPOINT, {
    method: "PATCH",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    throw new Error(`Failed to update fleet sharing (${res.status})`);
  }
  const raw: unknown = await res.json();
  const rawObj = isObj(raw) ? raw : {};
  const container = isObj(rawObj.toggles) ? rawObj.toggles : rawObj;
  const legacyLlms =
    typeof container.share_tailscale_local_llms === "boolean"
      ? container.share_tailscale_local_llms
      : patch.local_llms;
  return normalizeFleetSharingConfig(container.fleet_sharing, legacyLlms);
}

// ---------------------------------------------------------------------------
// Per-Model Burn Mode Overrides (GET & PATCH TOGGLES_ENDPOINT)
// ---------------------------------------------------------------------------

export type BurnModeModelsMap = Record<string, boolean>;
export type BurnModeModelsPatch = Record<string, boolean | null>;

export interface BurnModeModelsResponse {
  ok: boolean;
  burn_mode_models: BurnModeModelsMap;
}

function extractBurnModeModelsFromToggles(raw: unknown): BurnModeModelsMap | null {
  if (!isObj(raw)) return null;
  const container = isObj(raw.toggles) ? raw.toggles : raw;
  if (!isObj(container.burn_mode_models)) return null;
  const out: BurnModeModelsMap = {};
  for (const [key, value] of Object.entries(container.burn_mode_models)) {
    if (typeof value === "boolean") {
      out[key] = value;
    }
  }
  return out;
}

export async function fetchBurnModeModels(): Promise<BurnModeModelsResponse> {
  if (isLiveTauri()) {
    try {
      const raw = await invoke<unknown>("daemon_get_toggles");
      const models = extractBurnModeModelsFromToggles(raw);
      return { ok: models !== null, burn_mode_models: models ?? {} };
    } catch (err) {
      if (!isMissingTauriCommandError(err)) {
        return { ok: false, burn_mode_models: {} };
      }
    }
  }
  if (typeof fetch !== "function") {
    return { ok: false, burn_mode_models: {} };
  }
  try {
    const res = await fetch(TOGGLES_ENDPOINT, {
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    });
    if (!res.ok) {
      return { ok: false, burn_mode_models: {} };
    }
    const raw: unknown = await res.json();
    const models = extractBurnModeModelsFromToggles(raw);
    return { ok: models !== null, burn_mode_models: models ?? {} };
  } catch {
    return { ok: false, burn_mode_models: {} };
  }
}

export async function patchBurnModeModels(patch: BurnModeModelsPatch): Promise<BurnModeModelsMap> {
  const payload = { burn_mode_models: patch };
  if (isLiveTauri()) {
    try {
      const raw = await invoke<unknown>("daemon_patch_toggles", { payload });
      return extractBurnModeModelsFromToggles(raw) ?? {};
    } catch (err) {
      if (!isMissingTauriCommandError(err)) {
        throw err;
      }
    }
  }
  if (typeof fetch !== "function") {
    throw new Error("Toggles API is unavailable.");
  }
  const res = await fetch(TOGGLES_ENDPOINT, {
    method: "PATCH",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    throw new Error(`Failed to update burn_mode_models (${res.status})`);
  }
  const raw: unknown = await res.json();
  return extractBurnModeModelsFromToggles(raw) ?? {};
}
