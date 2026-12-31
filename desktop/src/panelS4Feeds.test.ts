import { beforeEach, describe, expect, it, vi } from "vitest";
import type { McpServerEntry } from "./components/agent-brain/agentBrainState";
import type { DaemonDelegateRun, DaemonThreadSummary, FleetPeer } from "./daemonApi";
import { loadProjectVisualizer } from "./panelS4Actions";
import {
  FLEET_HUB_ID, loadProjectThreadSummaries, loadSafetyHostFeed, mapFilePolicy, mapGrants, mapHookTimers, mapMcpInventory,
  mapPruneSummary, MAX_PROJECT_THREADS, mcpAddBody, mcpStatusesFor, orbitGraph, projectVisualizerFeed,
  S4_ROUTES, sweeperTelemetry, visualizerSeed, visualizerTelemetry, type FleetGraphFeed,
} from "./panelS4Feeds";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }));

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
  it("requires transport evidence for both targets and no target errors", () => {
    const claude = { name: "fs", transport: "stdio", target: "claude" };
    const codex = { ...claude, target: "codex" };
    const statuses = (servers: unknown[], errors: unknown[] = []) =>
      mcpStatusesFor([mcp({}), mcp({ id: "off", enabled: false })], mapMcpInventory({ servers, errors }));
    expect(statuses([claude, codex], [{ target: "antigravity" }])).toEqual({ fs: "standby", off: "disabled" });
    expect(statuses([claude, codex], [{ target: "claude" }])).toEqual({});
    for (const incomplete of [[claude], [codex], [claude, { ...codex, transport: "remote" }],
      [claude, { ...codex, transport: undefined }], [claude, codex, codex]]) {
      expect(statuses(incomplete)).toEqual({ off: "disabled" });
    }
    expect(() => mapMcpInventory({ servers: [claude, codex] })).toThrow();
    expect(() => mapMcpInventory({ servers: "nope", errors: [] })).toThrow();
    expect(() => mapMcpInventory(null)).toThrow();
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

  it("reads the safety routes and fails if any reply is malformed", async () => {
    const replies: Record<string, unknown> = {
      [S4_ROUTES.hookTimers]: { counts: { total: 0, active: 0, paused: 0, failing: 0 } },
      [S4_ROUTES.customScripts]: { count: 4 },
      [S4_ROUTES.customScriptsConfig]: { allowed_dirs: ["demo"] },
      [S4_ROUTES.grants]: { status: "verified" },
    };
    const read = vi.fn(async (_method: string, route: string) => replies[route] as Record<string, unknown>);
    const rows = await loadSafetyHostFeed(read);
    expect(rows.map(([label]) => label)).toEqual(["Hook timers", "Custom scripts", "Allowed script directories", "Standing grants"]);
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
    expect(telemetry.staleMergedWorktreesCount).toBeNull();
    expect(telemetry.idleWorktreesCount).toBe(2);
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

});

describe("projectVisualizerFeed", () => {
  const thread = (id: string, archived = false): DaemonThreadSummary => ({
    id, project_id: "p1", title: `Thread ${id}`, provider: "claude", model: "opus", created_at: "", updated_at: "",
    message_count: null, pinned: false, starred: false, archived,
  });
  const project = { id: "p1", name: "Launch", goal: "", priority: "p2", orchestrator: "claude" } as const;
  const read = vi.fn();
  beforeEach(() => {
    read.mockReset();
    invoke.mockReset().mockImplementation(async (command, args) => {
      if (command === "daemon_list_projects") return { projects: [project] };
      if (command === "daemon_list_delegates") return [delegate({})];
      if (command === "daemon_list_thread_summaries") return read(args.cursor);
      throw new Error(`Unexpected daemon command: ${command}`);
    });
  });

  it("reads all summary pages before applying the project filter and display cap", async () => {
    const unrelated = Array.from({ length: MAX_PROJECT_THREADS }, (_, i) => ({ ...thread(`other-${i}`), project_id: "p2" }));
    const archived = thread("old", true);
    const active = { ...thread("t1"), pinned: true, starred: true, role: "main" };
    const empty = { ...thread("t2"), message_count: 0 };
    read.mockResolvedValueOnce({ schema_version: 1, threads: unrelated, next_cursor: "page_2", has_more: true })
      .mockResolvedValueOnce({ schema_version: 1, threads: [archived, active], next_cursor: "last", has_more: true })
      .mockResolvedValueOnce({ schema_version: 1, threads: [empty], next_cursor: null, has_more: false });

    const feed = await loadProjectVisualizer();
    expect(read.mock.calls).toEqual([[null], ["page_2"], ["last"]]);
    expect(invoke.mock.calls.map(([command]) => command)).not.toContain("daemon_list_threads");
    expect(feed?.threads).toEqual([
      { id: "t1", title: "Thread t1", status: "working" },
      { id: "t2", title: "Thread t2", status: "waiting" },
    ]);
  });

  it("retains metadata and distinguishes an unknown message count from zero", async () => {
    const first = { ...thread("first"), pinned: true, starred: true, role: "main" };
    const second = { ...thread("second"), message_count: 0, project_id: null };
    read.mockResolvedValueOnce({ schema_version: 1, threads: [
      first, { id: "t3:child", source: "t3", parent_thread_id: "t3:root", title: "Child", updated_at: 1, model: null, provider: null },
    ], next_cursor: "more", has_more: true })
      .mockResolvedValueOnce({ schema_version: 1, threads: [second], next_cursor: null, has_more: false });
    await expect(loadProjectThreadSummaries()).resolves.toStrictEqual([first, second]);
  });

  it.each([null, "", "  ", "bad/cursor", 42, undefined])("rejects a malformed continuation cursor %j", async (cursor) => {
    read.mockResolvedValueOnce({ schema_version: 1, threads: [thread("t1")], next_cursor: cursor, has_more: true });
    await expect(loadProjectThreadSummaries()).rejects.toThrow();
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("rejects a cursor cycle before requesting the same page again", async () => {
    for (const [i, next_cursor] of ["a", "b", "a"].entries()) {
      read.mockResolvedValueOnce({ schema_version: 1, threads: [thread(`t${i}`)], next_cursor, has_more: true });
    }
    await expect(loadProjectThreadSummaries()).rejects.toThrow();
    expect(read).toHaveBeenCalledTimes(3);
  });

  it("rejects an inconsistent terminal page", async () => {
    read.mockResolvedValueOnce({ schema_version: 1, threads: [], next_cursor: "unexpected", has_more: false });
    await expect(loadProjectThreadSummaries()).rejects.toThrow();
  });

  it("surfaces a later page error without returning partial data or requesting full threads", async () => {
    read.mockResolvedValueOnce({ schema_version: 1, threads: [thread("first")], next_cursor: "next", has_more: true })
      .mockRejectedValueOnce(new Error("summary page unavailable"));
    await expect(loadProjectVisualizer()).rejects.toThrow("summary page unavailable");
    expect(invoke.mock.calls.map(([command]) => command)).not.toContain("daemon_list_threads");
  });

  it("draws open threads around the newest project and marks busy ones as working", () => {
    const feed = projectVisualizerFeed([{ ...project, id: "older", name: "Old" }, project], [thread("t1"), thread("t2"), thread("t3", true)], [delegate({ parent_thread_id: "t2" })]);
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
    const unrelated = many.map((item) => ({ ...item, project_id: "p2" }));
    const feed = projectVisualizerFeed([project], [...unrelated, { ...thread("none"), project_id: undefined }, ...many], []);
    expect(feed?.threads).toHaveLength(MAX_PROJECT_THREADS);
    expect(feed?.threads[0]?.id).toBe("t0");
    expect(projectVisualizerFeed([project], unrelated, [])?.threads).toEqual([]);
  });
});
