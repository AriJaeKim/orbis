import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { DEMO_SNAPSHOT } from "../../../demo";
import type { DashboardSnapshot } from "../../../types";
import { TimelinePanel, buildQuotaPillsFromSnapshot, buildQuotaResetMarkers } from "../TimelinePanel";
import type { AgentWorkSwimlanesProps } from "../types";

const LIVE_SNAPSHOT: DashboardSnapshot = { ...DEMO_SNAPSHOT, demo: false };
const NONLIVE_METER_SNAPSHOT: DashboardSnapshot = {
  ...LIVE_SNAPSHOT,
  meters: [{ ...LIVE_SNAPSHOT.meters[0], live: false }],
};

describe("buildQuotaPillsFromSnapshot", () => {
  it("extracts live provider quota pills from a healthy DashboardSnapshot", () => {
    const derived = buildQuotaPillsFromSnapshot(LIVE_SNAPSHOT);
    expect(derived.telemetryUnknown).toBe(false);
    expect(derived.providers.length).toBeGreaterThan(0);
    expect(derived.providers[0].name).toBe(LIVE_SNAPSHOT.meters[0].name);
    expect(derived.providers[0].usedPct).toBe(LIVE_SNAPSHOT.meters[0].five_hour);
  });

  it("fails closed to telemetryUnknown=true when snapshot is null, stale, or has null meters", () => {
    expect(buildQuotaPillsFromSnapshot(null).telemetryUnknown).toBe(true);

    const staleSnap: DashboardSnapshot = {
      ...LIVE_SNAPSHOT,
      health: "stale",
    };
    expect(buildQuotaPillsFromSnapshot(staleSnap).telemetryUnknown).toBe(true);

    const nullMeterSnap: DashboardSnapshot = {
      ...LIVE_SNAPSHOT,
      meters: [{ ...LIVE_SNAPSHOT.meters[0], five_hour: null, week: null }],
    };
    const derived = buildQuotaPillsFromSnapshot(nullMeterSnap);
    expect(derived.telemetryUnknown).toBe(true);
    expect(derived.providers[0].usedPct).toBeNull();
  });

  it.each([DEMO_SNAPSHOT, NONLIVE_METER_SNAPSHOT])(
    "marks demo or non-live meters unknown even when their readings contain percentages",
    (snapshot) => {
      const derived = buildQuotaPillsFromSnapshot(snapshot);
      expect(derived.providers[0].usedPct).toBeNull();
      expect(derived.providers[0].live).toBe(false);
      expect(derived.telemetryUnknown).toBe(true);
    },
  );
});

describe("five-hour reset markers", () => {
  const now = Date.UTC(2026, 11, 20, 12, 0, 0);
  const HOUR = 3_600_000;
  const meter = { ...LIVE_SNAPSHOT.meters[0], name: "Claude", source: "claude", live: true, five_hour: 40 };
  const snap = (patch: Partial<DashboardSnapshot["meters"][number]>, over: Partial<DashboardSnapshot> = {}): DashboardSnapshot => ({
    ...LIVE_SNAPSHOT,
    health: "running",
    watcher: "running",
    meters: [{ ...meter, resets_at: new Date(now + HOUR).toISOString(), ...patch }],
    ...over,
  });

  it("places a live reset on the -2h..+4h track and renders it on the Timeline", () => {
    const [marker] = buildQuotaResetMarkers(snap({}), now);
    expect(marker.id).toBe("reset-5h-claude");
    expect(marker.positionPct).toBeCloseTo(50);
    expect(marker.shortTag).toContain("Claude 5h");
    const html = renderToStaticMarkup(<TimelinePanel snapshot={snap({})} nowMs={now} swimlanes={{ lanes: [{ id: "a", name: "Agent", subtitle: "", ledTone: "ok", tasks: [] }] }} />);
    expect(html).toContain("Claude 5h reset in");
  });

  it("places nothing for unverified, past or out-of-window resets", () => {
    for (const bad of [
      snap({ live: false }),
      snap({ five_hour: null }),
      snap({ resets_at: null }),
      snap({ resets_at: new Date(now - HOUR).toISOString() }),
      snap({ resets_at: new Date(now + 5 * HOUR).toISOString() }),
      snap({}, { demo: true }),
      snap({}, { health: "stale" }),
    ]) {
      expect(buildQuotaResetMarkers(bad, now)).toEqual([]);
    }
  });
});

describe("TimelinePanel composition", () => {
  it("composes PrioritizationMvpBoard, AgentWorkSwimlanes, and MaximizeUsageControl cleanly", () => {
    const html = renderToStaticMarkup(
      <TimelinePanel
        snapshot={LIVE_SNAPSHOT}
        prioritization={{ nowMs: Date.UTC(2026, 11, 6, 12, 0, 0) }}
      />,
    );

    expect(html).toContain('data-testid="timeline-panel"');
    expect(html).toContain("Prioritization &amp; MVP Timeline");
    expect(html).toContain("Agent-First Work Swimlanes");
    expect(html).toContain("Quota &amp; Maximize Usage Details");
    expect(html).toContain("Reading local daemon");
  });

  it("renders remaining, overdue, queued, and unknown demo ETAs from the snapshot clock", () => {
    const nowMs = Date.parse(DEMO_SNAPSHOT.now ?? "");
    const html = renderToStaticMarkup(<TimelinePanel snapshot={DEMO_SNAPSHOT} nowMs={nowMs} />);
    expect(html).toContain("Demo task history and estimates.");
    expect(html).toContain("API Route Refactor · ~4–6m left");
    expect(html).toContain("Unit Test Matrix · Over estimate (+2m)");
    expect(html).toContain("CLI Smoke Check · ~7–10m until done");
    expect(html).toContain("Regression Suite · ETA unknown");
  });

  it("updates a supplied active task as the clock advances and leaves uncalibrated ETAs unknown", () => {
    const minute = 60_000;
    const startedAtMs = 1_800_000_000_000;
    const swimlanes: AgentWorkSwimlanesProps = {
      lanes: [{
        id: "worker",
        name: "Worker",
        subtitle: "Agent",
        tasks: [
          {
            id: "active", label: "Active", status: "active", startPct: 20, widthPct: 20,
            etaInput: { startedAtMs, completedDurationsMs: [4, 5, 6, 7, 8].map((m) => m * minute) },
          },
          { id: "pending", label: "Pending", status: "queued", startPct: 40, widthPct: 20 },
        ],
      }],
    };
    const renderAt = (elapsedMinutes: number) => renderToStaticMarkup(
      <TimelinePanel nowMs={startedAtMs + elapsedMinutes * minute} swimlanes={swimlanes} />,
    );
    expect(renderAt(1)).toContain("Active · ~4–6m left");
    const late = renderAt(8);
    expect(late).toContain("Active · Over estimate (+2m)");
    expect(late).toContain("Pending · ETA unknown");
  });

  it("propagates fail-closed HOLD state when snapshot is null", () => {
    const html = renderToStaticMarkup(<TimelinePanel snapshot={null} />);
    expect(html).toContain("Maximize Usage: HOLD");
    expect(html).toContain("UNKNOWN (≠ 0%)");
  });

  it("shows HOLD and an empty swimlane when no telemetry or lanes are supplied", () => {
    const html = renderToStaticMarkup(<TimelinePanel />);
    expect(html).toContain("Maximize Usage: HOLD");
    expect(html).toContain("UNKNOWN (≠ 0%)");
    expect(html).toContain('data-testid="swimlane-empty"');
    expect(html).not.toContain('data-swimlane-id=');
  });

  it.each([DEMO_SNAPSHOT, NONLIVE_METER_SNAPSHOT])(
    "shows HOLD for demo or non-live readings even with an explicit false unknown flag",
    (snapshot) => {
      const html = renderToStaticMarkup(
        <TimelinePanel snapshot={snapshot} maximizeUsage={{ telemetryUnknown: false }} />,
      );
      expect(html).toContain("Maximize Usage: HOLD");
      expect(html).toContain(`${snapshot.meters[0].name} Unknown`);
      expect(html).not.toContain(`${snapshot.meters[0].name} ${snapshot.meters[0].five_hour}%`);
    },
  );

  it("accepts explicit live provider readings without a snapshot", () => {
    const html = renderToStaticMarkup(
      <TimelinePanel maximizeUsage={{ providers: [{ id: "claude", name: "Claude", usedPct: 0, live: true }] }} />,
    );
    expect(html).toContain("Reading local daemon");
    expect(html).toContain("Claude 0%");
  });
});
