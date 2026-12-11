// Fleet topology for the Graph tab: a pure, deterministic graph built from one dashboard snapshot and its data
// source, plus a fixed layered layout. Unit-tested in fleetGraph.test.ts. Unknown metrics read "?" or
// "Unavailable", never 0 or 0%.

import { SOURCE_LABEL, type DataSource } from "./daemonApi";
import { HEALTH_LABEL, PACE_LABEL, UNAVAILABLE, UNKNOWN, age, millions, paceOf, pct } from "./format";
import type { DashboardSnapshot, Health, MeterRow, WatcherState } from "./types";

export type GraphNodeKind = "provider" | "pacing" | "watcher" | "source";
export type GraphStatus = "ok" | "warn" | "bad" | "unknown";

export interface GraphDetail {
  label: string;
  value: string;
}

export interface GraphNode {
  id: string;
  kind: GraphNodeKind;
  label: string;
  status: GraphStatus;
  /// The headline value; "?" or "Unavailable" when it cannot be read.
  metric: string;
  details: GraphDetail[];
}

export interface GraphEdge {
  from: string;
  to: string;
  label: string;
}

export interface FleetGraph {
  nodes: GraphNode[];
  edges: GraphEdge[];
}

export interface NodeNeighbors {
  incoming: { node: GraphNode; label: string }[];
  outgoing: { node: GraphNode; label: string }[];
}

/// Left-to-right layer order of the topology.
export const KIND_ORDER: GraphNodeKind[] = ["provider", "pacing", "watcher", "source"];
export const KIND_LABEL: Record<GraphNodeKind, string> = {
  provider: "Providers",
  pacing: "Meters & pacing",
  watcher: "Watcher",
  source: "Health & source",
};
export const STATUS_LABEL: Record<GraphStatus, string> = { ok: "OK", warn: "Warning", bad: "Problem", unknown: "Unknown" };

/// Usage at or above this percent counts as at the cap.
export const AT_CAP_PCT = 100;

export const PACING_NODE_ID = "pacing:weekly";
export const WATCHER_NODE_ID = "watcher:daemon";
export const HEALTH_NODE_ID = "source:health";
export const DATA_SOURCE_NODE_ID = "source:data";
export const providerNodeId = (meterSource: string): string => `provider:${meterSource}`;

const EMPTY_GRAPH: FleetGraph = { nodes: [], edges: [] };

const WATCHER_STATUS: Record<WatcherState, GraphStatus> = { running: "ok", not_running: "bad", unknown: "unknown" };
const WATCHER_METRIC: Record<WatcherState, string> = { running: "Running", not_running: "Not running", unknown: UNAVAILABLE };
const HEALTH_STATUS: Record<Health, GraphStatus> = { running: "ok", degraded: "warn", stale: "bad", unknown: "unknown" };
const SOURCE_STATUS: Record<DataSource["kind"], GraphStatus> = { live: "ok", snapshot: "warn", demo: "unknown" };

const isNum = (v: number | null | undefined): v is number => typeof v === "number" && Number.isFinite(v);

function providerStatus(row: MeterRow, even: number | null): GraphStatus {
  const known = isNum(row.week) || isNum(row.five_hour);
  if (!known) return "unknown";
  if (!row.live) return "warn";
  if ((isNum(row.week) && row.week >= AT_CAP_PCT) || (isNum(row.five_hour) && row.five_hour >= AT_CAP_PCT)) return "bad";
  return paceOf(row.week, even) === "over" ? "warn" : "ok";
}

function providerNode(row: MeterRow, even: number | null): GraphNode {
  return {
    id: providerNodeId(row.source),
    kind: "provider",
    label: row.name,
    status: providerStatus(row, even),
    metric: `${pct(row.week)} weekly`,
    details: [
      { label: "Weekly used", value: pct(row.week) },
      { label: "5h window", value: pct(row.five_hour) },
      { label: "Pace", value: PACE_LABEL[paceOf(row.week, even)] },
      { label: "Meter", value: row.live ? "Live" : "Not live" },
      { label: "Note", value: row.note ?? UNAVAILABLE },
    ],
  };
}

function pacingNode(s: DashboardSnapshot): GraphNode {
  const pace = paceOf(s.weekly_pct, s.weekly_elapsed_pct);
  const status: GraphStatus = pace === "unknown" ? "unknown" : isNum(s.weekly_pct) && s.weekly_pct >= AT_CAP_PCT ? "bad"
    : pace === "over" ? "warn" : "ok";
  return {
    id: PACING_NODE_ID,
    kind: "pacing",
    label: "Weekly pacing",
    status,
    metric: PACE_LABEL[pace],
    details: [
      { label: "Weekly used", value: pct(s.weekly_pct) },
      { label: "Even pace", value: pct(s.weekly_elapsed_pct) },
      { label: "Weekly left", value: millions(s.weekly_left_m) },
      { label: "5h window", value: pct(s.session_pct) },
      { label: "Resets", value: s.reset ?? UNKNOWN },
    ],
  };
}

function watcherNode(s: DashboardSnapshot): GraphNode {
  return {
    id: WATCHER_NODE_ID,
    kind: "watcher",
    label: "Watcher daemon",
    status: WATCHER_STATUS[s.watcher],
    metric: WATCHER_METRIC[s.watcher],
    details: [
      { label: "State", value: WATCHER_METRIC[s.watcher] },
      { label: "Snapshot age", value: age(s.snapshot_age_s) },
      { label: "Last error", value: s.error ?? "None" },
    ],
  };
}

function healthNode(s: DashboardSnapshot): GraphNode {
  return {
    id: HEALTH_NODE_ID,
    kind: "source",
    label: "Health",
    status: HEALTH_STATUS[s.health],
    metric: s.health === "unknown" ? UNAVAILABLE : HEALTH_LABEL[s.health],
    details: [
      { label: "Health", value: HEALTH_LABEL[s.health] },
      { label: "Updated", value: age(s.snapshot_age_s) },
    ],
  };
}

function dataSourceNode(source: DataSource | null): GraphNode {
  const metric = source ? SOURCE_LABEL[source.kind] : UNAVAILABLE;
  return {
    id: DATA_SOURCE_NODE_ID,
    kind: "source",
    label: "Data source",
    status: source ? SOURCE_STATUS[source.kind] : "unknown",
    metric,
    details: [
      { label: "Source", value: metric },
      { label: "Reason", value: source?.reason ?? (source ? "None" : UNAVAILABLE) },
    ],
  };
}

/// The fleet topology: Providers -> Weekly pacing -> Watcher daemon -> Health and Data source. Providers keep
/// snapshot order; no snapshot gives an empty graph.
export function buildFleetGraph(snapshot: DashboardSnapshot | null, source: DataSource | null): FleetGraph {
  if (!snapshot) return EMPTY_GRAPH;
  const providers = snapshot.meters.map((m) => providerNode(m, snapshot.weekly_elapsed_pct));
  const nodes = [...providers, pacingNode(snapshot), watcherNode(snapshot), healthNode(snapshot), dataSourceNode(source)];
  const edges: GraphEdge[] = [
    ...providers.map((p) => ({ from: p.id, to: PACING_NODE_ID, label: "meters" })),
    { from: PACING_NODE_ID, to: WATCHER_NODE_ID, label: "paced by" },
    { from: WATCHER_NODE_ID, to: HEALTH_NODE_ID, label: "reports" },
    { from: WATCHER_NODE_ID, to: DATA_SOURCE_NODE_ID, label: "publishes" },
  ];
  return { nodes, edges };
}

export function findNode(graph: FleetGraph, nodeId: string | null): GraphNode | null {
  return nodeId === null ? null : (graph.nodes.find((n) => n.id === nodeId) ?? null);
}

/// Backlinks (edges into the node) and links (edges out of it), in edge order.
export function nodeNeighbors(graph: FleetGraph, nodeId: string): NodeNeighbors {
  const incoming: NodeNeighbors["incoming"] = [];
  const outgoing: NodeNeighbors["outgoing"] = [];
  for (const e of graph.edges) {
    if (e.to === nodeId) {
      const node = findNode(graph, e.from);
      if (node) incoming.push({ node, label: e.label });
    }
    if (e.from === nodeId) {
      const node = findNode(graph, e.to);
      if (node) outgoing.push({ node, label: e.label });
    }
  }
  return { incoming, outgoing };
}

// ---------------------------------------------------------------------------------------------- layout

export const NODE_W = 172;
export const NODE_H = 52;
export const COL_GAP = 64;
export const ROW_GAP = 18;
export const PAD = 16;
/// Room above the first row for the column headings.
export const HEADER_H = 24;

export interface PlacedNode {
  node: GraphNode;
  col: number;
  row: number;
  x: number;
  y: number;
}

export interface GraphLayout {
  placed: PlacedNode[];
  width: number;
  height: number;
  /// Columns in KIND_ORDER, each with its nodes top to bottom.
  columns: { kind: GraphNodeKind; x: number; ids: string[] }[];
}

/// Fixed layered layout: one column per kind, nodes stacked in graph order, each column centred vertically.
export function layoutGraph(graph: FleetGraph): GraphLayout {
  const byKind = KIND_ORDER.map((kind) => graph.nodes.filter((n) => n.kind === kind));
  const maxRows = Math.max(1, ...byKind.map((c) => c.length));
  const bodyH = maxRows * NODE_H + (maxRows - 1) * ROW_GAP;
  const placed: PlacedNode[] = [];
  const columns = byKind.map((nodes, col) => {
    const x = PAD + col * (NODE_W + COL_GAP);
    const colH = nodes.length * NODE_H + Math.max(0, nodes.length - 1) * ROW_GAP;
    const top = PAD + HEADER_H + (bodyH - colH) / 2;
    nodes.forEach((node, row) => placed.push({ node, col, row, x, y: top + row * (NODE_H + ROW_GAP) }));
    return { kind: KIND_ORDER[col], x, ids: nodes.map((n) => n.id) };
  });
  return {
    placed,
    width: PAD * 2 + KIND_ORDER.length * NODE_W + (KIND_ORDER.length - 1) * COL_GAP,
    height: PAD * 2 + HEADER_H + bodyH,
    columns,
  };
}

/// Smooth left-to-right connector from the right edge of `a` to the left edge of `b`.
export function edgePath(a: PlacedNode, b: PlacedNode): string {
  const x1 = a.x + NODE_W;
  const y1 = a.y + NODE_H / 2;
  const x2 = b.x;
  const y2 = b.y + NODE_H / 2;
  const mid = (x1 + x2) / 2;
  return `M ${x1} ${y1} C ${mid} ${y1}, ${mid} ${y2}, ${x2} ${y2}`;
}

/// Node that arrow keys, Home and End move focus to: Up/Down within a column, Left/Right to the nearest row of the
/// neighbouring non-empty column. Null for other keys or when nothing moves.
export function nodeKeyTarget(layout: GraphLayout, currentId: string, key: string): string | null {
  const cols = layout.columns.filter((c) => c.ids.length > 0);
  const ci = cols.findIndex((c) => c.ids.includes(currentId));
  if (ci < 0) return null;
  const ids = cols[ci].ids;
  const ri = ids.indexOf(currentId);
  const all = cols.flatMap((c) => c.ids);
  switch (key) {
    case "ArrowUp": return ri > 0 ? ids[ri - 1] : null;
    case "ArrowDown": return ri < ids.length - 1 ? ids[ri + 1] : null;
    case "ArrowLeft":
    case "ArrowRight": {
      const target = cols[ci + (key === "ArrowLeft" ? -1 : 1)];
      if (!target) return null;
      const scaled = ids.length > 1 ? Math.round((ri / (ids.length - 1)) * (target.ids.length - 1)) : Math.floor((target.ids.length - 1) / 2);
      return target.ids[scaled];
    }
    case "Home": return all[0] ?? null;
    case "End": return all[all.length - 1] ?? null;
    default: return null;
  }
}
