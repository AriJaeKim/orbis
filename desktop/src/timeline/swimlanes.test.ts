import { describe, expect, it } from "vitest";
import type { DaemonDelegateRun } from "../daemonApi";
import { buildDelegateSwimlanes, delegateTask, MIN_TASK_WIDTH_PCT, SWIMLANE_PAST_MS, trackPct, UNKNOWN_ETA_LABEL } from "./swimlanes";

const NOW = Date.parse("2026-12-15T12:00:00Z");
const MINUTE = 60_000;
const iso = (offsetMin: number) => new Date(NOW + offsetMin * MINUTE).toISOString();

function run(overrides: Partial<DaemonDelegateRun>): DaemonDelegateRun {
  return {
    id: "d1", parent_thread_id: "t1", provider: "claude", model: "opus", state: "completed",
    started_at: iso(-60), completed_at: iso(-30), updated_at: iso(-30), ...overrides,
  };
}

describe("trackPct", () => {
  it("puts the track start, now and the track end at 0, 33.3 and 100", () => {
    expect(trackPct(NOW - SWIMLANE_PAST_MS, NOW)).toBe(0);
    expect(trackPct(NOW, NOW)).toBeCloseTo(33.33, 1);
    expect(trackPct(NOW + 4 * 60 * MINUTE, NOW)).toBe(100);
  });
});

describe("delegateTask", () => {
  it("places a finished run from its reported start and completion", () => {
    const task = delegateTask(run({}), NOW)!;
    expect(task.status).toBe("done");
    expect(task.startPct).toBeCloseTo(trackPct(NOW - 60 * MINUTE, NOW));
    expect(task.widthPct).toBeCloseTo((30 / 360) * 100);
    expect(task.etaLabel).toBeUndefined();
    expect(task.title).toBe("d1 · opus · completed");
  });

  it("runs an active bar up to now and claims no ETA", () => {
    const task = delegateTask(run({ state: "working", title: "Fix tests", completed_at: undefined }), NOW)!;
    expect(task.status).toBe("active");
    expect(task.startPct + task.widthPct).toBeCloseTo(trackPct(NOW, NOW));
    expect(task.etaLabel).toBe(UNKNOWN_ETA_LABEL);
    expect(task.label).toBe("Fix tests");
  });

  it.each(["blocked", "no_change", "continued"] as const)("ends a %s bar at completion", (state) => {
    const task = delegateTask(run({ state }), NOW)!;
    expect(task.status).toBe("done");
    expect(task.label).toBe("d1 (" + state.replace("_", " ") + ")");
    expect(task.widthPct).toBeCloseTo((30 / 360) * 100);
    expect(task.etaLabel).toBeUndefined();
    expect(buildDelegateSwimlanes([run({ state })], NOW)[0].ledTone).toBe(state === "blocked" ? "danger" : "idle");
  });

  it("marks failed and cancelled runs in the label", () => {
    expect(delegateTask(run({ state: "failed" }), NOW)!.label).toBe("d1 (failed)");
    expect(delegateTask(run({ state: "cancelled" }), NOW)!.label).toBe("d1 (cancelled)");
  });

  it("falls back to updated_at and gives a short run the minimum width", () => {
    const task = delegateTask(run({ started_at: undefined, completed_at: undefined, updated_at: iso(-10) }), NOW)!;
    expect(task.widthPct).toBe(MIN_TASK_WIDTH_PCT);
  });

  it("leaves out runs with unreadable times or entirely off the track", () => {
    expect(delegateTask(run({ started_at: "garbage", updated_at: "also bad" }), NOW)).toBeNull();
    expect(delegateTask(run({ started_at: iso(-600), completed_at: iso(-500), updated_at: iso(-500) }), NOW)).toBeNull();
    expect(delegateTask(run({ state: "unknown" as DaemonDelegateRun["state"] }), NOW)).toBeNull();
  });

  it("clamps a run that started before the track and keeps it inside 100%", () => {
    const early = delegateTask(run({ started_at: iso(-300), completed_at: iso(-60) }), NOW)!;
    expect(early.startPct).toBe(0);
    const late = delegateTask(run({ started_at: iso(239.9), completed_at: iso(240), updated_at: iso(240) }), NOW)!;
    expect(late.startPct + late.widthPct).toBeLessThanOrEqual(100);
  });
});

describe("buildDelegateSwimlanes", () => {
  it("groups runs into one lane per provider, sorted by name, with tone from visible runs", () => {
    const lanes = buildDelegateSwimlanes([
      run({ id: "c2", provider: "codex", state: "working", started_at: iso(-5) }),
      run({ id: "a1", provider: "claude", state: "failed" }),
      run({ id: "a0", provider: "claude", started_at: iso(-90), completed_at: iso(-80) }),
      run({ id: "old", provider: "gemini", state: "failed", started_at: iso(-900), completed_at: iso(-800), updated_at: iso(-800) }),
    ], NOW);
    expect(lanes.map((lane) => lane.id)).toEqual(["provider:claude", "provider:codex"]);
    const [claude, codex] = lanes;
    expect(claude.tasks.map((task) => task.id)).toEqual(["a0", "a1"]);
    expect(claude.ledTone).toBe("danger");
    expect(claude.subtitle).toBe("0 running · 2 finished");
    expect(codex.ledTone).toBe("ok");
    expect(codex.subtitle).toBe("1 running · 0 finished");
  });

  it("names a run with no provider instead of dropping it, and returns nothing for an invalid clock", () => {
    expect(buildDelegateSwimlanes([run({ provider: " " })], NOW)[0].name).toBe("unknown provider");
    expect(buildDelegateSwimlanes([run({})], Number.NaN)).toEqual([]);
    expect(buildDelegateSwimlanes([], NOW)).toEqual([]);
  });
});
