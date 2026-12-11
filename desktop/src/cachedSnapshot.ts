/**
 * Cached live snapshot persistence & honest catching-up / reconnecting status model.
 *
 * Persists only verified non-demo DashboardSnapshot payloads in localStorage so reopening
 * the desktop window renders immediately without a blank loading wall, while always
 * showing a calm, honest Cached Snapshot / Reconnecting status indicator (never pretending
 * cached or stale telemetry is live, and never reporting unknown snapshot age as 0s).
 */

import type { ConnectionStatus } from "./connectionRuntime";
import type { DataSource } from "./daemonApi";
import { age } from "./format";
import type { StorageLike } from "./shellState";
import type { DashboardSnapshot } from "./types";

export const CACHED_SNAPSHOT_STORAGE_KEY = "fw_desktop_cached_snapshot_v1";
export const CACHED_SNAPSHOT_SCHEMA_VERSION = 1;
export const CACHED_SNAPSHOT_MAX_AGE_MS = 7 * 24 * 60 * 60 * 1000;
export const CACHED_SNAPSHOT_REASON = "Showing last cached snapshot while reconnecting to daemon.";

const MS_PER_SECOND = 1000;

export interface CachedSnapshotRecord {
  schema: number;
  cachedAtMs: number;
  snapshot: DashboardSnapshot;
}

export type CatchingUpVariant = "reconnecting" | "updating" | "cached" | "stale";

export interface CatchingUpStatus {
  visible: boolean;
  variant: CatchingUpVariant;
  label: string;
  detail: string;
  ageLabel: string | null;
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isValidCachedDashboardSnapshot(raw: unknown): raw is DashboardSnapshot {
  if (!isObject(raw)) return false;
  if (raw.demo === true) return false;
  if (typeof raw.schema !== "number" || !Number.isFinite(raw.schema)) return false;
  if (typeof raw.health !== "string" || typeof raw.watcher !== "string") return false;
  if (!Array.isArray(raw.meters)) return false;
  return true;
}

export function loadCachedSnapshot(
  storage: StorageLike | null,
  nowMs: number = Date.now(),
): CachedSnapshotRecord | null {
  if (!storage) return null;
  try {
    const raw = storage.getItem(CACHED_SNAPSHOT_STORAGE_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (!isObject(parsed)) return null;
    if (parsed.schema !== CACHED_SNAPSHOT_SCHEMA_VERSION) return null;
    const cachedAtMs = parsed.cachedAtMs;
    if (typeof cachedAtMs !== "number" || !Number.isFinite(cachedAtMs) || cachedAtMs <= 0) return null;
    if (nowMs - cachedAtMs > CACHED_SNAPSHOT_MAX_AGE_MS) return null;
    if (!isValidCachedDashboardSnapshot(parsed.snapshot)) return null;
    return {
      schema: CACHED_SNAPSHOT_SCHEMA_VERSION,
      cachedAtMs,
      snapshot: parsed.snapshot,
    };
  } catch {
    return null;
  }
}

export function saveCachedSnapshot(
  snapshot: DashboardSnapshot,
  savedAtMs: number,
  storage: StorageLike | null,
): boolean {
  if (!storage || snapshot.demo) return false;
  if (!Number.isFinite(savedAtMs) || savedAtMs <= 0) return false;
  try {
    const record: CachedSnapshotRecord = {
      schema: CACHED_SNAPSHOT_SCHEMA_VERSION,
      cachedAtMs: Math.floor(savedAtMs),
      snapshot,
    };
    storage.setItem(CACHED_SNAPSHOT_STORAGE_KEY, JSON.stringify(record));
    return true;
  } catch {
    return false;
  }
}

function computeSnapshotAgeLabel(
  snapshot: DashboardSnapshot | null,
  cachedAtMs: number | null,
  nowMs: number,
): string | null {
  if (cachedAtMs !== null && Number.isFinite(cachedAtMs) && cachedAtMs > 0 && Number.isFinite(nowMs)) {
    const deltaS = (nowMs - cachedAtMs) / MS_PER_SECOND;
    if (deltaS >= 0) {
      return age(deltaS);
    }
    return null;
  }
  if (snapshot && typeof snapshot.snapshot_age_s === "number" && Number.isFinite(snapshot.snapshot_age_s) && snapshot.snapshot_age_s >= 0) {
    return age(snapshot.snapshot_age_s);
  }
  return null;
}

export function describeCatchingUpStatus(input: {
  snapshot: DashboardSnapshot | null;
  source: DataSource | null;
  connection: ConnectionStatus | null;
  busy: boolean;
  cachedAtMs?: number | null;
  nowMs: number;
}): CatchingUpStatus {
  const { snapshot, source, connection, busy, cachedAtMs = null, nowMs } = input;
  const hidden: CatchingUpStatus = {
    visible: false,
    variant: "cached",
    label: "",
    detail: "",
    ageLabel: null,
  };

  if (!snapshot || source?.kind === "demo") {
    return hidden;
  }

  const ageLabel = computeSnapshotAgeLabel(snapshot, cachedAtMs, nowMs);
  const agePhrase = ageLabel ? `snapshot ${ageLabel}` : "snapshot age unknown";

  if (connection?.transport === "reconnecting") {
    const retryPhrase =
      connection.retryInMs !== null && Number.isFinite(connection.retryInMs)
        ? ` · retrying in ${Math.max(1, Math.ceil(connection.retryInMs / MS_PER_SECOND))}s`
        : "";
    return {
      visible: true,
      variant: "reconnecting",
      label: "Cached snapshot · Reconnecting…",
      detail: `${agePhrase}${retryPhrase}`,
      ageLabel,
    };
  }

  if (busy && (cachedAtMs !== null || source?.kind === "snapshot" || (connection !== null && !connection.live))) {
    return {
      visible: true,
      variant: "updating",
      label: "Cached snapshot · Catching up…",
      detail: `${agePhrase} · syncing live daemon poll`,
      ageLabel,
    };
  }

  if (connection !== null && !connection.live) {
    if (connection.freshness === "stale") {
      return {
        visible: true,
        variant: "stale",
        label: "Stale snapshot · Refreshing soon",
        detail: `${agePhrase} · daemon poll behind`,
        ageLabel,
      };
    }
    return {
      visible: true,
      variant: "cached",
      label: connection.transport === "offline" ? "Cached snapshot · Daemon offline" : "Cached snapshot",
      detail: agePhrase,
      ageLabel,
    };
  }

  if (cachedAtMs !== null && source?.kind === "snapshot") {
    return {
      visible: true,
      variant: "cached",
      label: "Cached snapshot",
      detail: agePhrase,
      ageLabel,
    };
  }

  return hidden;
}
