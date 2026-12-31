import "./timeline.css";
import type { DashboardSnapshot } from "../../types";
import { PrioritizationMvpBoard } from "./PrioritizationMvpBoard";
import { AgentWorkSwimlanes } from "./AgentWorkSwimlanes";
import { MaximizeUsageControl, deriveTelemetryUnknownFromProviders } from "./MaximizeUsageControl";
import { buildResetMarkers, estimateActiveEta, estimateQueuedEta } from "./timelineEta";
import { SWIMLANE_FUTURE_MS, SWIMLANE_PAST_MS } from "../../timeline/swimlanes";
import type {
  PrioritizationItem,
  ProviderQuotaPill,
  SwimlaneLane,
  SwimlaneResetMarker,
  TimelinePanelProps,
} from "./types";

export const DEFAULT_PRIORITIZATION_ITEMS: PrioritizationItem[] = [
  {
    id: "prio-auth",
    title: "Auth & Secret Guard",
    category: "Auth/Safety",
    coreEssential: true,
    viabilityWeight: 24,
    effort: 22,
    impact: 92,
    cost: 7,
    summary: "OS keychain encryption, bearer token redaction, and pre-push safety gate.",
  },
  {
    id: "prio-reliability",
    title: "Zero-Crash Failover",
    category: "Reliability",
    coreEssential: true,
    viabilityWeight: 24,
    effort: 36,
    impact: 94,
    cost: 9,
    summary: "Quota-aware retries, Unknown != 0% telemetry guard, and clean stream recovery.",
  },
  {
    id: "prio-onboarding",
    title: "Guided Onboarding Flow",
    category: "Onboarding",
    coreEssential: true,
    viabilityWeight: 20,
    effort: 26,
    impact: 82,
    cost: 6,
    summary: "Guided experience picker with instant starter presets.",
  },
  {
    id: "prio-core-ux",
    title: "Core Console & Quotas UX",
    category: "Core UX",
    coreEssential: true,
    viabilityWeight: 20,
    effort: 58,
    impact: 88,
    cost: 10,
    summary: "Live provider meters, pacing controls, and agent swimlane visibility.",
  },
  {
    id: "prio-local-spillover",
    title: "Local Model Spillover",
    category: "Routing",
    coreEssential: false,
    viabilityWeight: 6,
    effort: 42,
    impact: 70,
    cost: 6,
    summary: "Automatic overflow routing to local GPU compute when cloud 5h window nears cap.",
  },
  {
    id: "prio-custom-themes",
    title: "Custom Theme Presets",
    category: "Polish",
    coreEssential: false,
    viabilityWeight: 6,
    effort: 76,
    impact: 44,
    cost: 9,
    summary: "Additional user-configurable color palettes and exportable theme packs.",
  },
];

/** Sample lanes for callers that explicitly opt into a preview. */
export const DEFAULT_SWIMLANE_LANES: SwimlaneLane[] = [
  {
    id: "lane-primary",
    name: "Primary Cloud",
    subtitle: "5h rolling window",
    ledTone: "ok",
    tasks: [
      { id: "t-p-1", label: "Auth Gate", status: "done", startPct: 4, widthPct: 24 },
      {
        id: "t-p-2",
        label: "API Route Refactor",
        status: "active",
        startPct: 29,
        widthPct: 22,
        progressPct: 68,
      },
      {
        id: "t-p-3",
        label: "Release Notes (post-reset)",
        status: "queued",
        startPct: 72,
        widthPct: 20,
      },
    ],
  },
  {
    id: "lane-secondary",
    name: "Secondary Cloud",
    subtitle: "7d rolling window",
    ledTone: "accent",
    tasks: [
      { id: "t-s-1", label: "Schema Migration", status: "done", startPct: 6, widthPct: 21 },
      {
        id: "t-s-2",
        label: "Unit Test Matrix",
        status: "active",
        startPct: 30,
        widthPct: 24,
        progressPct: 54,
      },
      { id: "t-s-3", label: "CLI Smoke Check", status: "queued", startPct: 58, widthPct: 22 },
    ],
  },
  {
    id: "lane-gate",
    name: "CORE Gate",
    subtitle: "Verify Harness",
    ledTone: "ok",
    tasks: [
      { id: "t-g-1", label: "Build PASS", status: "done", startPct: 10, widthPct: 18 },
      { id: "t-g-2", label: "Regression Suite", status: "active", startPct: 31, widthPct: 19 },
      { id: "t-g-3", label: "Release Sign-off", status: "queued", startPct: 57, widthPct: 18 },
    ],
  },
];

const MINUTE_MS = 60_000;
const DEMO_DURATIONS_MS = [4, 5, 6, 7, 8].map((minutes) => minutes * MINUTE_MS);

function demoSwimlanes(asOfMs: number): SwimlaneLane[] {
  return DEFAULT_SWIMLANE_LANES.map((lane, index) => {
    const completedDurationsMs = index === 2 ? [] : DEMO_DURATIONS_MS;
    return {
      ...lane,
      tasks: lane.tasks.map((task) => {
        if (task.status === "done") return task;
        const etaInput = task.status === "active"
          ? { completedDurationsMs, startedAtMs: asOfMs - (index === 0 ? 1 : 8) * MINUTE_MS }
          : { completedDurationsMs, aheadLowMs: 2 * MINUTE_MS, aheadHighMs: 3 * MINUTE_MS };
        return { ...task, etaInput };
      }),
    };
  });
}

export interface SnapshotQuotaDerivation {
  providers: ProviderQuotaPill[];
  telemetryUnknown: boolean;
}

function isSnapshotUnhealthy(snapshot: DashboardSnapshot): boolean {
  return (
    snapshot.demo ||
    snapshot.health === "unknown" ||
    snapshot.health === "stale" ||
    snapshot.watcher !== "running"
  );
}

/** Five-hour quota resets from a healthy live snapshot; anything unverified places no marker. */
export function buildQuotaResetMarkers(
  snapshot: DashboardSnapshot | null | undefined,
  nowMs: number,
): SwimlaneResetMarker[] {
  if (!snapshot || isSnapshotUnhealthy(snapshot)) return [];
  return buildResetMarkers(
    { nowMs, pastMs: SWIMLANE_PAST_MS, futureMs: SWIMLANE_FUTURE_MS },
    snapshot.meters.flatMap((m) =>
      m.live && m.five_hour !== null && m.resets_at !== null
        ? [{ id: `reset-5h-${m.source || m.name}`, label: `${m.name} 5h reset`, shortTag: `${m.name} 5h`, resetsAt: m.resets_at }]
        : [],
    ),
  );
}

/** Derive provider quota pills & fail-closed unknown status from a live DashboardSnapshot. */
export function buildQuotaPillsFromSnapshot(
  snapshot: DashboardSnapshot | null | undefined,
): SnapshotQuotaDerivation {
  if (!snapshot) {
    return { providers: [], telemetryUnknown: true };
  }

  const providers: ProviderQuotaPill[] = snapshot.meters.map((m) => {
    const live = !isSnapshotUnhealthy(snapshot) && m.live;
    const usedPct = live ? (m.five_hour ?? m.week ?? null) : null;
    const windowLabel = m.five_hour !== null ? "5h" : m.week !== null ? "7d" : undefined;
    return {
      id: m.source || m.name.toLowerCase(),
      name: m.name,
      windowLabel,
      usedPct,
      metered: true,
      live,
    };
  });

  return {
    providers,
    telemetryUnknown: isSnapshotUnhealthy(snapshot) || deriveTelemetryUnknownFromProviders(providers),
  };
}

export function TimelinePanel({
  prioritization,
  swimlanes,
  maximizeUsage,
  snapshot,
  nowMs = Date.now(),
  className,
}: TimelinePanelProps) {
  const derivedFromSnapshot =
    maximizeUsage?.providers === undefined ? buildQuotaPillsFromSnapshot(snapshot) : null;

  const prioItems = prioritization?.items ?? DEFAULT_PRIORITIZATION_ITEMS;
  const { items: _ignoredItems, ...prioRest } = prioritization ?? {};

  const { lanes, ...swimlaneRest } = swimlanes ?? {};
  const demoLanes = lanes === undefined && snapshot?.demo === true;
  const sourceLanes = lanes ?? (demoLanes ? demoSwimlanes(Date.parse(snapshot?.now ?? "")) : []);
  const laneData = sourceLanes.map((lane) => ({
    ...lane,
    tasks: lane.tasks.map((task) => {
      if (task.status === "done" || (task.etaLabel && !task.etaInput)) return task;
      const input = { completedDurationsMs: [], ...task.etaInput, nowMs };
      const eta = task.status === "active" ? estimateActiveEta(input) : estimateQueuedEta(input);
      return { ...task, etaLabel: eta.label };
    }),
  }));

  const resolvedProviders = maximizeUsage?.providers ?? derivedFromSnapshot?.providers;
  const resolvedUnknown =
    maximizeUsage?.telemetryUnknown || derivedFromSnapshot?.telemetryUnknown;

  return (
    <div
      className={className ? `fw-timeline ${className}` : "fw-timeline"}
      data-testid="timeline-panel"
    >
      <PrioritizationMvpBoard items={prioItems} {...prioRest} />
      <AgentWorkSwimlanes
        lanes={laneData}
        resetMarkers={demoLanes ? undefined : buildQuotaResetMarkers(snapshot, nowMs)}
        subtitle={demoLanes ? "Demo task history and estimates." : undefined}
        {...swimlaneRest}
      />
      <MaximizeUsageControl
        key={snapshot?.demo || maximizeUsage?.demo ? "demo" : "daemon"}
        {...maximizeUsage}
        demo={snapshot?.demo === true || maximizeUsage?.demo}
        providers={resolvedProviders}
        telemetryUnknown={resolvedUnknown}
      />
    </div>
  );
}
