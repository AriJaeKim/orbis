export const FLOW_LANES = [
  { id: "intake", title: "Intake / Goals", empty: "No To-Do items reported" },
  { id: "routing", title: "Orchestrator & Routing", empty: "No routing or provider data reported" },
  { id: "work", title: "Active Workstreams / PRs", empty: "No workstreams reported" },
  { id: "gate", title: "Review & CORE Gate", empty: "No active gate entries reported" },
  { id: "shipped", title: "Merged / Shipped", empty: "Not reported" },
] as const;
export const FLOW_PULSE_MS = 750;
export const FLOW_LANE_LIMIT = 20;
export const FLOW_MIN_ZOOM = 50;
export const FLOW_MAX_ZOOM = 200;
export const FLOW_ZOOM_STEP = 25;

export type FlowLane = typeof FLOW_LANES[number]["id"];
type FlowSource = "backlog" | "services" | "providers" | "open_prs" | "gate_queue" | "team_gate" | "merged";
type RawRecord = Readonly<Record<string, unknown>>;

/** The PM feed keeps optional live sections and raw inspector fields. */
export interface OrbisFlowSnapshot {
  generated_at?: unknown;
  backlog?: unknown;
  services?: unknown;
  providers?: unknown;
  open_prs?: unknown;
  gate_queue?: unknown;
  team_gate?: unknown;
  merged_recent?: unknown;
  merged?: unknown;
}

/** The host can pass Orbis's real neighbor lists and current enablement. */
export interface OrbisDependencyNode {
  id: string;
  enabled: boolean;
  neighbors: readonly string[];
}

export interface OrbisFlowNode {
  id: string;
  lane: FlowLane;
  source: FlowSource;
  title: string;
  raw: RawRecord;
  status: string;
  owner: string;
  head?: string;
  summary?: string;
  queuePosition?: number;
  blockers?: readonly string[];
  history?: readonly RawRecord[];
  dependencyId?: string;
}

export type FlowEdgeKind = "intake-route" | "route-work" | "work-gate" | "gate-shipped";
export interface FlowEdge {
  id: string;
  from: OrbisFlowNode;
  to: OrbisFlowNode;
  kind: FlowEdgeKind;
}

export interface OrbisFlowGraph {
  lanes: Record<FlowLane, OrbisFlowNode[]>;
  nodes: ReadonlyMap<string, OrbisFlowNode>;
  edges: readonly FlowEdge[];
  providers: ReadonlyMap<string, OrbisFlowNode>;
  branches: ReadonlySet<string>;
  completed: readonly RawRecord[];
  generatedAt: string;
  mergedCount: number | null;
  gateCount: number;
  prCount: number;
}

const record = (value: unknown): RawRecord =>
  value && typeof value === "object" && !Array.isArray(value) ? value as RawRecord : {};
const list = (value: unknown): RawRecord[] => Array.isArray(value)
  ? value.filter((item) => item && typeof item === "object" && !Array.isArray(item)) : [];
const records = (value: unknown): [string, RawRecord][] => Object.entries(record(value))
  .filter((entry): entry is [string, RawRecord] => Boolean(entry[1]) && typeof entry[1] === "object" && !Array.isArray(entry[1]));
const text = (value: unknown): string => typeof value === "string" ? value : "";
const keyText = (value: unknown): string => typeof value === "number" && Number.isFinite(value) ? String(value) : text(value);
const ownerOf = (raw: RawRecord) => text(raw.routed_owner) || text(raw.owner) || text(raw.provider);
const fullSha = (value: unknown) => /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(text(value))
  ? text(value).toLowerCase() : "";
const samePr = (gate: RawRecord, pr: RawRecord) => gate.pr == null || keyText(gate.pr) === keyText(pr.number);
const matchesHead = (gate: RawRecord, pr: RawRecord) => Boolean(fullSha(gate.head))
  && fullSha(gate.head) === fullSha(pr.headRefOid) && samePr(gate, pr);
const failed = (raw: RawRecord) => raw.state === "failed";
const blocked = (raw: RawRecord) => raw.blocked === true || failed(raw);
const routingService = /(?:rout(?:er|ing)|orchestrat|dispatcher|^bonsai$|^t3_code$)/i;

function providerUsage(value: unknown, unknown: boolean) {
  return !unknown && typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= 100
    ? value + "%" : "unknown";
}

export function buildOrbisFlowGraph(snapshot: OrbisFlowSnapshot): OrbisFlowGraph {
  const lanes: OrbisFlowGraph["lanes"] = { intake: [], routing: [], work: [], gate: [], shipped: [] };
  const nodes = new Map<string, OrbisFlowNode>();
  const edges: FlowEdge[] = [];
  const providers = new Map<string, OrbisFlowNode>();
  const routingOwners = new Map<string, OrbisFlowNode>();
  const routesByBranch = new Map<string, OrbisFlowNode>();
  const branches = new Set<string>();
  const backlog = record(snapshot.backlog);
  const queue = record(snapshot.gate_queue);
  const prs = list(record(snapshot.open_prs).items);
  const reportedMerged = snapshot.merged_recent ?? snapshot.merged;
  const merged = record(reportedMerged).items ?? reportedMerged;
  const completed = list(queue.recent_completed);
  const active = [
    ...list(queue.running).map((raw) => ({ raw, status: "running", position: null })),
    ...list(queue.queued).map((raw, index) => ({ raw, status: "queued", position: index + 1 })),
  ];
  const options = (raw: RawRecord) => ({
    owner: ownerOf(raw), dependencyId: text(raw.dependency_id) || undefined,
  });

  function add(
    lane: FlowLane, source: FlowSource, key: unknown, title: string, raw: RawRecord,
    fields: Pick<OrbisFlowNode, "status"> & Partial<Omit<OrbisFlowNode, "id" | "lane" | "source" | "title" | "raw">>,
  ) {
    const base = JSON.stringify([source, key]);
    let id = base;
    for (let duplicate = 2; nodes.has(id); duplicate++) id = base + "/" + duplicate;
    const node: OrbisFlowNode = { id, lane, source, title, raw, ...options(raw), ...fields };
    lanes[lane].push(node);
    nodes.set(id, node);
    return node;
  }

  function link(from: OrbisFlowNode | undefined, to: OrbisFlowNode, kind: FlowEdgeKind) {
    if (from) edges.push({ from, to, kind, id: JSON.stringify([from.id, to.id]) });
  }

  function history(pr: unknown) {
    return pr == null ? [] : completed.filter((entry) => keyText(entry.pr) === keyText(pr));
  }

  for (const [name, raw] of records(snapshot.services)) {
    if (!routingService.test(name) && !routingService.test(text(raw.role))) continue;
    const node = add("routing", "services", name, name.replace(/_/g, " "), raw, {
      status: raw.up === true ? "up" : raw.up === false ? "down" : "unknown",
      dependencyId: text(raw.dependency_id) || name,
    });
    if (node.owner) routingOwners.set(node.owner, node);
  }

  for (const [name, raw] of records(snapshot.providers)) {
    const status = text(raw.status).trim();
    const unknown = raw.ok === false || !status || status.toLowerCase() === "unknown";
    const node = add("routing", "providers", name, name, raw, {
      owner: name, dependencyId: text(raw.dependency_id) || name, status: unknown ? "unknown" : status,
      summary: "Session " + providerUsage(raw.session_pct, unknown) + " · Weekly " + providerUsage(raw.weekly_pct, unknown),
    });
    providers.set(name, node);
    routingOwners.set(name, node);
  }

  for (const raw of list(backlog.queued ?? backlog.queue_items)) {
    const node = add("intake", "backlog", ["todo", raw.id ?? raw.title, raw.tag],
      text(raw.title) || "Untitled To-Do", raw, { status: text(raw.status) || "queued", summary: text(raw.tag) });
    if (!node.owner) continue;
    if (!routingOwners.has(node.owner)) {
      routingOwners.set(node.owner, add("routing", "backlog", ["owner", node.owner], node.owner, raw, { status: "routed" }));
    }
    link(node, routingOwners.get(node.owner)!, "intake-route");
  }

  const prBranches = new Set(prs.map((pr) => text(pr.headRefName)));
  for (const raw of list(backlog.branches ?? backlog.staged_branches)) {
    const branch = text(raw.branch) || text(raw.name);
    if (branch) branches.add(branch);
    if (branch && prBranches.has(branch)) {
      if (!routesByBranch.has(branch)) {
        routesByBranch.set(branch, add("routing", "backlog", ["route", branch], branch, raw, { status: "routed" }));
      }
    } else {
      add("work", "backlog", ["local", branch || raw.subject], text(raw.subject) || branch || "Local branch", raw, {
        status: "staged", head: text(raw.sha), summary: branch,
      });
    }
  }

  const prNodes = prs.map((pr) => {
    const route = routesByBranch.get(text(pr.headRefName));
    const matches = active.filter(({ raw }) => matchesHead(raw, pr));
    const status = (text(pr.mergeable) || "unknown").toLowerCase();
    const blockers: string[] = [];
    if (pr.isDraft === true) blockers.push("draft");
    if (status === "conflicting") blockers.push("conflict");
    if (matches.some(({ raw }) => blocked(raw)) ||
      (matches.length && completed.some((raw) => failed(raw) && matchesHead(raw, pr)))) blockers.push("blocked");

    const number = keyText(pr.number);
    const title = (number ? "#" + number + " " : "") + (text(pr.title) || "Untitled PR");
    const node = add("work", "open_prs", pr.number ?? pr.headRefName, title, pr, {
      owner: matches.map(({ raw }) => ownerOf(raw)).find(Boolean) || route?.owner || ownerOf(pr),
      status, blockers, head: text(pr.headRefOid), history: history(pr.number),
      summary: "Review " + (text(pr.reviewDecision) || "unknown") + " · CI " + (text(pr.ci_state) || "unknown"),
    });
    link(route, node, "route-work");
    return node;
  });

  for (const { raw, status, position } of active) {
    const prNumber = keyText(raw.pr);
    const node = add("gate", "gate_queue", raw.id ?? [raw.pr, raw.head, raw.slot],
      prNumber ? "CORE gate · PR #" + prNumber : "CORE gate", raw, {
        status, head: text(raw.head), blockers: blocked(raw) ? ["blocked"] : [],
        queuePosition: position ?? undefined,
        summary: [text(raw.slot), position && "Queue #" + position].filter(Boolean).join(" · "),
        history: history(raw.pr),
      });
    for (const pr of prNodes) {
      if (matchesHead(raw, pr.raw)) link(pr, node, "work-gate");
    }
  }

  for (const raw of list(record(snapshot.team_gate).pools)) {
    add("gate", "team_gate", raw.name, text(raw.name) || "Team gate pool", raw, {
      status: text(raw.state) || "unknown", summary: text(raw.reason),
    });
  }

  const mergedItems = list(merged);
  for (const raw of mergedItems) {
    const node = add("shipped", "merged", raw.number ?? raw.headRefOid, "", raw, {
      status: "merged", head: text(raw.headRefOid),
    });
    for (const gate of lanes.gate) {
      if (gate.source === "gate_queue" && matchesHead(gate.raw, raw)) link(gate, node, "gate-shipped");
    }
  }

  return {
    lanes, nodes, edges, providers, branches, completed, generatedAt: text(snapshot.generated_at),
    mergedCount: Array.isArray(merged) ? mergedItems.length : null, gateCount: active.length, prCount: prs.length,
  };
}

export interface FlowPulse {
  id: string;
  from: string;
  to: string;
  direction: "forward" | "reverse";
}

export function diffOrbisFlowGraphs(previous: OrbisFlowGraph | null, next: OrbisFlowGraph): FlowPulse[] {
  if (!previous?.generatedAt || !next.generatedAt || previous.generatedAt === next.generatedAt) return [];
  const pulses: FlowPulse[] = [];
  const priorEdges = new Set(previous.edges.map((edge) => edge.id));
  for (const edge of next.edges) {
    if (!priorEdges.has(edge.id) && (previous.nodes.has(edge.from.id) ||
      (edge.kind === "route-work" && previous.branches.has(text(edge.to.raw.headRefName))))) {
      pulses.push({ id: edge.id, from: edge.from.id, to: flowAnchor(edge.to), direction: "forward" });
    }
  }

  if (next.lanes.shipped.some((node) => !previous.nodes.has(node.id) &&
    previous.lanes.gate.some((gate) => gate.source === "gate_queue" && !next.nodes.has(gate.id) && matchesHead(gate.raw, node.raw)))) {
    pulses.push({ id: "shipped", from: "gate", to: "shipped", direction: "forward" });
  }

  const failureKey = (raw: RawRecord) => JSON.stringify([raw.id, raw.pr, raw.head || raw.head_short, raw.finished_at]);
  const oldFailures = new Set(previous.completed.filter(failed).map(failureKey));
  for (const { id, kind, from, to } of previous.edges) {
    if (kind !== "work-gate" || !next.nodes.has(from.id)) continue;
    const pr = next.nodes.get(from.id)!;
    const currentGate = next.nodes.get(to.id);
    const headChanged = Boolean(fullSha(pr.head)) && fullSha(pr.head) !== fullSha(from.head);
    const gateFailed = currentGate && failed(currentGate.raw) && !failed(to.raw);
    const completedFailure = next.completed.some((entry) => {
      if (!failed(entry) || !samePr(entry, from.raw) || oldFailures.has(failureKey(entry))) return false;
      if (entry.head) return matchesHead(entry, from.raw);
      // Older completed records omit full SHAs. Correlate the prior exact edge by gate ID.
      return entry.id != null && entry.id === to.raw.id &&
        (!entry.head_short || fullSha(from.head).startsWith(text(entry.head_short).toLowerCase()));
    });
    if (headChanged || gateFailed || completedFailure) {
      pulses.push({ id, from: currentGate ? to.id : "gate", to: pr.id, direction: "reverse" });
    }
  }
  return pulses;
}

export function flowAnchor(node: OrbisFlowNode): string {
  return node.lane === "shipped" ? "shipped" : node.id;
}

export type FlowOff = "OFF (MANUAL)" | "OFF (DEPENDENCY)";
export function selectOrbisDependencyOff(nodes: readonly OrbisDependencyNode[]): ReadonlyMap<string, FlowOff> {
  const byId = new Map(nodes.map((node) => [node.id, node]));
  const root = byId.get("fw-daemon");
  const queue = root?.enabled ? [root] : [];
  const reachable = new Set(queue.map(({ id }) => id));
  for (let index = 0; index < queue.length; index++) {
    for (const id of queue[index].neighbors) {
      const next = byId.get(id);
      if (!next?.enabled || reachable.has(id)) continue;
      reachable.add(id);
      queue.push(next);
    }
  }
  const off = new Map<string, FlowOff>();
  for (const node of byId.values()) {
    if (!node.enabled) off.set(node.id, "OFF (MANUAL)");
    else if (root && !reachable.has(node.id)) off.set(node.id, "OFF (DEPENDENCY)");
  }
  return off;
}

export function selectNodeOff(node: OrbisFlowNode, off: ReadonlyMap<string, FlowOff>): FlowOff | undefined {
  return off.get(node.dependencyId || node.owner);
}

/** Visual tone shared by node cards and wires: emerald, cyan, amber, rose, slate. */
export type FlowTone = "active" | "route" | "pace" | "hold" | "off" | "unknown";
export const FLOW_TONES: readonly FlowTone[] = ["active", "route", "pace", "hold", "off", "unknown"];
const TONE_BY_STATUS: Readonly<Record<string, FlowTone>> = {
  up: "active", running: "active", mergeable: "active", clean: "active", passed: "active", pass: "active",
  merged: "active", ready: "active", ok: "active", success: "active",
  routed: "route", routing: "route", streaming: "route",
  queued: "pace", staged: "pace", pending: "pace", review: "pace", waiting: "pace", behind: "pace", unstable: "pace",
  down: "hold", conflicting: "hold", held: "hold", hold: "hold", failed: "hold", blocked: "hold", error: "hold",
  off: "off", disabled: "off",
};
const TONE_BY_EDGE_KIND: Readonly<Record<FlowEdgeKind, FlowTone>> = {
  "intake-route": "route", "route-work": "route", "work-gate": "pace", "gate-shipped": "active",
};

/** Unreported statuses stay "unknown" so they never read as healthy or as off. */
export function selectNodeTone(node: OrbisFlowNode, off: ReadonlyMap<string, FlowOff>): FlowTone {
  if (selectNodeOff(node, off)) return "off";
  if (node.blockers?.length) return "hold";
  const key = node.status.toLowerCase();
  return Object.prototype.hasOwnProperty.call(TONE_BY_STATUS, key) ? TONE_BY_STATUS[key] : "unknown";
}

export function selectEdgeTone(edge: Pick<FlowEdge, "from" | "to" | "kind">, off: ReadonlyMap<string, FlowOff>): FlowTone {
  const from = selectNodeTone(edge.from, off);
  const to = selectNodeTone(edge.to, off);
  if (from === "off" || to === "off") return "off";
  if (from === "hold" || to === "hold") return "hold";
  if (from === "unknown" || to === "unknown") return "unknown";
  if (edge.kind === "work-gate" && to === "active") return "active";
  return TONE_BY_EDGE_KIND[edge.kind];
}

type FlowFilter = "all" | "blockers" | "off";
export interface OrbisFlowState {
  query: string;
  filter: FlowFilter;
  zoom: number;
  selectedId: string | null;
  expanded: readonly FlowLane[];
}

export const initialOrbisFlowState: OrbisFlowState = {
  query: "", filter: "all", zoom: 100, selectedId: null, expanded: [],
};

export type OrbisFlowAction =
  | { type: "search"; query: string }
  | { type: "filter"; filter: FlowFilter }
  | { type: "select"; id: string | null }
  | { type: "expand"; lane: FlowLane }
  | { type: "zoom"; zoom: number }
  | { type: "resetView" };

export function orbisFlowchartReducer(state: OrbisFlowState, action: OrbisFlowAction): OrbisFlowState {
  switch (action.type) {
    case "search": return { ...state, query: action.query };
    case "filter": return { ...state, filter: action.filter };
    case "select": return { ...state, selectedId: action.id };
    case "expand": return { ...state, expanded: state.expanded.includes(action.lane)
      ? state.expanded.filter((lane) => lane !== action.lane) : [...state.expanded, action.lane] };
    case "zoom": return Number.isFinite(action.zoom)
      ? { ...state, zoom: Math.max(FLOW_MIN_ZOOM, Math.min(FLOW_MAX_ZOOM, Math.round(action.zoom))) } : state;
    case "resetView": return { ...state, zoom: initialOrbisFlowState.zoom };
  }
}

export function selectPrNextGates(graph: OrbisFlowGraph, node: OrbisFlowNode): OrbisFlowNode[] {
  if (node.source !== "open_prs") return [];
  return graph.edges
    .filter((edge) => edge.kind === "work-gate" && edge.from.id === node.id)
    .map((edge) => edge.to);
}

export function selectFlowLanes(graph: OrbisFlowGraph, state: OrbisFlowState, off: ReadonlyMap<string, FlowOff>) {
  const query = state.query.trim().toLowerCase();
  return FLOW_LANES.map((lane) => {
    const matching = graph.lanes[lane.id].filter((node) => {
      const disabled = selectNodeOff(node, off);
      if (state.filter === "blockers" && !node.blockers?.length) return false;
      if (state.filter === "off" && !disabled) return false;
      return !query || [node.title, node.owner, node.source, node.status, node.summary, node.head, disabled, ...(node.blockers ?? [])]
        .some((value) => value?.toLowerCase().includes(query));
    });
    const expanded = state.expanded.includes(lane.id);
    return { ...lane, expanded, matching, visible: expanded ? matching : matching.slice(0, FLOW_LANE_LIMIT) };
  });
}
