// Self-contained types and status helpers for the 2D Orbital Constellation & Fleet Guide.
// Rule: unknown / unavailable telemetry is NEVER rendered as 0%.

export type OrbitNodeRole = "hub" | "provider" | "machine" | "harness" | "safety";

export type OrbitNodeStatus = "active" | "standby" | "capped" | "offline" | "unknown";

export type OrbitRouteState = "active" | "idle" | "blocked";

export type OrbitLabelMode = "compact" | "full" | "off";

export type OrbitViewMode = "2d" | "routes";

export type OrbitRouteFilter = "all" | "blocked";

export type OrbitGuideTab = "controls" | "legend";

export interface OrbitNode {
  id: string;
  label: string;
  shortLabel?: string;
  role: OrbitNodeRole;
  status: OrbitNodeStatus;
  /** Percentage 0-100 when known; null or undefined means unknown (never coerced to 0%). */
  utilizationPct?: number | null;
  detail?: string | null;
  subtitle?: string | null;
  /** Optional explicit orbital ring override (0 = hub, 1 = provider, 2 = machine, 3 = harness/safety). */
  ringIndex?: number;
  /** Optional explicit angle in degrees (0 = 12 o'clock, clockwise). */
  angleDeg?: number;
  lastSeen?: string | null;
}

export interface OrbitRoute {
  id: string;
  from: string;
  to: string;
  state: OrbitRouteState;
  label?: string;
  throughput?: string | null;
  updatedAt?: string | null;
}

export interface OrbitSseEvent {
  id?: string;
  type: "route_pulse" | "node_status" | "route_state" | "heartbeat";
  nodeId?: string;
  routeId?: string;
  status?: OrbitNodeStatus;
  routeState?: OrbitRouteState;
  utilizationPct?: number | null;
  summary?: string;
  timestamp?: string;
}

export interface OrbitLiveFeedCallbacks {
  onSelectNode?: (node: OrbitNode | null) => void;
  onRouteClick?: (route: OrbitRoute) => void;
  onEvent?: (event: OrbitSseEvent) => void;
  subscribeEvents?: (listener: (event: OrbitSseEvent) => void) => (() => void) | void;
}

export const ROLE_LABEL: Record<OrbitNodeRole, string> = {
  hub: "Hub",
  provider: "Provider",
  machine: "Machine",
  harness: "Harness",
  safety: "Safety",
};

export const ROLE_RING_LABEL: Record<OrbitNodeRole, string> = {
  hub: "Core (Ring 0)",
  provider: "Providers (Ring 1)",
  machine: "Machines (Ring 2)",
  harness: "Harnesses (Ring 3)",
  safety: "Safety Guards (Ring 3)",
};

export const STATUS_DISPLAY: Record<OrbitNodeStatus, string> = {
  active: "Active / Routing",
  standby: "Standby / Ready",
  capped: "Capped / Paced",
  offline: "Offline",
  unknown: "Unknown",
};

export const ROUTE_STATE_DISPLAY: Record<OrbitRouteState, string> = {
  active: "Active",
  idle: "Idle",
  blocked: "Blocked",
};

export const LABEL_MODE_DISPLAY: Record<OrbitLabelMode, string> = {
  compact: "Compact",
  full: "Full",
  off: "Off",
};

export function nextLabelMode(current: OrbitLabelMode): OrbitLabelMode {
  if (current === "compact") return "full";
  if (current === "full") return "off";
  return "compact";
}

/**
 * Formats a node's utilization percentage honestly.
 * Missing, null, undefined, or non-finite values always return "Unknown" — never "0%".
 */
export function formatUtilization(pct: number | null | undefined): string {
  if (typeof pct !== "number" || !Number.isFinite(pct)) {
    return "Unknown";
  }
  const clamped = Math.max(0, Math.min(100, Math.round(pct)));
  return `${clamped}%`;
}

export interface OrbitRouteInspection {
  routeId: string;
  available: boolean;
  route: OrbitRoute | null;
  fromLabel: string | null;
  toLabel: string | null;
  stateLabel: string | null;
  observationTime: string;
  latestEvent: OrbitSseEvent | null;
  latestEventSummary: string | null;
}

const TIME_OF_DAY_RE = /^(\d{1,2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?$/;

export function parseOrbitEventTimestamp(timestamp?: string): number | null {
  if (typeof timestamp !== "string") return null;
  const trimmed = timestamp.trim();
  if (!trimmed) return null;

  const tod = TIME_OF_DAY_RE.exec(trimmed);
  if (tod) {
    const hours = Number(tod[1]);
    const minutes = Number(tod[2]);
    const seconds = tod[3] ? Number(tod[3]) : 0;
    const millis = tod[4] ? Number(tod[4].padEnd(3, "0")) : 0;
    if (hours > 23 || minutes > 59 || seconds > 59) return null;
    return (((hours * 60) + minutes) * 60 + seconds) * 1000 + millis;
  }

  if (/^\d{10,13}$/.test(trimmed)) {
    const num = Number(trimmed);
    return trimmed.length <= 10 ? num * 1000 : num;
  }

  const parsed = Date.parse(trimmed);
  return Number.isFinite(parsed) ? parsed : null;
}

/**
 * Finds the most recent event matching `routeId` by parsed timestamp (ties preserve caller order,
 * which is newest-first after `mergeRecentEvents`).
 */
export function findLatestOrbitRouteEvent(
  events: readonly OrbitSseEvent[],
  routeId: string,
  requireSummary = false,
): OrbitSseEvent | null {
  let best: OrbitSseEvent | null = null;
  let bestTs: number | null = null;

  for (const event of events) {
    if (event.routeId !== routeId) continue;
    if (requireSummary && (typeof event.summary !== "string" || event.summary.trim().length === 0)) {
      continue;
    }
    const ts = parseOrbitEventTimestamp(event.timestamp);
    if (!best) {
      best = event;
      bestTs = ts;
      continue;
    }
    if ((bestTs === null && ts !== null) || (bestTs !== null && ts !== null && ts > bestTs)) {
      best = event;
      bestTs = ts;
    }
  }

  return best;
}

/**
 * Resolves a pinned read-only route inspection view against live routes, nodes, and events.
 * When the pinned `routeId` is absent from `routes`, returns an explicit unavailable record.
 */
export function resolveOrbitRouteInspection(
  routeId: string,
  routes: readonly OrbitRoute[],
  nodesById: ReadonlyMap<string, OrbitNode>,
  events: readonly OrbitSseEvent[],
): OrbitRouteInspection {
  const route = routes.find((r) => r.id === routeId) ?? null;
  const latestWithSummary = findLatestOrbitRouteEvent(events, routeId, true);
  const latestEvent = latestWithSummary ?? findLatestOrbitRouteEvent(events, routeId, false);
  const latestEventSummary = latestWithSummary?.summary?.trim() || null;

  if (!route) {
    return {
      routeId,
      available: false,
      route: null,
      fromLabel: null,
      toLabel: null,
      stateLabel: null,
      observationTime: "Unknown",
      latestEvent,
      latestEventSummary,
    };
  }

  const observationTime =
    typeof route.updatedAt === "string" && route.updatedAt.trim().length > 0
      ? route.updatedAt
      : "Unknown";

  return {
    routeId,
    available: true,
    route,
    fromLabel: nodesById.get(route.from)?.label ?? route.from,
    toLabel: nodesById.get(route.to)?.label ?? route.to,
    stateLabel: ROUTE_STATE_DISPLAY[route.state],
    observationTime,
    latestEvent,
    latestEventSummary,
  };
}

/**
 * Applies an incoming SSE event immutably to the live nodes & routes collections.
 */
export function applyOrbitEvent(
  nodes: readonly OrbitNode[],
  routes: readonly OrbitRoute[],
  event: OrbitSseEvent,
): { nodes: OrbitNode[]; routes: OrbitRoute[] } {
  let nextNodes = nodes as OrbitNode[];
  let nextRoutes = routes as OrbitRoute[];

  if (event.type === "node_status" && event.nodeId) {
    nextNodes = nodes.map((n) => {
      if (n.id !== event.nodeId) return n;
      return {
        ...n,
        status: event.status ?? n.status,
        utilizationPct: event.utilizationPct !== undefined ? event.utilizationPct : n.utilizationPct,
        lastSeen: event.timestamp ?? n.lastSeen,
      };
    });
  }

  if ((event.type === "route_state" || event.type === "route_pulse") && event.routeId) {
    nextRoutes = routes.map((r) => {
      if (r.id !== event.routeId) return r;
      return {
        ...r,
        state: event.routeState ?? (event.type === "route_pulse" ? "active" : r.state),
        updatedAt: event.timestamp ?? r.updatedAt,
      };
    });
  }

  return { nodes: nextNodes, routes: nextRoutes };
}
