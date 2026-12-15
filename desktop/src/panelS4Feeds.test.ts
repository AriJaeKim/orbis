import { describe, expect, it, vi } from "vitest";
import type { McpServerEntry } from "./components/agent-brain/agentBrainState";
import type { OrbitSseEvent } from "./components/orbit/types";
import type { DaemonDelegateRun, DaemonThreadRecord, FleetPeer } from "./daemonApi";
import {
  createOrbitPollBridge, FLEET_HUB_ID, loadSafetyHostFeed, mapFilePolicy, mapGrants, mapHookTimers, mapMcpInventory,
  mapPruneSummary, MAX_PROJECT_THREADS, mcpAddBody, mcpStatusesFor, orbitEventsFor, orbitGraph, projectVisualizerFeed,
  S4_ROUTES, sweeperTelemetry, visualizerSeed, visualizerTelemetry, type FleetGraphFeed, type PollTimers,
} from "./panelS4Feeds";

const mcp = (overrides: Partial<McpServerEntry>): McpServerEntry => ({
  id: "fs", name: "Files", category: "filesystem" as McpServerEntry["category"], transport: "stdio",
  endpoint: "npx", args: ["-y", "server-fs"], tools: [], enabled: true, ...overrides,
});

const peer = (overrides: Partial<FleetPeer>): FleetPeer => ({
  host: "h1", hostname: "desk", dns: null, dns_name: null, os: "windows", online: true, ip: null,
  tailscale_ips: [], last_seen: "2026-12-15T11:00:00Z", is_self: true, local_llms: [], ...overrides,
});

const delegate = (overrides: Partial<DaemonDelegateRun>): DaemonDelegateRun => ({
  id: "d1", parent_thread_id: "t1", provider: "claude", model: "opus", state: "working", updated_at: "2026-12-15T11:00:00Z",
  ...overrides,
});

const PRUNE = {
  last_run_ms: 1_700_000_000_000, removed_count: 0, skipped_active: 2, skipped_dirty: 1, skipped_unpushed: 0,
  skipped_unknown: 1, dry_run: true, candidates: ["wt-b", "wt-a", "wt-a"],
};

describe("MCP mappers", () => {
  it("collects server names configured for an apply target only", () => {
    const names = mapMcpInventory({ servers: [
      { target: "claude", name: "fs" }, { target: "antigravity", name: "web" }, { target: "codex", name: " " },
    ] });
    expect([...names]).toEqual(["fs"]);
    expect(() => mapMcpInventory({ servers: "nope" })).toThrow();
    expect(() => mapMcpInventory(null)).toThrow();
  });

  it("only reports statuses the daemon inventory backs", () => {
    const servers = [mcp({ id: "on" }), mcp({ id: "missing" }), mcp({ id: "off", enabled: false }), mcp({ id: "stale", enabled: false })];
    expect(mcpStatusesFor(servers, new Set(["on", "stale"]))).toEqual({ on: "standby", off: "disabled" });
  });

  it("builds an add body for an enabled stdio draft without credentials", () => {
    expect(mcpAddBody(mcp({ credentialRef: "keychain:x" }))).toEqual({
      name: "fs", command: "npx", args: ["-y", "server-fs"], env: {}, targets: ["claude", "codex"],
    });
    expect(mcpAddBody(mcp({ transport: "http" }))).toBeNull();
    expect(mcpAddBody(mcp({ enabled: false }))).toBeNull();
    expect(mcpAddBody(mcp({ id: "bad name" }))).toBeNull();
    expect(mcpAddBody(mcp({ endpoint: "  " }))).toBeNull();
  });
});

describe("safety mappers", () => {
  it("summarises hook timers, grants and the file policy, and rejects malformed replies", () => {
    expect(mapHookTimers({ counts: { total: 3, active: 1, paused: 1, completed: 0, failing: 1 } })[0][1])
      .toBe("3 total · 1 active · 1 paused · 1 failing");
    expect(() => mapHookTimers({ counts: { total: -1 } })).toThrow();
    expect(mapGrants({ status: "tampered" })[0][1]).toMatch(/mismatch/);
    expect(() => mapGrants({ status: "maybe" })).toThrow();
    const policy = mapFilePolicy({ mode: "specific", allowed_roots: ["a", "b"], blocked_paths: [], blocked_globs: ["*.env"] });
    expect(Object.fromEntries(policy)).toEqual({
      "File access mode": "Allowlist only", "Allowed roots": "2", "Blocked paths": "0", "Blocked globs": "1", "Project exclusions": "0",
    });
    expect(() => mapFilePolicy({ mode: "specific", allowed_roots: [] })).toThrow();
    expect(() => mapFilePolicy({ mode: "open", allowed_roots: [], blocked_paths: [], blocked_globs: [] })).toThrow();
  });

  it("reads the three safety routes and fails if any reply is malformed", async () => {
    const replies: Record<string, unknown> = {
      [S4_ROUTES.hookTimers]: { counts: { total: 0, active: 0, paused: 0, failing: 0 } },
      [S4_ROUTES.customScripts]: { count: 4 },
      [S4_ROUTES.grants]: { status: "verified" },
    };
    const read = vi.fn(async (_method: string, route: string) => replies[route] as Record<string, unknown>);
    const rows = await loadSafetyHostFeed(read);
    expect(rows.map(([label]) => label)).toEqual(["Hook timers", "Custom scripts", "Standing grants"]);
    expect(read.mock.calls.every(([method]) => method === "GET")).toBe(true);
    replies[S4_ROUTES.customScripts] = { count: "4" };
    await expect(loadSafetyHostFeed(read)).rejects.toThrow();
  });
});

describe("prune mappers", () => {
  it("dedupes and sorts candidates, sums the skips and keeps unknown sizes null", () => {
    const summary = mapPruneSummary(PRUNE);
    expect(summary.candidates).toEqual(["wt-a", "wt-b"]);
    expect(summary.skipped).toBe(4);
    expect(summary.skippedActive).toBe(2);
    const telemetry = sweeperTelemetry(summary, 0);
    expect(telemetry.diskFreeGb).toBeNull();
    expect(telemetry.idleBuildCacheGb).toBeNull();
    expect(telemetry.staleMergedWorktreesCount).toBe(2);
    expect(telemetry.candidates.every((item) => item.reclaimableGb === null && !item.protected)).toBe(true);
    expect(telemetry.asOfIso).toBe(new Date(PRUNE.last_run_ms).toISOString());
  });

  it("rejects malformed prune replies", () => {
    expect(() => mapPruneSummary({ ...PRUNE, dry_run: "yes" })).toThrow();
    expect(() => mapPruneSummary({ ...PRUNE, candidates: [""] })).toThrow();
    expect(() => mapPruneSummary({ ...PRUNE, skipped_dirty: undefined })).toThrow();
  });
});

describe("fleet graph mappers", () => {
  const feed: FleetGraphFeed = {
    peers: [peer({}), peer({ host: "h2", hostname: "", online: false, is_self: false })],
    peersAvailable: true,
    delegates: [delegate({}), delegate({ id: "d2", state: "completed" }), delegate({ id: "d3", provider: "codex", state: "failed" })],
  };

  it("builds a hub-and-spoke visualizer seed and reports only the running count", () => {
    const seed = visualizerSeed(feed);
    expect(seed.nodes.map((node) => node.id)).toEqual([FLEET_HUB_ID, "peer:h1", "peer:h2", "provider:claude", "provider:codex"]);
    expect(seed.nodes[2].label).toBe("h2");
    expect(seed.edges.every((edge) => edge.source === FLEET_HUB_ID)).toBe(true);
    expect(visualizerTelemetry(feed)).toEqual({ activeAgents: 1 });
  });

  it("maps machines and providers to orbit nodes and routes without inventing utilization", () => {
    const { nodes, routes } = orbitGraph(feed);
    const byId = Object.fromEntries(nodes.map((node) => [node.id, node]));
    expect(byId["peer:h2"].status).toBe("offline");
    expect(byId["provider:claude"].status).toBe("active");
    expect(byId["provider:codex"].status).toBe("standby");
    expect(nodes.every((node) => node.utilizationPct === undefined)).toBe(true);
    expect(routes.find((route) => route.to === "peer:h2")?.state).toBe("idle");
  });

  it("replays node and route states as events, ending with a heartbeat", () => {
    const events = orbitEventsFor(feed, "2026-12-15T12:00:00Z");
    expect(events[events.length - 1]?.type).toBe("heartbeat");
    expect(events.filter((event) => event.type === "node_status")).toHaveLength(5);
    expect(events.filter((event) => event.type === "route_state")).toHaveLength(4);
  });

  it("polls on a stable subscription, skips failed polls and stops on unsubscribe", async () => {
    const poll = { tick: () => undefined as void };
    const timers: PollTimers = { setInterval: vi.fn((fn: () => void) => { poll.tick = fn; return 7; }), clearInterval: vi.fn() };
    const load = vi.fn<() => Promise<FleetGraphFeed>>().mockRejectedValueOnce(new Error("offline")).mockResolvedValue(feed);
    const subscribe = createOrbitPollBridge(load, 1000, timers);
    const events: OrbitSseEvent[] = [];
    const stop = subscribe((event) => events.push(event));
    poll.tick();
    await Promise.resolve();
    await Promise.resolve();
    expect(events).toHaveLength(0);
    poll.tick();
    await vi.waitFor(() => expect(events.length).toBeGreaterThan(0));
    stop();
    expect(timers.clearInterval).toHaveBeenCalledWith(7);
    const before = events.length;
    poll.tick();
    await Promise.resolve();
    await Promise.resolve();
    expect(events).toHaveLength(before);
  });
});

describe("projectVisualizerFeed", () => {
  const thread = (id: string, archived = false): DaemonThreadRecord => ({
    id, title: `Thread ${id}`, provider: "claude", model: "opus", created_at: "", updated_at: "", messages: [], archived,
  });
  const project = { id: "p1", name: "Launch", goal: "", priority: "", orchestrator: "claude" } as never;

  it("draws open threads around the newest project and marks busy ones as working", () => {
    const feed = projectVisualizerFeed([project], [thread("t1"), thread("t2"), thread("t3", true)], [delegate({ parent_thread_id: "t2" })]);
    expect(feed?.name).toBe("Launch");
    expect(feed?.threads).toEqual([
      { id: "t1", title: "Thread t1", status: "waiting" },
      { id: "t2", title: "Thread t2", status: "working" },
    ]);
    expect(feed?.queue).toEqual([]);
  });

  it("returns null without a project and caps the thread count", () => {
    expect(projectVisualizerFeed([], [thread("t1")], [])).toBeNull();
    const many = Array.from({ length: MAX_PROJECT_THREADS + 5 }, (_, i) => thread(`t${i}`));
    expect(projectVisualizerFeed([project], many, [])?.threads).toHaveLength(MAX_PROJECT_THREADS);
  });
});
