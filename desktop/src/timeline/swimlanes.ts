import type { SwimlaneLane, SwimlaneLedTone, SwimlaneTask, SwimlaneTaskStatus } from "../components/timeline/types";
import type { DaemonDelegateRun } from "../daemonApi";

/// Builds the Timeline swimlanes from the daemon's delegate runs: one lane per provider, one bar per run.
///
/// The track matches the default swimlane ticks: it starts 2 hours before now and ends 4 hours after it, so NOW
/// sits at 33.3%. A bar is placed only from timestamps the daemon reported. A run with no readable timestamp is
/// left out instead of being drawn at an invented position, and no ETA is claimed for a running delegate.

const MS_PER_HOUR = 60 * 60 * 1000;
export const SWIMLANE_PAST_MS = 2 * MS_PER_HOUR;
export const SWIMLANE_FUTURE_MS = 4 * MS_PER_HOUR;
const SWIMLANE_WINDOW_MS = SWIMLANE_PAST_MS + SWIMLANE_FUTURE_MS;
const FULL_TRACK_PCT = 100;
/// The narrowest bar drawn, so a run that lasted seconds is still visible and clickable.
export const MIN_TASK_WIDTH_PCT = 1;
/// Unknown ETAs say so instead of guessing.
export const UNKNOWN_ETA_LABEL = "ETA unknown";
const UNNAMED_PROVIDER = "unknown provider";

const STATE_STATUS: Record<DaemonDelegateRun["state"], SwimlaneTaskStatus> = {
  starting: "active",
  working: "active",
  completed: "done",
  blocked: "done",
  no_change: "done",
  continued: "done",
  failed: "done",
  cancelled: "done",
};

const STATE_SUFFIX: Partial<Record<DaemonDelegateRun["state"], string>> = {
  blocked: " (blocked)",
  no_change: " (no change)",
  continued: " (continued)",
  failed: " (failed)",
  cancelled: " (cancelled)",
};

function parseMs(value: string | undefined | null): number | null {
  if (typeof value !== "string" || !value.trim()) return null;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? ms : null;
}

function clampPct(value: number): number {
  return Math.min(FULL_TRACK_PCT, Math.max(0, value));
}

/// Percentage across the track for an absolute time, before clamping.
export function trackPct(atMs: number, nowMs: number): number {
  return ((atMs - (nowMs - SWIMLANE_PAST_MS)) / SWIMLANE_WINDOW_MS) * FULL_TRACK_PCT;
}

/// One bar for a delegate run, or null when the run has no usable time or lies entirely off the track.
export function delegateTask(run: DaemonDelegateRun, nowMs: number): SwimlaneTask | null {
  const status = STATE_STATUS[run.state];
  if (!status) return null;
  const startMs = parseMs(run.started_at) ?? parseMs(run.updated_at);
  if (startMs === null) return null;
  const endMs = status === "active" ? nowMs : parseMs(run.completed_at) ?? parseMs(run.updated_at);
  if (endMs === null) return null;
  const rawStart = trackPct(startMs, nowMs);
  const rawEnd = trackPct(Math.max(startMs, endMs), nowMs);
  if (rawEnd < 0 || rawStart > FULL_TRACK_PCT) return null;
  const width = Math.max(MIN_TASK_WIDTH_PCT, clampPct(rawEnd) - clampPct(rawStart));
  const startPct = Math.min(clampPct(rawStart), FULL_TRACK_PCT - width);
  const name = run.title?.trim() || run.id;
  const label = `${name}${STATE_SUFFIX[run.state] ?? ""}`;
  return {
    id: run.id,
    label,
    status,
    startPct,
    widthPct: width,
    title: `${label} · ${run.model} · ${run.state}`,
    ...(status === "active" ? { etaLabel: UNKNOWN_ETA_LABEL } : {}),
  };
}

function laneTone(runs: readonly DaemonDelegateRun[]): SwimlaneLedTone {
  if (runs.some((run) => run.state === "failed" || run.state === "blocked")) return "danger";
  if (runs.some((run) => STATE_STATUS[run.state] === "active")) return "ok";
  return "idle";
}

/// Lanes for every provider that has at least one run on the visible track, sorted by provider name.
export function buildDelegateSwimlanes(runs: readonly DaemonDelegateRun[], nowMs: number): SwimlaneLane[] {
  if (!Number.isFinite(nowMs)) return [];
  const byProvider = new Map<string, DaemonDelegateRun[]>();
  for (const run of runs) {
    const provider = run.provider?.trim() || UNNAMED_PROVIDER;
    byProvider.set(provider, [...(byProvider.get(provider) ?? []), run]);
  }
  const lanes: SwimlaneLane[] = [];
  for (const [provider, providerRuns] of byProvider) {
    const visible = providerRuns.flatMap((run) => {
      const task = delegateTask(run, nowMs);
      return task ? [{ run, task }] : [];
    });
    if (visible.length === 0) continue;
    const tasks = visible.map(({ task }) => task).sort((a, b) => a.startPct - b.startPct || a.id.localeCompare(b.id));
    const active = tasks.filter((task) => task.status === "active").length;
    lanes.push({
      id: `provider:${provider}`,
      name: provider,
      subtitle: `${active} running · ${tasks.length - active} finished`,
      ledTone: laneTone(visible.map(({ run }) => run)),
      tasks,
    });
  }
  return lanes.sort((a, b) => a.name.localeCompare(b.name));
}
