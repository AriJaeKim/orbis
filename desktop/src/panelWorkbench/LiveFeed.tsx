import { isPageHidden } from "../useIdlePreload";
import { readView, writeView } from "../viewCache";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";

/// Loads one daemon feed for a workbench panel and renders the panel with it.
///
/// While the request is in flight, or after it fails, the panel renders with `null`, so it shows its own
/// fail-closed "unavailable" state. A failure is reported with a retry button. Nothing is ever filled in with
/// sample data.

type FeedState<T> =
  | { kind: "loading"; revision: number; refreshRevision: number }
  | { kind: "ready" | "stale" | "cached"; data: T; revision: number; refreshRevision: number }
  | { kind: "error"; revision: number; refreshRevision: number };

export type SensorState = "fresh" | "stale" | "uncertain" | "unknown";

export interface SensorEnvelope<T = number> {
  state: SensorState;
  value: T | null;
  observed_at_ms: number | null;
  age_ms: number | null;
  ttl_ms: number;
}

export interface TelemetryEnvelopeSnapshot {
  wave_inhibit?: boolean;
  sensors?: Partial<Record<"cpu" | "ram" | "disk" | "gpu", unknown>>;
}

const SENSOR_KEYS = ["cpu", "ram", "disk", "gpu"] as const;
type SensorKey = (typeof SENSOR_KEYS)[number];
const SENSOR_LABELS: Record<SensorKey, string> = {
  cpu: "CPU",
  ram: "RAM",
  disk: "DISK",
  gpu: "GPU",
};
const SENSOR_BADGES: Record<SensorState, "FRESH" | "STALE" | "UNCERTAIN" | "UNKNOWN"> = {
  fresh: "FRESH",
  stale: "STALE",
  uncertain: "UNCERTAIN",
  unknown: "UNKNOWN",
};

function validPct(raw: unknown): number | null {
  if (typeof raw !== "number" || !Number.isFinite(raw) || raw < 0 || raw > 100) return null;
  return raw;
}

function finiteOrNull(raw: unknown): number | null {
  return typeof raw === "number" && Number.isFinite(raw) ? raw : null;
}

/// Normalizes an untrusted sensor envelope payload without fabricating `0` for missing or invalid probes.
export function normalizeSensorEnvelope(raw: unknown): SensorEnvelope<number> {
  if (!raw || typeof raw !== "object") {
    return { state: "unknown", value: null, observed_at_ms: null, age_ms: null, ttl_ms: 0 };
  }
  const obj = raw as Record<string, unknown>;
  const rawState = typeof obj.state === "string" ? obj.state.trim().toLowerCase() : "";
  const state: SensorState = Object.prototype.hasOwnProperty.call(SENSOR_BADGES, rawState)
    ? (rawState as SensorState)
    : "uncertain";
  const observed_at_ms = finiteOrNull(obj.observed_at_ms);
  const age_ms = finiteOrNull(obj.age_ms);
  const ttl_ms = finiteOrNull(obj.ttl_ms) ?? 0;
  if (state === "unknown" || state === "uncertain") {
    return { state, value: null, observed_at_ms, age_ms, ttl_ms };
  }
  const value = validPct(obj.value);
  if (value === null) {
    const nextState: SensorState = state === "stale" && obj.value == null ? "stale" : "uncertain";
    return { state: nextState, value: null, observed_at_ms, age_ms, ttl_ms };
  }
  return { state, value, observed_at_ms, age_ms, ttl_ms };
}

/// Returns a finite reading for charts, or `NaN` so charts draw an explicit gap instead of flatlining at `0`.
export function sensorChartValue(envelope: SensorEnvelope<number> | null | undefined): number {
  if (!envelope || envelope.state === "unknown" || envelope.state === "uncertain") return Number.NaN;
  return validPct(envelope.value) ?? Number.NaN;
}

/// Formats a sensor reading for dark-cockpit status badges; never displays missing or invalid probes as `0%`.
export function formatSensorReading(envelope: SensorEnvelope<number> | null | undefined): string {
  if (!envelope || envelope.state === "unknown") return "UNKNOWN";
  if (envelope.state === "uncertain") return "UNCERTAIN";
  const v = sensorChartValue(envelope);
  if (Number.isNaN(v)) return envelope.state === "stale" ? "STALE" : "UNCERTAIN";
  return `${v}% ${SENSOR_BADGES[envelope.state]}`;
}

function worstSensorState(states: SensorState[]): SensorState {
  if (states.includes("uncertain")) return "uncertain";
  if (states.includes("unknown")) return "unknown";
  if (states.includes("stale")) return "stale";
  return "fresh";
}

function inspectTelemetrySnapshot<T>(
  state: FeedState<T>,
): { waveInhibit: boolean; entries: Array<[SensorKey, SensorEnvelope<number>]>; sensorState: SensorState } {
  const fallback: SensorState =
    state.kind === "ready" ? "fresh" : state.kind === "stale" || state.kind === "cached" ? "stale" : "unknown";
  if (!("data" in state) || !state.data || typeof state.data !== "object") {
    return { waveInhibit: false, entries: [], sensorState: fallback };
  }
  const snap = state.data as TelemetryEnvelopeSnapshot;
  const waveInhibit = snap.wave_inhibit === true;
  if (!snap.sensors || typeof snap.sensors !== "object") {
    return { waveInhibit, entries: [], sensorState: fallback };
  }
  const entries: Array<[SensorKey, SensorEnvelope<number>]> = [];
  for (const key of SENSOR_KEYS) {
    if (!Object.prototype.hasOwnProperty.call(snap.sensors, key)) continue;
    const normalized = normalizeSensorEnvelope(snap.sensors[key]);
    const downgraded: SensorEnvelope<number> =
      (state.kind === "stale" || state.kind === "cached") && normalized.state === "fresh"
        ? { ...normalized, state: "stale" }
        : normalized;
    entries.push([key, downgraded]);
  }
  return {
    waveInhibit,
    entries,
    sensorState: entries.length > 0 ? worstSensorState(entries.map(([, env]) => env.state)) : fallback,
  };
}

export interface LiveFeedProps<T> {
  /// Short name of the daemon source, shown in status text ("RAG index", "Provider sign-in status").
  source: string;
  load: () => Promise<T>;
  pollMs?: number;
  /// `reload` reads the feed again. `revision` increments on every live load; `refreshRevision` increments on explicit reload.
  render: (data: T | null, reload: () => void, revision: number, refreshRevision: number) => ReactNode;
}

function lastReading<T>(load: () => Promise<T>, revision: number, refreshRevision: number): FeedState<T> {
  const data = readView<T>(load);
  return data === null
    ? { kind: "loading", revision, refreshRevision }
    : { kind: "cached", data, revision, refreshRevision };
}

function serializeReading(data: unknown): string | null {
  if (data === null || data === undefined) return null;
  try {
    return JSON.stringify(data);
  } catch {
    return null;
  }
}

export function LiveFeed<T>({ source, load, render, pollMs }: LiveFeedProps<T>) {
  const revisionRef = useRef(0);
  const refreshRevRef = useRef(0);
  const prevLoadRef = useRef(load);
  const lastJsonRef = useRef<string | null>(serializeReading(readView<T>(load)));
  const [state, setState] = useState<FeedState<T>>(() => lastReading(load, 0, 0));
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((n) => n + 1), []);

  // eslint-disable-next-line no-restricted-syntax -- external sync: fetch the daemon feed, pause polling while hidden, and drop stale replies.
  useEffect(() => {
    let alive = true;
    let inFlight = false;
    let deferredWhileHidden = false;
    let pendingVisibleRefresh = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let isManualRefresh = attempt > 0;
    if (prevLoadRef.current !== load) {
      prevLoadRef.current = load;
      lastJsonRef.current = serializeReading(readView<T>(load));
    }
    const clearPollTimer = () => {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
    };
    const scheduleNext = () => {
      clearPollTimer();
      if (alive && pollMs && !isPageHidden()) {
        timer = setTimeout(() => {
          timer = undefined;
          void refresh();
        }, pollMs);
      }
    };
    async function refresh() {
      if (!alive || inFlight) return;
      if (!isManualRefresh && isPageHidden()) {
        deferredWhileHidden = true;
        clearPollTimer();
        return;
      }
      deferredWhileHidden = false;
      inFlight = true;
      clearPollTimer();
      try {
        const data = await load();
        if (alive) {
          writeView(load, data);
          const nextJson = serializeReading(data);
          const contentChanged = nextJson === null || nextJson !== lastJsonRef.current;
          lastJsonRef.current = nextJson;
          if (contentChanged) {
            revisionRef.current += 1;
          }
          if (isManualRefresh) {
            refreshRevRef.current += 1;
            isManualRefresh = false;
          }
          setState({ kind: "ready", data, revision: revisionRef.current, refreshRevision: refreshRevRef.current });
        }
      } catch {
        if (alive) {
          writeView(load, null);
          // Only data this mount saw live may show as stale; an unverified cached reading fails closed.
          setState((prev) => {
            if (prev.kind === "ready" || prev.kind === "stale") {
              return { kind: "stale", data: prev.data, revision: prev.revision, refreshRevision: prev.refreshRevision };
            }
            lastJsonRef.current = null;
            return { kind: "error", revision: revisionRef.current, refreshRevision: refreshRevRef.current };
          });
        }
      } finally {
        inFlight = false;
      }
      if (pendingVisibleRefresh && alive && !isPageHidden()) {
        pendingVisibleRefresh = false;
        void refresh();
        return;
      }
      scheduleNext();
    }
    const onVisibilityChange = () => {
      if (!alive) return;
      if (isPageHidden()) {
        pendingVisibleRefresh = false;
        clearPollTimer();
      } else if (pollMs || deferredWhileHidden) {
        if (inFlight) {
          pendingVisibleRefresh = true;
        } else {
          void refresh();
        }
      }
    };
    if (!pollMs) setState(lastReading(load, revisionRef.current, refreshRevRef.current));
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }
    void refresh();
    return () => {
      alive = false;
      clearPollTimer();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
    };
  }, [load, attempt, pollMs]);

  const telemetry = inspectTelemetrySnapshot(state);

  return (
    <div
      className="live-feed"
      data-testid="live-feed"
      data-feed-state={state.kind}
      data-sensor-state={telemetry.sensorState}
      data-wave-inhibit={telemetry.waveInhibit ? "true" : "false"}
    >
      {state.kind === "loading" && <p className="muted small" role="status">Reading {source} from the daemon…</p>}
      {state.kind === "cached" && <p className="muted small" role="status">Showing the last reading while {source} refreshes.</p>}
      {state.kind === "stale" && (
        <p className="banner" role="alert">
          {source} is stale. Showing the last successful snapshot. <button type="button" onClick={retry}>Retry</button>
        </p>
      )}
      {state.kind === "error" && (
        <p className="banner" role="alert" data-testid="live-feed-error">
          {source} could not be read from the daemon.{" "}
          <button type="button" onClick={retry}>Retry</button>
        </p>
      )}
      {state.kind === "ready" && (
        <p className="muted small" role="status">
          Live from the daemon. <button type="button" onClick={retry}>Refresh</button>
        </p>
      )}
      {(telemetry.waveInhibit || telemetry.entries.length > 0) && (
        <div className="muted small" data-testid="live-feed-sensors" role="status">
          {telemetry.waveInhibit && (
            <span className="tag" data-testid="wave-inhibit-badge" data-wave-inhibit="true">
              WAVE INHIBIT
            </span>
          )}
          {telemetry.entries.map(([key, env]) => (
            <span
              key={key}
              className="tag"
              data-testid={`sensor-badge-${key}`}
              data-sensor-state={env.state}
            >
              {SENSOR_LABELS[key]} {formatSensorReading(env)}
            </span>
          ))}
        </div>
      )}
      {render("data" in state ? state.data : null, retry, state.revision, state.refreshRevision)}
    </div>
  );
}
