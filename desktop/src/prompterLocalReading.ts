import {
  liveViewToSnapshot,
  triageDaemonError,
  type DaemonErrorTriage,
  type DaemonLiveEvent,
  type DaemonNextAction,
  type DaemonThreadMessage,
  type DelegateState,
} from "./daemonApi";
import { isObj } from "./daemonValues";
import type { DashboardSnapshot } from "./types";

export interface LocalReadingState {
  /** Monotonic sequence counter incremented on every `local_reading_updated` event. */
  seq: number;
  /** Latest non-truncated reading object, or null when only a truncated marker arrived. */
  raw: Record<string, unknown> | null;
  /** Parsed dashboard snapshot derived from the latest non-truncated reading, or null. */
  snapshot: DashboardSnapshot | null;
  /** Latest `updated_at` timestamp observed on a reading event, if any. */
  updatedAt: string | null;
  /** Latest boolean `snapshot.estop.active` observed on a reading event, if present. */
  estopActive: boolean | null;
}

export function deriveNextLocalReading(
  previous: LocalReadingState | undefined,
  event: Extract<DaemonLiveEvent, { type: "local_reading_updated" }>,
  nowMs?: number,
): LocalReadingState {
  const seq = (previous?.seq ?? 0) + 1;
  const truncated = event.snapshot.truncated === true;
  const estopObj = isObj(event.snapshot.estop) ? event.snapshot.estop : null;
  const estopActive = typeof estopObj?.active === "boolean"
    ? estopObj.active
    : (previous?.estopActive ?? null);
  const raw = truncated ? (previous?.raw ?? null) : event.snapshot;
  const snapshot = truncated
    ? (previous?.snapshot ?? null)
    : liveViewToSnapshot(
        {
          source: "live",
          fallback_reason: null,
          status: event.snapshot,
          pacing: null,
          providers: null,
          snapshot: null,
        },
        nowMs,
      );
  const rawUpdated = typeof event.snapshot.updated_at === "string" && event.snapshot.updated_at.trim().length > 0
    ? event.snapshot.updated_at
    : null;
  const updatedAt = event.updated_at ?? rawUpdated ?? previous?.updatedAt ?? null;
  return { seq, raw, snapshot, updatedAt, estopActive };
}

/** The later of the polled and streamed readings, so an old event cannot mask a newer poll. */
export function latestReading(
  polled: DashboardSnapshot | null,
  streamed: DashboardSnapshot | null | undefined,
): DashboardSnapshot | null {
  if (!streamed) return polled;
  return !polled || Date.parse(streamed.now ?? "") > Date.parse(polled.now ?? "") ? streamed : polled;
}

export function normalizeDelegateState(raw: string): DelegateState {
  switch (raw.trim().toLowerCase()) {
    case "starting":
      return "starting";
    case "working":
    case "running":
      return "working";
    case "blocked":
      return "blocked";
    case "no_change":
      return "no_change";
    case "continued":
      return "continued";
    case "completed":
      return "completed";
    case "failed":
      return "failed";
    case "cancelled":
    case "canceled":
      return "cancelled";
    default:
      return "working";
  }
}

export function formatDaemonError(err: unknown, fallback: string): string {
  if (err && typeof err === "object" && ("code" in err || "next_action" in err || "daemon_code" in err)) {
    return triageDaemonError(err, fallback).guidance;
  }
  if (typeof err === "string" && err.trim().length > 0) return err;
  if (err && typeof err === "object" && "message" in err && typeof (err as { message: unknown }).message === "string") {
    const msg = (err as { message: string }).message.trim();
    if (msg.length > 0) return msg;
  }
  return fallback;
}

export { triageDaemonError, type DaemonErrorTriage, type DaemonNextAction, type DaemonThreadMessage };
