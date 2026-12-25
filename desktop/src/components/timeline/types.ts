import type { ReactNode } from "react";
import type { DashboardSnapshot } from "../../types";
import type { EtaInput } from "./timelineEta";

export interface PrioritizationItem {
  id: string;
  title: string;
  category: string;
  coreEssential: boolean;
  viabilityWeight: number;
  /** 0..100 horizontal position (Low -> High effort/time) */
  effort: number;
  /** 0..100 vertical position (Low -> High product impact) */
  impact: number;
  /** Effort cost in agent-days */
  cost: number;
  summary: string;
}

export interface PrioritizationPlan {
  days: number;
  agents: number;
  capacity: number;
  used: number;
  inMvp: PrioritizationItem[];
  deferred: PrioritizationItem[];
  inMvpIds: Record<string, boolean>;
  pinnedSet: Record<string, boolean>;
  viability: number;
  coreTotal: number;
  coreIncluded: number;
  cutCoreItems: PrioritizationItem[];
  shipDateLabel: string;
  quotaText: string;
}

export interface PrioritizationMvpBoardProps {
  items: PrioritizationItem[];
  initialTargetDays?: number;
  initialParallelAgents?: number;
  initialPinnedIds?: string[];
  initialSelectedId?: string | null;
  agentModeLabel?: string | null;
  /** Deterministic reference epoch ms for ship date computation (defaults to Date.now()). */
  nowMs?: number;
  minimized?: boolean;
  defaultMinimized?: boolean;
  onToggleMinimize?: (nextMinimized: boolean) => void;
  onPlanChange?: (plan: PrioritizationPlan) => void;
  onSelectItem?: (itemId: string) => void;
  onTogglePin?: (itemId: string, pinned: boolean) => void;
}

export type SwimlaneTaskStatus = "done" | "active" | "queued";
export type SwimlaneLedTone = "ok" | "accent" | "amber" | "danger" | "idle";

export interface SwimlaneTask {
  id: string;
  label: string;
  status: SwimlaneTaskStatus;
  /** Left offset percentage across the timeline track (0..100). */
  startPct: number;
  /** Width percentage across the timeline track (0..100). */
  widthPct: number;
  /** Optional completion percentage for active tasks. */
  progressPct?: number | null;
  /** Optional hover tooltip / accessible detail text. */
  title?: string;
  /** Honest ETA text from timelineEta (e.g. "~4–7m left", "Over estimate (+2m)", "ETA unknown"). */
  etaLabel?: string;
  /** Completed comparable runs, timing and optional queue wait for a calibrated ETA. */
  etaInput?: Omit<EtaInput, "nowMs"> & { aheadLowMs?: number; aheadHighMs?: number };
}

export interface SwimlaneLane {
  id: string;
  name: string;
  subtitle: string;
  ledTone?: SwimlaneLedTone;
  tasks: SwimlaneTask[];
}

export interface SwimlaneResetMarker {
  id: string;
  label: string;
  shortTag: string;
  /** Horizontal position percentage (0..100). */
  positionPct: number;
  title?: string;
}

export interface SwimlaneAxisTick {
  label: string;
  positionPct: number;
  kind?: "start" | "end" | "now" | "reset" | "regular";
}

export interface AgentWorkSwimlanesProps {
  lanes: SwimlaneLane[];
  /** Horizontal position percentage for the NOW vertical playhead (default 33.3). */
  nowPct?: number;
  ticks?: SwimlaneAxisTick[];
  resetMarkers?: SwimlaneResetMarker[];
  title?: string;
  subtitle?: string;
  minimized?: boolean;
  defaultMinimized?: boolean;
  onToggleMinimize?: (nextMinimized: boolean) => void;
  onSelectTask?: (laneId: string, task: SwimlaneTask) => void;
}

export type MaximizeUsageLeverKey =
  | "kickoff"
  | "glidePath"
  | "endBurn"
  | "cacheBatch"
  | "spillover";

export interface MaximizeUsageLeverDef {
  key: MaximizeUsageLeverKey;
  index: number;
  label: string;
  description: string;
  gain: number;
}

export type MaximizeUsageModules = Record<MaximizeUsageLeverKey, boolean>;

export interface MaximizeUsageState {
  enabled: boolean;
  telemetryUnknown: boolean;
  modules: MaximizeUsageModules;
}

export type MaximizeUsageMode = "ON" | "OFF" | "HOLD";

/** Why the mode is held: a reading is unknown, or no metered provider has a window to pace. */
export type MaximizeUsageHoldReason = "telemetry_unknown" | "unmetered_only";

export interface MaximizeUsageProjection {
  mode: MaximizeUsageMode;
  /** Set only while mode is HOLD. */
  holdReason: MaximizeUsageHoldReason | null;
  telemetryUnknown: boolean;
  enabled: boolean;
  activeCount: number;
  total: number;
  baseline: number;
  gain: number;
  /** Null while mode is HOLD (fail-closed: never coerced to 0). */
  projected: number | null;
}

export interface ProviderQuotaPill {
  id: string;
  name: string;
  windowLabel?: string;
  /** Null when reading is unavailable/stale — never coerced to 0. */
  usedPct: number | null;
  metered?: boolean;
  live?: boolean;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export interface MaximizeUsageControlProps {
  providers?: ProviderQuotaPill[];
  /** External fail-closed unknown signal (e.g. stale daemon or missing meter probe). */
  telemetryUnknown?: boolean;
  defaultOpen?: boolean;
  storageKey?: string;
  storage?: StorageLike | null;
  initialState?: Partial<MaximizeUsageState>;
  spilloverRouteLabel?: string;
  allowTelemetryUnknownToggle?: boolean;
  onStateChange?: (state: MaximizeUsageState, projection: MaximizeUsageProjection) => void;
  /** Optional extra quota breakdown content rendered inside the expanded <details> body. */
  children?: ReactNode;
}

export interface TimelinePanelProps {
  nowMs?: number;
  prioritization?: Omit<PrioritizationMvpBoardProps, "items"> & {
    items?: PrioritizationItem[];
  };
  swimlanes?: Omit<AgentWorkSwimlanesProps, "lanes"> & {
    lanes?: SwimlaneLane[];
  };
  maximizeUsage?: MaximizeUsageControlProps;
  /** Optional live daemon snapshot used to derive provider quota pills & unknown state if not explicitly passed. */
  snapshot?: DashboardSnapshot | null;
  className?: string;
}
