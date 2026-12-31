// Step 13: one connection owner for the GUI <-> fw-daemon link, after T3 Code's connection runtime
// (single retry owner, probe before reconnect, transport health kept apart from data freshness).
//
// Pure and deterministic: the clock and the 0..1 random source are injected, and nothing here touches the network.
// Rust still does every dial (daemon_client.rs); this module only decides WHEN the window asks again and HOW the
// answer may be labelled. Cached or stale data is never reported as live.

/** Transport health: is the daemon answering this window right now? */
export type TransportState = "connected" | "reconnecting" | "offline";
/**
 * Data freshness, separate from transport. "cached" = not from a live reply (or the link is down), "unknown" = live
 * but with no trustworthy age (fail-closed: never shown as live).
 */
export type DataFreshness = "fresh" | "stale" | "cached" | "unknown";
/** What woke the runtime. */
export type WakeTrigger = "periodic" | "manual" | "focus" | "online" | "retry_timer" | "unanswered";
/** probe = ask the established link; reconnect = a fresh attempt while down; wait = do nothing now. */
export type WakeAction = "probe" | "reconnect" | "wait";
/** transient = retried with backoff; blocked = auth/config failure that waits for an explicit wakeup. */
export type FailureKind = "transient" | "blocked";

export interface ConnectionConfig {
  /** Delay cap for the first retry; doubles per attempt. */
  baseDelayMs: number;
  /** Ceiling on any retry delay. */
  maxDelayMs: number;
  /** Live data older than this is "stale", never "fresh". */
  staleThresholdMs: number;
  /** A data stamp more than this far in the future has no trustworthy age ("unknown"). */
  futureSkewMs: number;
}

export const DEFAULT_CONNECTION_CONFIG: Readonly<ConnectionConfig> = Object.freeze({
  baseDelayMs: 2_000,
  maxDelayMs: 60_000,
  // Matches daemonApi's STALE_MIN_S floor (5 minutes).
  staleThresholdMs: 300_000,
  // Matches daemonApi's FUTURE_SKEW_MS.
  futureSkewMs: 5_000,
});

/** Highest exponent used before the cap; keeps 2 ** attempt finite for any attempt count. */
const MAX_EXPONENT = 30;

const clamp01 = (r: number): number => (Number.isFinite(r) ? Math.min(1, Math.max(0, r)) : 0);

/** Un-jittered delay ceiling for `attempt` (0-based): min(maxDelayMs, baseDelayMs * 2^attempt). */
export function backoffCapMs(attempt: number, config: ConnectionConfig = DEFAULT_CONNECTION_CONFIG): number {
  const n = Number.isFinite(attempt) && attempt > 0 ? Math.floor(attempt) : 0;
  const base = Math.max(0, config.baseDelayMs);
  const max = Math.max(base, config.maxDelayMs);
  return Math.min(max, base * 2 ** Math.min(n, MAX_EXPONENT));
}

/**
 * Jittered, capped exponential backoff ("equal jitter"): a delay in [cap/2, cap] so retries from many windows spread
 * out but never fire sooner than half the cap. `random` returns 0..1 (out-of-range values are clamped).
 */
export function backoffDelayMs(
  attempt: number,
  config: ConnectionConfig = DEFAULT_CONNECTION_CONFIG,
  random: () => number = Math.random,
): number {
  const cap = backoffCapMs(attempt, config);
  const half = cap / 2;
  return Math.round(half + clamp01(random()) * half);
}

/** Freshness of the shown data. Only a connected transport with a recent, trustworthy stamp is "fresh". */
export function classifyFreshness(input: {
  transport: TransportState;
  fromLive: boolean;
  dataAsOfMs: number | null;
  nowMs: number;
  config?: ConnectionConfig;
}): DataFreshness {
  const config = input.config ?? DEFAULT_CONNECTION_CONFIG;
  if (!input.fromLive || input.transport !== "connected") return "cached";
  if (input.dataAsOfMs === null || !Number.isFinite(input.dataAsOfMs)) return "unknown";
  const ageMs = input.nowMs - input.dataAsOfMs;
  if (ageMs < -config.futureSkewMs) return "unknown";
  return ageMs > config.staleThresholdMs ? "stale" : "fresh";
}

/** The one test for showing data as live: connected AND fresh. */
export function isLiveDisplay(transport: TransportState, freshness: DataFreshness): boolean {
  return transport === "connected" && freshness === "fresh";
}

export interface ConnectionSnapshot {
  transport: TransportState;
  /** Consecutive failed attempts since the last fresh delivery (drives the backoff). */
  attempt: number;
  /** The attempt now running, if any. Only one runs at a time. */
  inFlight: "probe" | "reconnect" | null;
  /** When the single pending retry is due, or null when none is scheduled. */
  nextRetryAtMs: number | null;
  /** Epoch ms the shown data describes, or null when unknown. */
  dataAsOfMs: number | null;
  /** True only while the shown data came from the last live reply on a still-connected link. */
  dataFromLive: boolean;
  failure: FailureKind | null;
}

export interface ConnectionStatus {
  transport: TransportState;
  freshness: DataFreshness;
  /** connected && fresh. Nothing else may be labelled live. */
  live: boolean;
  /** Milliseconds until the pending retry, or null. */
  retryInMs: number | null;
}

/** Badge text per transport state and per freshness. */
export const TRANSPORT_LABEL: Record<TransportState, string> = {
  connected: "Connected",
  reconnecting: "Reconnecting",
  offline: "Disconnected",
};
export const FRESHNESS_LABEL: Record<DataFreshness, string> = {
  fresh: "Fresh",
  stale: "Stale data",
  cached: "Cached data",
  unknown: "Data age unknown",
};

/** Status for display at `nowMs` (freshness ages with the clock, so it is computed per render, not stored). */
export function connectionStatus(
  snap: ConnectionSnapshot,
  nowMs: number,
  config: ConnectionConfig = DEFAULT_CONNECTION_CONFIG,
): ConnectionStatus {
  const freshness = classifyFreshness({
    transport: snap.transport, fromLive: snap.dataFromLive, dataAsOfMs: snap.dataAsOfMs, nowMs, config,
  });
  return {
    transport: snap.transport,
    freshness,
    live: isLiveDisplay(snap.transport, freshness),
    retryInMs: snap.nextRetryAtMs === null ? null : Math.max(0, snap.nextRetryAtMs - nowMs),
  };
}

/** One fixed, user-facing line for a status (never a token, path or raw error). */
export function connectionStatusText(status: ConnectionStatus): string {
  const transport = TRANSPORT_LABEL[status.transport];
  if (status.live) return `${transport} to the local daemon; data is fresh.`;
  const retry = status.retryInMs === null ? "" : ` Retrying in ${Math.ceil(status.retryInMs / 1000)} s.`;
  const waits = status.transport === "offline" ? " Waiting for Refresh." : "";
  return `${transport}; ${FRESHNESS_LABEL[status.freshness].toLowerCase()} is not live.${retry}${waits}`;
}

export interface ConnectionRuntimeOptions {
  config?: Partial<ConnectionConfig>;
  now?: () => number;
  random?: () => number;
}

/**
 * The single owner of retry state. Callers ask `wake(trigger)` before every attempt and report the outcome with
 * `deliver` or `fail`; the runtime keeps at most one attempt in flight and at most one retry pending.
 */
export class ConnectionRuntime {
  readonly config: ConnectionConfig;
  private readonly now: () => number;
  private readonly random: () => number;
  private state: ConnectionSnapshot = {
    // Nothing has answered yet: the first wake is a reconnect attempt, and no data is live.
    transport: "reconnecting",
    attempt: 0,
    inFlight: null,
    nextRetryAtMs: null,
    dataAsOfMs: null,
    dataFromLive: false,
    failure: null,
  };

  constructor(options: ConnectionRuntimeOptions = {}) {
    this.config = { ...DEFAULT_CONNECTION_CONFIG, ...options.config };
    this.now = options.now ?? Date.now;
    this.random = options.random ?? Math.random;
  }

  snapshot(): ConnectionSnapshot {
    return { ...this.state };
  }

  status(nowMs: number = this.now()): ConnectionStatus {
    return connectionStatus(this.state, nowMs, this.config);
  }

  /**
   * Decide what a wakeup does. A connected link is probed, never torn down blindly; a down link reconnects only when
   * its pending retry is due or the user asks; an auth/config block waits for an explicit wakeup. Returns "wait"
   * while an attempt is in flight so reconnect loops never compete.
   */
  wake(trigger: WakeTrigger): WakeAction {
    const s = this.state;
    if (s.inFlight !== null) return "wait";
    let action: WakeAction = "wait";
    if (s.transport === "connected") {
      action = trigger === "retry_timer" ? "wait" : "probe";
    } else if (s.transport === "reconnecting") {
      if (trigger === "manual") action = "reconnect";
      else if (trigger === "retry_timer") action = s.nextRetryAtMs !== null && this.now() >= s.nextRetryAtMs ? "reconnect" : "wait";
      else action = s.nextRetryAtMs === null ? "reconnect" : "wait";
    } else {
      action = trigger === "manual" || trigger === "focus" || trigger === "online" ? "reconnect" : "wait";
    }
    if (action !== "wait") this.state = { ...s, inFlight: action, nextRetryAtMs: null };
    return action;
  }

  /** A live reply arrived. Backoff resets only when the delivered data is fresh; stale or unknown-age keeps it. */
  deliver(dataAsOfMs: number | null): void {
    const asOf = dataAsOfMs !== null && Number.isFinite(dataAsOfMs) ? dataAsOfMs : null;
    const fresh = classifyFreshness({
      transport: "connected", fromLive: true, dataAsOfMs: asOf, nowMs: this.now(), config: this.config,
    }) === "fresh";
    this.state = {
      transport: "connected",
      attempt: fresh ? 0 : this.state.attempt,
      inFlight: null,
      nextRetryAtMs: null,
      dataAsOfMs: asOf,
      dataFromLive: true,
      failure: null,
    };
  }

  /**
   * The attempt failed. Whatever is shown becomes cached. Transient failures schedule exactly one jittered retry;
   * blocked failures go offline and wait for an explicit wakeup.
   */
  fail(kind: FailureKind): void {
    const s = this.state;
    if (kind === "blocked") {
      this.state = { ...s, transport: "offline", inFlight: null, nextRetryAtMs: null, dataFromLive: false, failure: kind };
      return;
    }
    const delay = backoffDelayMs(s.attempt, this.config, this.random);
    this.state = {
      ...s,
      transport: "reconnecting",
      attempt: s.attempt + 1,
      inFlight: null,
      nextRetryAtMs: this.now() + delay,
      dataFromLive: false,
      failure: kind,
    };
  }

  /** Abandon an in-flight attempt without an outcome (e.g. outside the Tauri window). */
  cancel(): void {
    this.state = { ...this.state, inFlight: null };
  }

  /** Milliseconds until the pending retry, or null when none is pending. */
  retryDelayMs(): number | null {
    const at = this.state.nextRetryAtMs;
    return at === null ? null : Math.max(0, at - this.now());
  }
}

export function createConnectionRuntime(options: ConnectionRuntimeOptions = {}): ConnectionRuntime {
  return new ConnectionRuntime(options);
}
