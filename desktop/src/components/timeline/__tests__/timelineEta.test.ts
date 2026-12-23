import { describe, expect, it } from "vitest";
import { clampBarRange } from "../AgentWorkSwimlanes";
import {
  ETA_UNKNOWN_LABEL,
  assignSwimlaneRows,
  buildAxisTicks,
  buildResetMarkers,
  estimateActiveEta,
  estimateQueuedEta,
  formatDurationMs,
  nowPctForWindow,
  resolveTickCollisions,
  spanToBar,
  summarizeDurations,
  timeToPct,
} from "../timelineEta";

const MIN = 60_000;
const NOW = 1_800_000_000_000;
const HIST = [4, 5, 6, 7, 8].map((m) => m * MIN); // median 6m, q1 5m, q3 7m

describe("estimateActiveEta", () => {
  it("uses the median/quartiles of completed runs and subtracts elapsed time", () => {
    const eta = estimateActiveEta({
      completedDurationsMs: HIST,
      nowMs: NOW,
      startedAtMs: NOW - 1 * MIN,
    });
    expect(eta.kind).toBe("remaining");
    if (eta.kind !== "remaining") return;
    expect(eta.medianMs).toBe(6 * MIN);
    expect(eta.lowMs).toBe(4 * MIN);
    expect(eta.highMs).toBe(6 * MIN);
    expect(eta.label).toBe("~4–6m left");
  });

  it("never goes negative and reports overrun instead of stalling at 0m", () => {
    const eta = estimateActiveEta({
      completedDurationsMs: HIST,
      nowMs: NOW,
      startedAtMs: NOW - 8 * MIN,
    });
    expect(eta.kind).toBe("over");
    expect(eta.label).toBe("Over estimate (+2m)");
    expect(eta.label).not.toMatch(/0m|NaN|-/);
  });

  it("clamps remaining low bound at 0 when past q1 but before the median", () => {
    const eta = estimateActiveEta({
      completedDurationsMs: HIST,
      nowMs: NOW,
      startedAtMs: NOW - 5.5 * MIN,
    });
    expect(eta.kind).toBe("remaining");
    if (eta.kind !== "remaining") return;
    expect(eta.lowMs).toBe(0);
    expect(eta.highMs).toBeGreaterThan(0);
  });

  it("uses a +/-25% spread with fewer than 4 samples", () => {
    const stats = summarizeDurations([8 * MIN]);
    expect(stats).toMatchObject({ median: 8 * MIN, low: 6 * MIN, high: 10 * MIN, n: 1 });
  });

  it("ignores invalid samples", () => {
    expect(summarizeDurations([NaN, -5, 0, Infinity])).toBeNull();
    expect(summarizeDurations([NaN, 6 * MIN])?.n).toBe(1);
  });

  it.each([
    ["no samples", { completedDurationsMs: [], startedAtMs: NOW - MIN }, "no-samples"],
    ["all-invalid samples", { completedDurationsMs: [NaN, -1], startedAtMs: NOW - MIN }, "no-samples"],
    ["missing start", { completedDurationsMs: HIST, startedAtMs: null }, "bad-start"],
    ["NaN start", { completedDurationsMs: HIST, startedAtMs: NaN }, "bad-start"],
    ["future start", { completedDurationsMs: HIST, startedAtMs: NOW + MIN }, "future-start"],
    ["stale telemetry", { completedDurationsMs: HIST, startedAtMs: NOW - MIN, telemetryAgeS: 900 }, "stale"],
    ["NaN telemetry age", { completedDurationsMs: HIST, startedAtMs: NOW - MIN, telemetryAgeS: NaN }, "bad-telemetry-age"],
    ["negative telemetry age", { completedDurationsMs: HIST, startedAtMs: NOW - MIN, telemetryAgeS: -4 }, "bad-telemetry-age"],
    ["NaN stale threshold", { completedDurationsMs: HIST, startedAtMs: NOW - MIN, telemetryAgeS: 1, staleAfterS: NaN }, "bad-stale-threshold"],
    ["infinite stale threshold", { completedDurationsMs: HIST, startedAtMs: NOW - MIN, staleAfterS: Infinity }, "bad-stale-threshold"],
    ["negative stale threshold", { completedDurationsMs: HIST, startedAtMs: NOW - MIN, staleAfterS: -1 }, "bad-stale-threshold"],
  ])("fails closed for %s", (_name, partial, reason) => {
    const eta = estimateActiveEta({ nowMs: NOW, ...partial });
    expect(eta).toEqual({ kind: "unknown", reason, label: ETA_UNKNOWN_LABEL });
  });

  it("fails closed when now is non-finite", () => {
    const eta = estimateActiveEta({ completedDurationsMs: HIST, nowMs: NaN, startedAtMs: 0 });
    expect(eta.label).toBe(ETA_UNKNOWN_LABEL);
  });

  it("accepts fresh telemetry", () => {
    const eta = estimateActiveEta({
      completedDurationsMs: HIST,
      nowMs: NOW,
      startedAtMs: NOW - MIN,
      telemetryAgeS: 10,
    });
    expect(eta.kind).toBe("remaining");
  });
});

describe("estimateQueuedEta", () => {
  it("adds work-ahead to the median run range", () => {
    const eta = estimateQueuedEta({
      completedDurationsMs: HIST,
      nowMs: NOW,
      aheadLowMs: 2 * MIN,
      aheadHighMs: 3 * MIN,
    });
    expect(eta.kind).toBe("queued");
    expect(eta.label).toBe("~7–10m until done");
  });

  it.each([
    { aheadHighMs: NaN },
    { aheadHighMs: -1 },
    { aheadLowMs: Infinity },
    { aheadLowMs: -1 },
  ])("fails closed for invalid work ahead %j", (ahead) => {
    expect(estimateQueuedEta({ completedDurationsMs: HIST, nowMs: NOW, ...ahead })).toEqual({
      kind: "unknown", reason: "bad-work-ahead", label: ETA_UNKNOWN_LABEL,
    });
  });

  it("is unknown without samples or with stale telemetry", () => {
    expect(estimateQueuedEta({ completedDurationsMs: [], nowMs: NOW }).label).toBe(ETA_UNKNOWN_LABEL);
    expect(
      estimateQueuedEta({ completedDurationsMs: HIST, nowMs: NOW, telemetryAgeS: 9999 }).label,
    ).toBe(ETA_UNKNOWN_LABEL);
  });
});

describe("formatDurationMs", () => {
  it("never renders 0m, negatives or NaN", () => {
    expect(formatDurationMs(0)).toBe("<1m");
    // BL-0088: a positive sub-minute duration must not be rounded to a whole minute.
    expect(formatDurationMs(1)).toBe("<1m");
    expect(formatDurationMs(59_999)).toBe("<1m");
    expect(formatDurationMs(MIN)).toBe("1m");
    expect(formatDurationMs(-5)).toBe("<1m");
    expect(formatDurationMs(NaN)).toBe("<1m");
    expect(formatDurationMs(65 * MIN)).toBe("1h 05m");
    expect(formatDurationMs(120 * MIN)).toBe("2h");
  });
});

describe("timeline geometry / reset-window alignment", () => {
  const win = { nowMs: NOW, pastMs: 2 * 60 * MIN, futureMs: 4 * 60 * MIN };

  it("places NOW at 33.33% and bars/resets on the same scale", () => {
    expect(nowPctForWindow(win)).toBeCloseTo(33.333, 2);
    expect(timeToPct(win, NOW + 60 * MIN)).toBeCloseTo(50, 5);
    const markers = buildResetMarkers(win, [{ id: "r5", label: "5h Reset", resetsAt: NOW + 150 * MIN }]);
    expect(markers).toHaveLength(1);
    expect(markers[0].positionPct).toBeCloseTo(((2 * 60 + 150) / 360) * 100, 5);
    expect(markers[0].shortTag).toBe("5h Reset · 2h 30m");
    // a bar ending exactly at the reset ends at the marker position
    const bar = spanToBar(win, NOW, NOW + 150 * MIN)!;
    expect(bar.startPct + bar.widthPct).toBeCloseTo(markers[0].positionPct, 5);
  });

  it("omits past, invalid and beyond-window resets (accepts ISO strings)", () => {
    const markers = buildResetMarkers(win, [
      { id: "past", label: "p", resetsAt: NOW - MIN },
      { id: "nan", label: "n", resetsAt: NaN },
      { id: "bad", label: "b", resetsAt: "not-a-date" },
      { id: "null", label: "z", resetsAt: null },
      { id: "far", label: "f", resetsAt: NOW + 7 * 24 * 60 * MIN },
      { id: "iso", label: "i", resetsAt: new Date(NOW + 60 * MIN).toISOString() },
    ]);
    expect(markers.map((m) => m.id)).toEqual(["iso"]);
  });

  it("clips bars to the visible window instead of shifting them", () => {
    const bar = spanToBar(win, NOW - 3 * 60 * MIN, NOW - 60 * MIN)!;
    expect(bar.startPct).toBe(0);
    expect(bar.widthPct).toBeCloseTo(((60 * MIN) / (360 * MIN)) * 100, 5);
    expect(spanToBar(win, NOW - 5 * 60 * MIN, NOW - 4 * 60 * MIN)).toBeNull();
    expect(clampBarRange(-10, 30)).toEqual({ left: 0, width: 20 });
    expect(clampBarRange(90, 30)).toEqual({ left: 90, width: 10 });
  });

  it("drops axis labels that collide with reset labels and keeps NOW", () => {
    const ticks = buildAxisTicks(win);
    const markers = buildResetMarkers(win, [{ id: "r", label: "5h", resetsAt: NOW + 110 * MIN }]);
    const resolved = resolveTickCollisions(ticks, markers);
    expect(resolved.some((t) => t.kind === "now")).toBe(true);
    expect(resolved.find((t) => t.label === "+1h")).toBeDefined();
    expect(resolved.find((t) => t.label === "+2h")).toBeUndefined();
    expect(resolved.find((t) => t.label === "+4h")).toBeDefined();
  });

  it("stacks overlapping bars into separate sub-rows", () => {
    const { rows, rowCount } = assignSwimlaneRows([
      { id: "a", label: "a", status: "active", startPct: 10, widthPct: 30 },
      { id: "b", label: "b", status: "queued", startPct: 20, widthPct: 30 },
      { id: "c", label: "c", status: "queued", startPct: 60, widthPct: 10 },
    ]);
    expect(rowCount).toBe(2);
    expect(rows.get("a")).not.toBe(rows.get("b"));
    expect(rows.get("c")).toBe(rows.get("a"));
  });
});
