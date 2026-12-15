import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "./browserDaemonTransport";
import type { McpServerEntry, McpStatusById } from "./components/agent-brain/agentBrainState";
import type { OrbitNode, OrbitRoute, OrbitSseEvent } from "./components/orbit/types";
import type { StorageSweeperTelemetry, SweeperCandidate, TokenEfficiencyTelemetry } from "./components/pro-power/types";
import type { VisualizerSeed, VisualizerTelemetry } from "./components/visualizer/visualizerModel";
import type { DaemonDelegateRun, DaemonThreadRecord, FleetPeersResponse } from "./daemonApi";
import type { CreatedProjectPayload } from "./components/project-create";

/// Shared daemon feeds and pure mappers for Desktop Wiring Slice S4 (operator safety, agents, commercial ops,
/// Pro power and the visualizers). Reads go through the same allowlisted `daemon_panel_request` command as the
/// other workbench panels. Every mapper fails closed: a reply that does not match the expected shape throws, so
/// the panel shows its unavailable state, and a value the daemon does not report stays null instead of 0.

export type Json = Record<string, unknown>;
type Method = "GET" | "POST";

export const S4_ROUTES = {
  mcp: "/v1/mcp",
  mcpServers: "/v1/mcp/servers",
  providersTest: "/v1/providers/test",
  health: "/v1/health",
  diagnosticsExport: "/v1/diagnostics/export",
  tokenEconomics: "/v1/token-economics",
  worktreesPrune: "/v1/worktrees/prune",
  filePolicy: "/v1/file-policy",
  grants: "/v1/grants",
  hookTimers: "/v1/hook-timers",
  customScripts: "/v1/custom-scripts",
} as const;

/// Replies from these routes carry no `schema_version`.
const S4_UNSTAMPED: ReadonlySet<string> = new Set([S4_ROUTES.providersTest, S4_ROUTES.worktreesPrune, S4_ROUTES.filePolicy]);

export async function s4Json(method: Method, route: string, body?: Json): Promise<Json> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserDaemonFetchJson({ method, path: route, body, requireSchemaVersion: !S4_UNSTAMPED.has(route) });
  }
  return invoke<Json>("daemon_panel_request", { request: body === undefined ? { method, route } : { method, route, body } });
}

export function asObject(value: unknown, what: string): Json {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new Error(`Invalid ${what}`);
  return value as Json;
}
const count = (value: unknown) => (typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null);
const text = (value: unknown) => (typeof value === "string" && value.trim() ? value : null);
function requiredCount(value: unknown, what: string): number {
  const n = count(value);
  if (n === null) throw new Error(`Invalid ${what}`);
  return n;
}

// ---- Agent brain MCP inventory (/v1/mcp) ----

/// The harness configs an MCP draft is written to. Antigravity is read-only here.
export const MCP_APPLY_TARGETS = ["claude", "codex"] as const;
/// The daemon's server-name rule.
export const MCP_NAME_PATTERN = /^[A-Za-z0-9._-]{1,64}$/;

/// Names configured for at least one apply target.
export function mapMcpInventory(reply: unknown): Set<string> {
  const raw = asObject(reply, "MCP inventory");
  if (!Array.isArray(raw.servers)) throw new Error("Invalid MCP inventory");
  const targets: readonly string[] = MCP_APPLY_TARGETS;
  const names = new Set<string>();
  for (const value of raw.servers) {
    const server = asObject(value, "MCP server");
    const name = text(server.name);
    if (name && typeof server.target === "string" && targets.includes(server.target)) names.add(name);
  }
  return names;
}

/// Statuses the host can back: an enabled server present in a harness config is on standby (configured, no live
/// handshake was observed); a disabled server absent from every config is disabled. Anything else stays unconfirmed.
export function mcpStatusesFor(servers: readonly McpServerEntry[], configured: ReadonlySet<string>): McpStatusById {
  const statuses: Record<string, "standby" | "disabled"> = {};
  for (const server of servers) {
    if (server.enabled && configured.has(server.id)) statuses[server.id] = "standby";
    if (!server.enabled && !configured.has(server.id)) statuses[server.id] = "disabled";
  }
  return statuses;
}

/// The `POST /v1/mcp/servers` body for an enabled stdio draft, or null when the daemon cannot take it.
/// Credential references are never sent: the env map stays empty.
export function mcpAddBody(server: McpServerEntry): Json | null {
  if (!server.enabled || server.transport !== "stdio" || !MCP_NAME_PATTERN.test(server.id)) return null;
  const command = server.endpoint.trim();
  if (!command) return null;
  return { name: server.id, command, args: server.args ?? [], env: {}, targets: [...MCP_APPLY_TARGETS] };
}

// ---- Safety hooks host state (/v1/hook-timers, /v1/custom-scripts, /v1/grants, /v1/file-policy) ----

export type SummaryRow = readonly [label: string, value: string];

export function mapHookTimers(reply: unknown): SummaryRow[] {
  const counts = asObject(asObject(reply, "hook timers").counts, "hook timer counts");
  const n = (key: string) => String(requiredCount(counts[key], "hook timer counts"));
  return [["Hook timers", `${n("total")} total · ${n("active")} active · ${n("paused")} paused · ${n("failing")} failing`]];
}

export function mapCustomScripts(reply: unknown): SummaryRow[] {
  return [["Custom scripts", String(requiredCount(asObject(reply, "custom scripts").count, "custom scripts"))]];
}

const GRANT_STATUS_TEXT: Record<string, string> = {
  uninitialized: "Not set up",
  verified: "Verified",
  tampered: "Hash mismatch: changed outside the daemon",
};

export function mapGrants(reply: unknown): SummaryRow[] {
  const status = asObject(reply, "grants").status;
  const label = typeof status === "string" ? GRANT_STATUS_TEXT[status] : undefined;
  if (!label) throw new Error("Invalid grants");
  return [["Standing grants", label]];
}

const FILE_POLICY_MODES: Record<string, string> = {
  specific: "Allowlist only",
  exclusions: "Exclusions only",
  full_access: "Full access",
};

export function mapFilePolicy(reply: unknown): SummaryRow[] {
  const raw = asObject(reply, "file policy");
  const mode = typeof raw.mode === "string" ? FILE_POLICY_MODES[raw.mode] : undefined;
  const list = (key: string, optional = false) => {
    const value = raw[key] ?? (optional ? [] : undefined);
    if (!Array.isArray(value)) throw new Error("Invalid file policy");
    return value.length;
  };
  if (!mode) throw new Error("Invalid file policy");
  return [
    ["File access mode", mode],
    ["Allowed roots", String(list("allowed_roots"))],
    ["Blocked paths", String(list("blocked_paths"))],
    ["Blocked globs", String(list("blocked_globs"))],
    ["Project exclusions", String(list("project_exclusions", true))],
  ];
}

export async function loadSafetyHostFeed(read = s4Json): Promise<SummaryRow[]> {
  const [timers, scripts, grants] = await Promise.all([
    read("GET", S4_ROUTES.hookTimers), read("GET", S4_ROUTES.customScripts), read("GET", S4_ROUTES.grants),
  ]);
  return [...mapHookTimers(timers), ...mapCustomScripts(scripts), ...mapGrants(grants)];
}

export async function loadFilePolicyFeed(read = s4Json): Promise<SummaryRow[]> {
  return mapFilePolicy(await read("GET", S4_ROUTES.filePolicy));
}

// ---- Token economics (/v1/token-economics) ----

export async function loadTokenEconomics(read = s4Json): Promise<Json> {
  return asObject(await read("GET", S4_ROUTES.tokenEconomics), "token economics");
}

// ---- Pro power: worktree sweeper (/v1/worktrees/prune) ----

export interface PruneSummary {
  lastRunMs: number | null;
  removedCount: number;
  skipped: number;
  skippedActive: number;
  dryRun: boolean;
  candidates: string[];
}

export function mapPruneSummary(reply: unknown): PruneSummary {
  const raw = asObject(reply, "prune summary");
  if (typeof raw.dry_run !== "boolean" || !Array.isArray(raw.candidates)) throw new Error("Invalid prune summary");
  const candidates = raw.candidates.map((id) => {
    const value = text(id);
    if (!value) throw new Error("Invalid prune summary");
    return value;
  });
  const skippedActive = requiredCount(raw.skipped_active, "prune summary");
  const skipped = ["skipped_dirty", "skipped_unpushed", "skipped_unknown"]
    .reduce((sum, key) => sum + requiredCount(raw[key], "prune summary"), skippedActive);
  return {
    lastRunMs: typeof raw.last_run_ms === "number" && raw.last_run_ms > 0 ? raw.last_run_ms : null,
    removedCount: requiredCount(raw.removed_count, "prune summary"),
    skipped,
    skippedActive,
    dryRun: raw.dry_run,
    candidates: [...new Set(candidates)].sort(),
  };
}

export function pruneCandidate(id: string): SweeperCandidate {
  return { id, label: `Idle worktree ${id}`, path: id, kind: "worktree", reclaimableGb: null, protected: false };
}

/// Disk space and cache sizes are not reported by the daemon, so they stay null (rendered Unknown).
export function sweeperTelemetry(summary: PruneSummary, nowMs: number): StorageSweeperTelemetry {
  return {
    diskFreeGb: null,
    staleMergedWorktreesCount: summary.candidates.length,
    idleBuildCacheGb: null,
    candidates: summary.candidates.map(pruneCandidate),
    asOfIso: new Date(summary.lastRunMs ?? nowMs).toISOString(),
  };
}

export async function pruneDryRun(read = s4Json): Promise<PruneSummary> {
  const summary = mapPruneSummary(await read("POST", S4_ROUTES.worktreesPrune, { dry_run: true }));
  if (!summary.dryRun) throw new Error("The daemon did not run the prune as a dry run.");
  return summary;
}

export async function loadSweeperTelemetry(read = s4Json, nowMs = Date.now()): Promise<StorageSweeperTelemetry> {
  return sweeperTelemetry(await pruneDryRun(read), nowMs);
}

/// No token-efficiency feed exists, so every figure reads Unknown instead of the panel's demo sample.
export const UNKNOWN_TOKEN_TELEMETRY: TokenEfficiencyTelemetry = {
  warmCacheHitPct: null,
  estimatedTokensSavedCompaction: null,
  estimatedTokensSavedLeanMcp: null,
  providers: [],
  asOfIso: null,
};

// ---- Visualizer and Orbit: fleet peers + delegate runs ----

export const FLEET_HUB_ID = "fleet-hub";
const FLEET_HUB_LABEL = "Fleet Watch";
const RUNNING_STATES: ReadonlySet<DaemonDelegateRun["state"]> = new Set(["starting", "working"]);

export interface FleetGraphFeed {
  peers: FleetPeersResponse["peers"];
  peersAvailable: boolean;
  delegates: readonly DaemonDelegateRun[];
}

function providerRuns(delegates: readonly DaemonDelegateRun[]): Map<string, { total: number; running: number }> {
  const byProvider = new Map<string, { total: number; running: number }>();
  for (const run of delegates) {
    const provider = text(run.provider);
    if (!provider) continue;
    const entry = byProvider.get(provider) ?? { total: 0, running: 0 };
    entry.total += 1;
    if (RUNNING_STATES.has(run.state)) entry.running += 1;
    byProvider.set(provider, entry);
  }
  return byProvider;
}

export function visualizerSeed(feed: FleetGraphFeed): VisualizerSeed {
  const peers = feed.peers.map((peer) => ({ id: `peer:${peer.host}`, label: peer.hostname || peer.host, group: "machine" }));
  const providers = [...providerRuns(feed.delegates).keys()].map((p) => ({ id: `provider:${p}`, label: p, group: "provider" }));
  const spokes = [...peers, ...providers];
  return {
    nodes: [{ id: FLEET_HUB_ID, label: FLEET_HUB_LABEL, group: "hub" }, ...spokes],
    edges: spokes.map((node) => ({ source: FLEET_HUB_ID, target: node.id })),
  };
}

/// Only the running-agent count is known; token rate, cache ratio, gate depth and burn mode stay unknown.
export function visualizerTelemetry(feed: FleetGraphFeed): VisualizerTelemetry {
  return { activeAgents: feed.delegates.filter((run) => RUNNING_STATES.has(run.state)).length };
}

export function orbitGraph(feed: FleetGraphFeed): { nodes: OrbitNode[]; routes: OrbitRoute[] } {
  const nodes: OrbitNode[] = [{ id: FLEET_HUB_ID, label: FLEET_HUB_LABEL, role: "hub", status: "active" }];
  const routes: OrbitRoute[] = [];
  for (const peer of feed.peers) {
    const id = `peer:${peer.host}`;
    nodes.push({
      id, label: peer.hostname || peer.host, role: "machine", status: peer.online ? "active" : "offline",
      subtitle: peer.os || null, lastSeen: peer.last_seen, detail: peer.is_self ? "This machine" : null,
    });
    routes.push({ id: `route:${id}`, from: FLEET_HUB_ID, to: id, state: peer.online ? "active" : "idle" });
  }
  for (const [provider, runs] of providerRuns(feed.delegates)) {
    const id = `provider:${provider}`;
    nodes.push({ id, label: provider, role: "provider", status: runs.running > 0 ? "active" : "standby", detail: `${runs.running} running of ${runs.total}` });
    routes.push({ id: `route:${id}`, from: FLEET_HUB_ID, to: id, state: runs.running > 0 ? "active" : "idle" });
  }
  return { nodes, routes };
}

/// Orbit has no daemon SSE topic, so the bridge polls the same feed and replays node and route states as events.
export const ORBIT_POLL_INTERVAL_MS = 15_000;

export interface PollTimers {
  setInterval: (fn: () => void, ms: number) => unknown;
  clearInterval: (handle: unknown) => void;
}
const DEFAULT_TIMERS: PollTimers = {
  setInterval: (fn, ms) => globalThis.setInterval(fn, ms),
  clearInterval: (handle) => globalThis.clearInterval(handle as ReturnType<typeof globalThis.setInterval>),
};

export function orbitEventsFor(feed: FleetGraphFeed, timestamp: string): OrbitSseEvent[] {
  const { nodes, routes } = orbitGraph(feed);
  return [
    ...nodes.map((node): OrbitSseEvent => ({ type: "node_status", nodeId: node.id, status: node.status, timestamp })),
    ...routes.map((route): OrbitSseEvent => ({ type: "route_state", routeId: route.id, routeState: route.state, timestamp })),
    { type: "heartbeat", timestamp },
  ];
}

/// Returns a stable `subscribeEvents` function. A failed poll emits nothing, so stale states are never refreshed
/// with invented values; the next successful poll catches up.
export function createOrbitPollBridge(load: () => Promise<FleetGraphFeed>, intervalMs = ORBIT_POLL_INTERVAL_MS, timers = DEFAULT_TIMERS) {
  return (listener: (event: OrbitSseEvent) => void) => {
    let stopped = false;
    const tick = () => {
      load().then((feed) => {
        if (!stopped) orbitEventsFor(feed, new Date().toISOString()).forEach(listener);
      }, () => undefined);
    };
    const handle = timers.setInterval(tick, intervalMs);
    return () => {
      stopped = true;
      timers.clearInterval(handle);
    };
  };
}

// ---- Project visualizer (/v1/projects + threads) ----

/// The most threads drawn around one project, so the orbit stays readable.
export const MAX_PROJECT_THREADS = 24;

export interface ProjectVisualizerFeed {
  name: string;
  orchestrator: string;
  threads: { id: string; title: string; status: "working" | "waiting" }[];
  queue: never[];
}

/// The newest daemon project with the live, unarchived threads. Threads carry no project id yet, so every live
/// thread is drawn; a thread with a running delegate is working, any other is waiting.
export function projectVisualizerFeed(
  projects: readonly CreatedProjectPayload[],
  threads: readonly DaemonThreadRecord[],
  delegates: readonly DaemonDelegateRun[],
): ProjectVisualizerFeed | null {
  const project = projects[0];
  if (!project) return null;
  const busy = new Set(delegates.filter((run) => RUNNING_STATES.has(run.state)).map((run) => run.parent_thread_id));
  return {
    name: project.name,
    orchestrator: project.orchestrator,
    threads: threads
      .filter((thread) => !thread.archived)
      .slice(0, MAX_PROJECT_THREADS)
      .map((thread) => ({ id: thread.id, title: thread.title, status: busy.has(thread.id) ? "working" : "waiting" })),
    queue: [],
  };
}
