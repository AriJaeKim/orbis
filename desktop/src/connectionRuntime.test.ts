import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

import { OFFLINE } from "./api";
import {
  DEFAULT_CONNECTION_CONFIG, backoffCapMs, backoffDelayMs, classifyFreshness, connectionStatus, connectionStatusText,
  createConnectionRuntime, isLiveDisplay, type ConnectionConfig, type DataFreshness, type TransportState,
} from "./connectionRuntime";
import {
  LIVE_SNAPSHOT_TEXT, LIVE_VIEW_FAILED_TEXT, connectionOutcome, fallbackFailureKind, fallbackReasonOf, liveSourceText,
  type DaemonFallbackReason, type SourcedSnapshot,
} from "./daemonApi";
import { DEMO_SNAPSHOT } from "./demo";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { ConnectionBadge, NOT_LIVE_SNAPSHOT_TEXT, NOT_LIVE_SOURCE_LABEL, Overview, SourceBadge } from "./App";

const CFG: ConnectionConfig = { baseDelayMs: 1_000, maxDelayMs: 30_000, staleThresholdMs: 60_000, futureSkewMs: 5_000 };
const T0 = 1_800_000_000_000;

/** A runtime on a hand-driven clock and a fixed random value. */
function rig(random = 0.5) {
  let now = T0;
  const rt = createConnectionRuntime({ config: CFG, now: () => now, random: () => random });
  return { rt, advance: (ms: number) => { now += ms; }, now: () => now };
}

describe("jittered capped exponential backoff", () => {
  it("doubles the cap per attempt and stops at maxDelayMs", () => {
    expect([0, 1, 2, 3, 4, 5, 6].map((a) => backoffCapMs(a, CFG))).toEqual([1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]);
    expect(backoffCapMs(10_000, CFG)).toBe(30_000);
    expect(Number.isFinite(backoffCapMs(Number.MAX_SAFE_INTEGER, CFG))).toBe(true);
  });

  it("treats negative, fractional and non-finite attempts safely", () => {
    expect(backoffCapMs(-3, CFG)).toBe(1_000);
    expect(backoffCapMs(2.9, CFG)).toBe(4_000);
    expect(backoffCapMs(Number.NaN, CFG)).toBe(1_000);
  });

  it("keeps every delay within [cap/2, cap] for the whole random range", () => {
    for (let attempt = 0; attempt < 12; attempt += 1) {
      const cap = backoffCapMs(attempt, CFG);
      for (const r of [0, 0.001, 0.25, 0.5, 0.75, 0.999, 1]) {
        const d = backoffDelayMs(attempt, CFG, () => r);
        expect(d).toBeGreaterThanOrEqual(cap / 2);
        expect(d).toBeLessThanOrEqual(cap);
      }
    }
  });

  it("is deterministic for an injected random source and clamps out-of-range values", () => {
    expect(backoffDelayMs(2, CFG, () => 0)).toBe(2_000);
    expect(backoffDelayMs(2, CFG, () => 1)).toBe(4_000);
    expect(backoffDelayMs(2, CFG, () => 0.5)).toBe(3_000);
    expect(backoffDelayMs(2, CFG, () => -5)).toBe(2_000);
    expect(backoffDelayMs(2, CFG, () => 9)).toBe(4_000);
    expect(backoffDelayMs(2, CFG, () => Number.NaN)).toBe(2_000);
  });

  it("schedules growing, capped retries across consecutive transient failures", () => {
    const { rt, advance } = rig(1);
    const delays: number[] = [];
    for (let i = 0; i < 8; i += 1) {
      expect(rt.wake(i === 0 ? "manual" : "retry_timer")).toBe("reconnect");
      rt.fail("transient");
      const d = rt.retryDelayMs();
      expect(d).not.toBeNull();
      delays.push(d as number);
      advance(d as number);
    }
    expect(delays).toEqual([1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]);
    expect(rt.snapshot().attempt).toBe(8);
  });

  it("ships sane defaults", () => {
    expect(DEFAULT_CONNECTION_CONFIG.baseDelayMs).toBeGreaterThan(0);
    expect(DEFAULT_CONNECTION_CONFIG.maxDelayMs).toBeGreaterThanOrEqual(DEFAULT_CONNECTION_CONFIG.baseDelayMs);
    expect(Object.isFrozen(DEFAULT_CONNECTION_CONFIG)).toBe(true);
  });
});

describe("single owner and probe before reconnect", () => {
  it("starts reconnecting with nothing live, and the first manual wake is a reconnect", () => {
    const { rt } = rig();
    expect(rt.status().transport).toBe("reconnecting");
    expect(rt.status().live).toBe(false);
    expect(rt.wake("manual")).toBe("reconnect");
  });

  it("probes a connected link on every wake instead of reconnecting", () => {
    const { rt } = rig();
    rt.wake("manual");
    rt.deliver(T0);
    for (const trigger of ["manual", "focus", "online", "unanswered"] as const) {
      expect(rt.wake(trigger)).toBe("probe");
      rt.deliver(T0);
    }
    expect(rt.wake("retry_timer")).toBe("wait");
  });

  it("short-circuits: a passed probe keeps the link connected with no retry and no reconnecting flash", () => {
    const { rt } = rig();
    rt.wake("manual");
    rt.deliver(T0);
    expect(rt.wake("focus")).toBe("probe");
    expect(rt.snapshot().transport).toBe("connected");
    rt.deliver(T0);
    expect(rt.snapshot()).toMatchObject({ transport: "connected", attempt: 0, nextRetryAtMs: null, inFlight: null });
  });

  it("only a failed probe moves to reconnecting and schedules one retry", () => {
    const { rt } = rig(0);
    rt.wake("manual");
    rt.deliver(T0);
    expect(rt.wake("online")).toBe("probe");
    rt.fail("transient");
    expect(rt.snapshot().transport).toBe("reconnecting");
    expect(rt.retryDelayMs()).toBe(500);
  });

  it("keeps a single attempt in flight: every wake waits until the outcome arrives", () => {
    const { rt } = rig();
    expect(rt.wake("manual")).toBe("reconnect");
    for (const trigger of ["manual", "focus", "online", "retry_timer", "unanswered"] as const) {
      expect(rt.wake(trigger)).toBe("wait");
    }
    rt.cancel();
    expect(rt.wake("manual")).toBe("reconnect");
  });

  it("does not let focus/online thrash a pending retry, but a manual Refresh goes now", () => {
    const { rt, advance } = rig();
    rt.wake("manual");
    rt.fail("transient");
    expect(rt.wake("focus")).toBe("wait");
    expect(rt.wake("online")).toBe("wait");
    expect(rt.wake("unanswered")).toBe("wait");
    expect(rt.wake("retry_timer")).toBe("wait");
    advance(rt.retryDelayMs() as number);
    expect(rt.wake("retry_timer")).toBe("reconnect");
    rt.fail("transient");
    expect(rt.wake("manual")).toBe("reconnect");
    expect(rt.snapshot().nextRetryAtMs).toBeNull();
  });

  it("blocked failures go offline and wait for an explicit wakeup (no timer)", () => {
    const { rt } = rig();
    rt.wake("manual");
    rt.fail("blocked");
    expect(rt.snapshot()).toMatchObject({ transport: "offline", nextRetryAtMs: null, failure: "blocked" });
    expect(rt.retryDelayMs()).toBeNull();
    expect(rt.wake("retry_timer")).toBe("wait");
    expect(rt.wake("unanswered")).toBe("wait");
    expect(rt.wake("focus")).toBe("reconnect");
  });
});

describe("connected is not fresh: cached data never reports live", () => {
  const cases: [TransportState, boolean, number | null, number, DataFreshness][] = [
    ["connected", true, T0, T0, "fresh"],
    ["connected", true, T0 - 60_000, T0, "fresh"],
    ["connected", true, T0 - 60_001, T0, "stale"],
    ["connected", false, T0, T0, "cached"],
    ["reconnecting", true, T0, T0, "cached"],
    ["offline", true, T0, T0, "cached"],
    ["connected", true, null, T0, "unknown"],
    ["connected", true, Number.NaN, T0, "unknown"],
    ["connected", true, T0 + 5_001, T0, "unknown"],
    ["connected", true, T0 + 5_000, T0, "fresh"],
  ];
  it.each(cases)("%s fromLive=%s asOf=%s -> %s", (transport, fromLive, asOf, now, expected) => {
    const f = classifyFreshness({ transport, fromLive, dataAsOfMs: asOf, nowMs: now, config: CFG });
    expect(f).toBe(expected);
    expect(isLiveDisplay(transport, f)).toBe(expected === "fresh");
  });

  it("a live delivery goes stale as the clock moves while still connected", () => {
    const { rt, advance } = rig();
    rt.wake("manual");
    rt.deliver(T0);
    expect(rt.status()).toMatchObject({ transport: "connected", freshness: "fresh", live: true });
    advance(CFG.staleThresholdMs + 1);
    expect(rt.status()).toMatchObject({ transport: "connected", freshness: "stale", live: false });
  });

  it("data kept after a failure is cached, not live, even though it was live before", () => {
    const { rt } = rig();
    rt.wake("manual");
    rt.deliver(T0);
    rt.wake("focus");
    rt.fail("transient");
    const s = rt.status();
    expect(s).toMatchObject({ transport: "reconnecting", freshness: "cached", live: false });
    expect(rt.snapshot().dataAsOfMs).toBe(T0);
    expect(connectionStatusText(s)).toContain("not live");
  });

  it("status text names the retry and the offline wait without raw details", () => {
    const { rt } = rig(1);
    rt.wake("manual");
    rt.fail("transient");
    expect(connectionStatusText(rt.status())).toBe("Reconnecting; cached data is not live. Retrying in 1 s.");
    rt.wake("manual");
    rt.fail("blocked");
    expect(connectionStatusText(rt.status())).toBe("Disconnected; cached data is not live. Waiting for Refresh.");
    rt.wake("manual");
    rt.deliver(T0);
    expect(connectionStatusText(rt.status())).toBe("Connected to the local daemon; data is fresh.");
  });

  it("connectionStatus is computed from a snapshot at any time", () => {
    const { rt } = rig();
    rt.wake("manual");
    rt.deliver(T0);
    const snap = rt.snapshot();
    expect(connectionStatus(snap, T0, CFG).live).toBe(true);
    expect(connectionStatus(snap, T0 + 61_000, CFG).live).toBe(false);
  });
});

describe("reset on fresh delivery", () => {
  it("a fresh delivery resets the backoff to the first step", () => {
    const { rt, advance } = rig(1);
    rt.wake("manual");
    rt.fail("transient");
    advance(1_000);
    rt.wake("retry_timer");
    rt.fail("transient");
    expect(rt.snapshot().attempt).toBe(2);
    advance(2_000);
    rt.wake("retry_timer");
    rt.deliver(T0 + 3_000);
    expect(rt.snapshot()).toMatchObject({ attempt: 0, transport: "connected", failure: null, nextRetryAtMs: null });
    rt.wake("focus");
    rt.fail("transient");
    expect(rt.retryDelayMs()).toBe(1_000);
  });

  it("a stale delivery connects but does not reset the backoff", () => {
    const { rt } = rig(1);
    rt.wake("manual");
    rt.fail("transient");
    rt.wake("manual");
    rt.fail("transient");
    rt.wake("manual");
    rt.deliver(T0 - CFG.staleThresholdMs - 1);
    expect(rt.snapshot()).toMatchObject({ transport: "connected", attempt: 2 });
    expect(rt.status().live).toBe(false);
    rt.wake("focus");
    rt.fail("transient");
    expect(rt.retryDelayMs()).toBe(4_000);
  });
});

describe("unknown age fails closed", () => {
  it("a live delivery without an age is connected but never live, and keeps the backoff", () => {
    const { rt } = rig();
    rt.wake("manual");
    rt.fail("transient");
    rt.wake("manual");
    rt.deliver(null);
    expect(rt.status()).toMatchObject({ transport: "connected", freshness: "unknown", live: false });
    expect(rt.snapshot().attempt).toBe(1);
  });

  it("non-finite and far-future stamps are unknown", () => {
    const { rt } = rig();
    rt.wake("manual");
    rt.deliver(Number.POSITIVE_INFINITY);
    expect(rt.snapshot().dataAsOfMs).toBeNull();
    expect(rt.status().freshness).toBe("unknown");
    rt.wake("focus");
    rt.deliver(T0 + 60_000);
    expect(rt.status().freshness).toBe("unknown");
  });
});

describe("daemonApi connection outcome", () => {
  const live = (age: number | null): PromiseSettledResult<SourcedSnapshot> => ({
    status: "fulfilled",
    value: { snapshot: { ...DEMO_SNAPSHOT, demo: false, snapshot_age_s: age }, source: { kind: "live", reason: null } },
  });
  const fallback = (reason: DaemonFallbackReason): PromiseSettledResult<SourcedSnapshot> => ({
    status: "fulfilled",
    value: { snapshot: DEMO_SNAPSHOT, source: { kind: "snapshot", reason: liveSourceText({ source: "snapshot", fallback_reason: reason }) } },
  });

  it("live data carries its stamp from snapshot_age_s; a missing or negative age stays unknown", () => {
    expect(connectionOutcome(live(30), T0)).toEqual({ ok: true, dataAsOfMs: T0 - 30_000 });
    expect(connectionOutcome(live(null), T0)).toEqual({ ok: true, dataAsOfMs: null });
    expect(connectionOutcome(live(-1), T0)).toEqual({ ok: true, dataAsOfMs: null });
  });

  it("auth and config fallbacks are blocked; others are transient", () => {
    const blocked: DaemonFallbackReason[] = ["http_disabled", "invalid_endpoint", "unauthorized", "schema_mismatch"];
    const transient: DaemonFallbackReason[] = ["absent", "unreachable", "http_error", "response_too_large", "malformed_response"];
    for (const r of blocked) {
      expect(fallbackFailureKind(r)).toBe("blocked");
      expect(connectionOutcome(fallback(r), T0)).toEqual({ ok: false, kind: "blocked" });
    }
    for (const r of transient) {
      expect(fallbackFailureKind(r)).toBe("transient");
      expect(connectionOutcome(fallback(r), T0)).toEqual({ ok: false, kind: "transient" });
    }
    expect(fallbackFailureKind(null)).toBe("transient");
  });

  it("maps a fallback text back to its reason, and unknown text to null", () => {
    expect(fallbackReasonOf({ kind: "snapshot", reason: liveSourceText({ source: "snapshot", fallback_reason: "unauthorized" }) }))
      .toBe("unauthorized");
    expect(fallbackReasonOf({ kind: "snapshot", reason: LIVE_VIEW_FAILED_TEXT })).toBeNull();
    expect(fallbackReasonOf({ kind: "live", reason: null })).toBeNull();
  });

  it("a failed live-view command is transient, and offline/demo are not tracked", () => {
    const failedView: PromiseSettledResult<SourcedSnapshot> = {
      status: "fulfilled", value: { snapshot: DEMO_SNAPSHOT, source: { kind: "snapshot", reason: LIVE_VIEW_FAILED_TEXT } },
    };
    expect(connectionOutcome(failedView, T0)).toEqual({ ok: false, kind: "transient" });
    expect(connectionOutcome({ status: "rejected", reason: { code: "internal", message: "x" } }, T0))
      .toEqual({ ok: false, kind: "transient" });
    expect(connectionOutcome({ status: "rejected", reason: OFFLINE }, T0)).toBeNull();
    expect(connectionOutcome({
      status: "fulfilled", value: { snapshot: DEMO_SNAPSHOT, source: { kind: "demo", reason: null } },
    }, T0)).toBeNull();
  });
});

describe("badges never show cached or stale data as live", () => {
  const liveSource = { kind: "live" as const, reason: null };
  const status = (transport: TransportState, freshness: DataFreshness) => ({
    transport, freshness, live: isLiveDisplay(transport, freshness), retryInMs: null,
  });

  it("keeps the Live API label only for connected + fresh", () => {
    const html = renderToStaticMarkup(createElement(SourceBadge, { source: liveSource, connection: status("connected", "fresh") }));
    expect(html).toContain("Live API");
  });

  it.each([
    ["connected", "stale"], ["connected", "unknown"], ["reconnecting", "cached"], ["offline", "cached"],
  ] as [TransportState, DataFreshness][])("%s/%s downgrades a live source to Not live", (t, f) => {
    const html = renderToStaticMarkup(createElement(SourceBadge, { source: liveSource, connection: status(t, f) }));
    expect(html).toContain(NOT_LIVE_SOURCE_LABEL);
    expect(html).not.toContain("Live API");
    expect(html).toContain("source-snapshot");
  });

  it("without a connection status the Step 10 badge is unchanged", () => {
    expect(renderToStaticMarkup(createElement(SourceBadge, { source: liveSource }))).toContain("Live API");
  });

  it("shows transport and freshness side by side", () => {
    expect(renderToStaticMarkup(createElement(ConnectionBadge, { status: status("connected", "stale") })))
      .toContain("Connected · Stale data");
    expect(renderToStaticMarkup(createElement(ConnectionBadge, { status: status("connected", "fresh") })))
      .toContain(">Connected<");
    expect(renderToStaticMarkup(createElement(ConnectionBadge, { status: null }))).toBe("");
  });
});

describe("Overview subtitle never claims live daemon data when the connection is not live", () => {
  const liveSource = { kind: "live" as const, reason: null };
  const status = (transport: TransportState, freshness: DataFreshness) => ({
    transport, freshness, live: isLiveDisplay(transport, freshness), retryInMs: null,
  });
  const render = (ageS: number | null, connection: ReturnType<typeof status>) =>
    renderToStaticMarkup(createElement(Overview, {
      snap: { data: { ...DEMO_SNAPSHOT, snapshot_text: LIVE_SNAPSHOT_TEXT, snapshot_age_s: ageS }, offline: null, error: null, errorCode: null },
      providers: null, now: T0, busy: false, onRefresh: () => undefined, source: liveSource, connection,
    }));

  it("unknown data age: no Live daemon data", () => {
    const conn = status("connected", "unknown");
    expect(conn.live).toBe(false);
    const html = render(null, conn);
    expect(html).not.toContain(LIVE_SNAPSHOT_TEXT);
    expect(html).toContain(`${NOT_LIVE_SNAPSHOT_TEXT} · Data age unknown`);
  });

  it.each([null, 90])("reconnecting with cached data (age %s): no Live daemon data", (ageS) => {
    const conn = status("reconnecting", "cached");
    expect(conn.live).toBe(false);
    const html = render(ageS, conn);
    expect(html).not.toContain(LIVE_SNAPSHOT_TEXT);
    expect(html).toContain(NOT_LIVE_SNAPSHOT_TEXT);
  });

  it.each([null, 5])("connected + fresh (age %s) keeps Live daemon data", (ageS) => {
    const conn = status("connected", "fresh");
    expect(conn.live).toBe(true);
    expect(render(ageS, conn)).toContain(LIVE_SNAPSHOT_TEXT);
  });
});
