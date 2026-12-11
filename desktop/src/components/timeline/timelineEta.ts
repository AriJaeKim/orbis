/**
 * Pure, fail-closed ETA + geometry math for the Timeline swimlanes.
 * Unknown is never reported as 0m / NaN: every invalid input yields "ETA unknown".
 */
import type { SwimlaneAxisTick, SwimlaneResetMarker, SwimlaneTask } from "./types";

export const ETA_UNKNOWN_LABEL = "ETA unknown";
const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;

/** Telemetry older than this is treated as stale (fail closed). */
export const DEFAULT_STALE_AFTER_S = 300;
/** Below this many samples the interquartile range is replaced by +/- SPREAD_FALLBACK. */
export const MIN_SAMPLES_FOR_QUARTILES = 4;
export const SPREAD_FALLBACK = 0.25;
/** Axis labels closer than this (track %) to a reset/now marker are dropped. */
export const MIN_TICK_GAP_PCT = 6;

export type EtaUnknownReason =
  | "no-samples"
  | "bad-now"
  | "bad-start"
  | "future-start"
  | "stale"
  | "bad-telemetry-age"
  | "bad-stale-threshold"
  | "bad-work-ahead";

export type EtaEstimate =
  | { kind: "unknown"; reason: EtaUnknownReason; label: string }
  | {
      kind: "remaining";
      lowMs: number;
      highMs: number;
      medianMs: number;
      elapsedMs: number;
      label: string;
    }
  | { kind: "over"; overMs: number; medianMs: number; elapsedMs: number; label: string }
  | { kind: "queued"; lowMs: number; highMs: number; medianMs: number; label: string };

export interface EtaInput {
  /** Durations (ms) of recently completed runs. Non-finite / <=0 are ignored. */
  completedDurationsMs: readonly number[];
  nowMs: number;
  /** Required for active runs. */
  startedAtMs?: number | null;
  /** Age of the telemetry feeding this estimate; undefined = not tracked. */
  telemetryAgeS?: number | null;
  staleAfterS?: number;
}

function unknown(reason: EtaUnknownReason): EtaEstimate {
  return { kind: "unknown", reason, label: ETA_UNKNOWN_LABEL };
}

export function cleanDurations(values: readonly number[]): number[] {
  return values.filter((v) => typeof v === "number" && Number.isFinite(v) && v > 0);
}

function quantile(sorted: readonly number[], q: number): number {
  if (sorted.length === 1) return sorted[0];
  const pos = (sorted.length - 1) * q;
  const lo = Math.floor(pos);
  const hi = Math.ceil(pos);
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo);
}

export function summarizeDurations(
  values: readonly number[],
): { median: number; low: number; high: number; n: number } | null {
  const sorted = cleanDurations(values).sort((a, b) => a - b);
  if (sorted.length === 0) return null;
  const median = quantile(sorted, 0.5);
  if (sorted.length < MIN_SAMPLES_FOR_QUARTILES) {
    return {
      median,
      low: median * (1 - SPREAD_FALLBACK),
      high: median * (1 + SPREAD_FALLBACK),
      n: sorted.length,
    };
  }
  return { median, low: quantile(sorted, 0.25), high: quantile(sorted, 0.75), n: sorted.length };
}

/** "<1m", "5m", "1h 05m". Never negative, never NaN. */
export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "<1m";
  const mins = Math.ceil(ms / MINUTE_MS);
  if (mins < 1) return "<1m";
  if (mins < 60) return `${mins}m`;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  return m === 0 ? `${h}h` : `${h}h ${String(m).padStart(2, "0")}m`;
}

function formatRange(lowMs: number, highMs: number, suffix: string): string {
  const a = formatDurationMs(lowMs);
  const b = formatDurationMs(highMs);
  if (a === b) return `~${a} ${suffix}`;
  const compact = a.endsWith("m") && !a.includes("h") && b.endsWith("m") && !b.includes("h");
  return `~${compact ? a.slice(0, -1) : a}–${b} ${suffix}`;
}

function telemetryGate(input: EtaInput): EtaEstimate | null {
  if (!Number.isFinite(input.nowMs)) return unknown("bad-now");
  const staleAfterS = input.staleAfterS ?? DEFAULT_STALE_AFTER_S;
  if (!Number.isFinite(staleAfterS) || staleAfterS < 0) return unknown("bad-stale-threshold");
  const age = input.telemetryAgeS;
  if (age !== undefined && age !== null) {
    if (!Number.isFinite(age) || age < 0) return unknown("bad-telemetry-age");
    if (age > staleAfterS) return unknown("stale");
  }
  return null;
}

/** ETA for a running job: median of history minus elapsed, floored at 0, overrun surfaced honestly. */
export function estimateActiveEta(input: EtaInput): EtaEstimate {
  const gated = telemetryGate(input);
  if (gated) return gated;
  const stats = summarizeDurations(input.completedDurationsMs);
  if (!stats) return unknown("no-samples");
  const start = input.startedAtMs;
  if (typeof start !== "number" || !Number.isFinite(start)) return unknown("bad-start");
  if (start > input.nowMs) return unknown("future-start");

  const elapsedMs = input.nowMs - start;
  if (elapsedMs >= stats.median) {
    const overMs = elapsedMs - stats.median;
    return {
      kind: "over",
      overMs,
      medianMs: stats.median,
      elapsedMs,
      label: `Over estimate (+${formatDurationMs(overMs)})`,
    };
  }
  const lowMs = Math.max(0, stats.low - elapsedMs);
  const highMs = Math.max(lowMs, stats.high - elapsedMs, stats.median - elapsedMs);
  return {
    kind: "remaining",
    lowMs,
    highMs,
    medianMs: stats.median,
    elapsedMs,
    label: formatRange(lowMs, highMs, "left"),
  };
}

/** Projection for a queued job: wait for work ahead (range) plus its own median run. */
export function estimateQueuedEta(
  input: Omit<EtaInput, "startedAtMs"> & { aheadLowMs?: number; aheadHighMs?: number },
): EtaEstimate {
  const gated = telemetryGate(input);
  if (gated) return gated;
  const aLow = input.aheadLowMs ?? 0;
  const aHigh = input.aheadHighMs ?? aLow;
  if (!Number.isFinite(aLow) || aLow < 0 || !Number.isFinite(aHigh) || aHigh < 0) {
    return unknown("bad-work-ahead");
  }
  const stats = summarizeDurations(input.completedDurationsMs);
  if (!stats) return unknown("no-samples");
  const lowMs = aLow + stats.low;
  const highMs = Math.max(aLow, aHigh) + stats.high;
  return {
    kind: "queued",
    lowMs,
    highMs,
    medianMs: stats.median,
    label: formatRange(lowMs, highMs, "until done"),
  };
}

// ---------------------------------------------------------------- geometry

export interface TimelineWindow {
  nowMs: number;
  pastMs: number;
  futureMs: number;
}

export function timeToPct(win: TimelineWindow, tMs: number): number | null {
  const span = win.pastMs + win.futureMs;
  if (!Number.isFinite(tMs) || !Number.isFinite(win.nowMs) || !(span > 0)) return null;
  return ((tMs - (win.nowMs - win.pastMs)) / span) * 100;
}

export function nowPctForWindow(win: TimelineWindow): number {
  return timeToPct(win, win.nowMs) ?? 0;
}

/** Bar for [startMs,endMs] clipped to the visible window; null when entirely outside or invalid. */
export function spanToBar(
  win: TimelineWindow,
  startMs: number,
  endMs: number,
): { startPct: number; widthPct: number } | null {
  const s = timeToPct(win, startMs);
  const e = timeToPct(win, endMs);
  if (s === null || e === null || e < s) return null;
  const left = Math.max(0, s);
  const right = Math.min(100, e);
  if (right <= left) return null;
  return { startPct: left, widthPct: right - left };
}

export interface ResetWindowInput {
  id: string;
  label: string;
  shortTag?: string;
  /** Epoch ms or ISO string. */
  resetsAt: number | string | null | undefined;
}

function parseTime(v: number | string | null | undefined): number | null {
  if (typeof v === "number") return Number.isFinite(v) ? v : null;
  if (typeof v === "string") {
    const t = Date.parse(v);
    return Number.isFinite(t) ? t : null;
  }
  return null;
}

/** Reset markers positioned from real reset times; past/invalid/out-of-window resets are omitted. */
export function buildResetMarkers(
  win: TimelineWindow,
  resets: readonly ResetWindowInput[],
): SwimlaneResetMarker[] {
  const out: SwimlaneResetMarker[] = [];
  for (const r of resets) {
    const at = parseTime(r.resetsAt);
    if (at === null || at <= win.nowMs) continue;
    const pct = timeToPct(win, at);
    if (pct === null || pct > 100) continue;
    const countdown = formatDurationMs(at - win.nowMs);
    out.push({
      id: r.id,
      label: r.label,
      shortTag: `${r.shortTag ?? r.label} · ${countdown}`,
      positionPct: pct,
      title: `${r.label} in ${countdown}`,
    });
  }
  return out.sort((a, b) => a.positionPct - b.positionPct);
}

/** Hourly axis ticks around NOW (-past … +future) positioned on the same scale as bars. */
export function buildAxisTicks(win: TimelineWindow): SwimlaneAxisTick[] {
  const ticks: SwimlaneAxisTick[] = [];
  const startH = -Math.floor(win.pastMs / HOUR_MS);
  const endH = Math.floor(win.futureMs / HOUR_MS);
  for (let h = startH; h <= endH; h++) {
    if (h === 0) continue;
    const pct = timeToPct(win, win.nowMs + h * HOUR_MS);
    if (pct === null) continue;
    ticks.push({ label: `${h > 0 ? "+" : "-"}${Math.abs(h)}h`, positionPct: pct, kind: "regular" });
  }
  ticks.push({ label: "NOW", positionPct: nowPctForWindow(win), kind: "now" });
  return ticks.sort((a, b) => a.positionPct - b.positionPct);
}

/** Drop regular axis labels that would overlap NOW or a reset label. */
export function resolveTickCollisions(
  ticks: readonly SwimlaneAxisTick[],
  resetMarkers: readonly SwimlaneResetMarker[],
  minGapPct = MIN_TICK_GAP_PCT,
): SwimlaneAxisTick[] {
  const anchors = [
    ...resetMarkers.map((m) => m.positionPct),
    ...ticks.filter((t) => t.kind === "now").map((t) => t.positionPct),
  ];
  return ticks.filter((t) => {
    if (t.kind !== "regular") return true;
    return !anchors.some((a) => Math.abs(a - t.positionPct) < minGapPct);
  });
}

/** Greedy sub-row assignment so overlapping bars in one lane stack instead of covering each other. */
export function assignSwimlaneRows<T extends Pick<SwimlaneTask, "id" | "startPct" | "widthPct">>(
  tasks: readonly T[],
): {
  rows: Map<string, number>;
  rowCount: number;
} {
  const order = [...tasks].sort((a, b) => a.startPct - b.startPct);
  const rowEnds: number[] = [];
  const rows = new Map<string, number>();
  for (const t of order) {
    const start = Number.isFinite(t.startPct) ? t.startPct : 0;
    const end = start + (Number.isFinite(t.widthPct) ? Math.max(0, t.widthPct) : 0);
    let row = rowEnds.findIndex((e) => e <= start);
    if (row === -1) {
      row = rowEnds.length;
      rowEnds.push(end);
    } else {
      rowEnds[row] = end;
    }
    rows.set(t.id, row);
  }
  return { rows, rowCount: Math.max(1, rowEnds.length) };
}
