import { describe, expect, it } from "vitest";
import { DEMO_SNAPSHOT } from "./demo";
import {
  DATA_SOURCE_NODE_ID, HEALTH_NODE_ID, KIND_ORDER, NODE_H, NODE_W, PACING_NODE_ID, WATCHER_NODE_ID, buildFleetGraph,
  edgePath, findNode, layoutGraph, nodeKeyTarget, nodeNeighbors, providerNodeId, type FleetGraph,
} from "./fleetGraph";
import type { DashboardSnapshot } from "./types";

const LIVE = { kind: "live" as const, reason: null };

function unknownSnapshot(): DashboardSnapshot {
  return {
    ...DEMO_SNAPSHOT,
    watcher: "unknown",
    health: "unknown",
    snapshot_age_s: null,
    weekly_pct: null,
    weekly_elapsed_pct: null,
    weekly_left_m: null,
    session_pct: null,
    reset: null,
    meters: [{ name: "Mystery", source: "mystery", five_hour: null, week: null, resets_at: null, as_of: null, live: true, note: null }],
  };
}

function allText(graph: FleetGraph): string[] {
  return graph.nodes.flatMap((n) => [n.metric, ...n.details.map((d) => d.value)]);
}

describe("buildFleetGraph topology", () => {
  const graph = buildFleetGraph(DEMO_SNAPSHOT, LIVE);

  it("is empty without a snapshot", () => {
    expect(buildFleetGraph(null, LIVE)).toEqual({ nodes: [], edges: [] });
    expect(buildFleetGraph(null, null).nodes).toHaveLength(0);
  });

  it("derives provider, pacing, watcher and source nodes in layer order", () => {
    expect(graph.nodes.map((n) => n.id)).toEqual([
      providerNodeId("claude"), providerNodeId("codex"), PACING_NODE_ID, WATCHER_NODE_ID, HEALTH_NODE_ID, DATA_SOURCE_NODE_ID,
    ]);
    expect(graph.nodes.map((n) => n.kind)).toEqual(["provider", "provider", "pacing", "watcher", "source", "source"]);
  });

  it("links providers -> pacing -> watcher -> health and data source", () => {
    expect(graph.edges).toEqual([
      { from: "provider:claude", to: PACING_NODE_ID, label: "meters" },
      { from: "provider:codex", to: PACING_NODE_ID, label: "meters" },
      { from: PACING_NODE_ID, to: WATCHER_NODE_ID, label: "paced by" },
      { from: WATCHER_NODE_ID, to: HEALTH_NODE_ID, label: "reports" },
      { from: WATCHER_NODE_ID, to: DATA_SOURCE_NODE_ID, label: "publishes" },
    ]);
  });

  it("is deterministic for the same input", () => {
    expect(buildFleetGraph(DEMO_SNAPSHOT, LIVE)).toEqual(graph);
    expect(layoutGraph(graph)).toEqual(layoutGraph(buildFleetGraph(DEMO_SNAPSHOT, LIVE)));
  });

  it("maps status: on-pace ok, over-pace warn, at cap bad", () => {
    expect(findNode(graph, "provider:claude")?.status).toBe("ok");
    expect(findNode(graph, "provider:codex")?.status).toBe("warn");
    expect(findNode(graph, "provider:claude")?.metric).toBe("38% weekly");
    const capped = buildFleetGraph({ ...DEMO_SNAPSHOT, meters: [{ ...DEMO_SNAPSHOT.meters[0], five_hour: 100 }] }, LIVE);
    expect(findNode(capped, "provider:claude")?.status).toBe("bad");
    expect(findNode(graph, PACING_NODE_ID)).toMatchObject({ status: "ok", metric: "On pace" });
    expect(findNode(graph, WATCHER_NODE_ID)).toMatchObject({ status: "ok", metric: "Running" });
    expect(findNode(graph, HEALTH_NODE_ID)).toMatchObject({ status: "ok", metric: "Running" });
    expect(findNode(graph, DATA_SOURCE_NODE_ID)).toMatchObject({ status: "ok", metric: "Live API" });
  });

  it("flags a stopped watcher, stale health and a snapshot fallback", () => {
    const g = buildFleetGraph({ ...DEMO_SNAPSHOT, watcher: "not_running", health: "stale" }, { kind: "snapshot", reason: "Live API failed." });
    expect(findNode(g, WATCHER_NODE_ID)).toMatchObject({ status: "bad", metric: "Not running" });
    expect(findNode(g, HEALTH_NODE_ID)?.status).toBe("bad");
    expect(findNode(g, DATA_SOURCE_NODE_ID)?.status).toBe("warn");
    expect(findNode(g, DATA_SOURCE_NODE_ID)?.details).toContainEqual({ label: "Reason", value: "Live API failed." });
  });

  it("keeps the fixed nodes when there are no meters", () => {
    const g = buildFleetGraph({ ...DEMO_SNAPSHOT, meters: [] }, LIVE);
    expect(g.nodes.map((n) => n.kind)).toEqual(["pacing", "watcher", "source", "source"]);
    expect(g.edges.every((e) => e.label !== "meters")).toBe(true);
  });
});

describe("unknown metrics fail closed", () => {
  const graph = buildFleetGraph(unknownSnapshot(), null);

  it("renders unknown values as ? or Unavailable, never 0 or 0%", () => {
    const text = allText(graph);
    for (const t of text) {
      expect(t).not.toMatch(/(^|\D)0(\.0)?(%|M)?($|\s)/);
    }
    expect(findNode(graph, "provider:mystery")).toMatchObject({ status: "unknown", metric: "? weekly" });
    expect(findNode(graph, PACING_NODE_ID)).toMatchObject({ status: "unknown", metric: "Pace unknown" });
    expect(findNode(graph, PACING_NODE_ID)?.details.map((d) => d.value)).toEqual(["?", "?", "?", "?", "?"]);
    expect(findNode(graph, WATCHER_NODE_ID)).toMatchObject({ status: "unknown", metric: "Unavailable" });
    expect(findNode(graph, HEALTH_NODE_ID)).toMatchObject({ status: "unknown", metric: "Unavailable" });
    expect(findNode(graph, DATA_SOURCE_NODE_ID)).toMatchObject({ status: "unknown", metric: "Unavailable" });
  });

  it("shows a real zero as 0%, so only unknown becomes ?", () => {
    const g = buildFleetGraph({ ...DEMO_SNAPSHOT, meters: [{ ...DEMO_SNAPSHOT.meters[0], week: 0 }] }, LIVE);
    expect(findNode(g, "provider:claude")?.metric).toBe("0% weekly");
  });

  it("marks a not-live meter with no values unknown and one with values warn", () => {
    const row = { ...DEMO_SNAPSHOT.meters[0], live: false };
    expect(findNode(buildFleetGraph({ ...DEMO_SNAPSHOT, meters: [row] }, LIVE), "provider:claude")?.status).toBe("warn");
    const blank = { ...row, week: null, five_hour: null };
    expect(findNode(buildFleetGraph({ ...DEMO_SNAPSHOT, meters: [blank] }, LIVE), "provider:claude")?.status).toBe("unknown");
  });
});

describe("nodeNeighbors backlinks", () => {
  const graph = buildFleetGraph(DEMO_SNAPSHOT, LIVE);
  const ids = (xs: { node: { id: string } }[]) => xs.map((x) => x.node.id);

  it("lists incoming providers and the outgoing watcher for pacing", () => {
    const n = nodeNeighbors(graph, PACING_NODE_ID);
    expect(ids(n.incoming)).toEqual(["provider:claude", "provider:codex"]);
    expect(ids(n.outgoing)).toEqual([WATCHER_NODE_ID]);
    expect(n.outgoing[0].label).toBe("paced by");
  });

  it("gives leaves only one direction", () => {
    expect(nodeNeighbors(graph, "provider:claude").incoming).toEqual([]);
    expect(ids(nodeNeighbors(graph, HEALTH_NODE_ID).incoming)).toEqual([WATCHER_NODE_ID]);
    expect(nodeNeighbors(graph, HEALTH_NODE_ID).outgoing).toEqual([]);
    expect(ids(nodeNeighbors(graph, WATCHER_NODE_ID).outgoing)).toEqual([HEALTH_NODE_ID, DATA_SOURCE_NODE_ID]);
  });

  it("is empty for an unknown id", () => {
    expect(nodeNeighbors(graph, "nope")).toEqual({ incoming: [], outgoing: [] });
  });
});

describe("layered layout", () => {
  const graph = buildFleetGraph(DEMO_SNAPSHOT, LIVE);
  const layout = layoutGraph(graph);

  it("puts each kind in its own column, left to right", () => {
    for (const p of layout.placed) expect(p.col).toBe(KIND_ORDER.indexOf(p.node.kind));
    const xs = layout.columns.map((c) => c.x);
    expect([...xs].sort((a, b) => a - b)).toEqual(xs);
  });

  it("never overlaps nodes and keeps them inside the canvas", () => {
    for (const a of layout.placed) {
      expect(a.x + NODE_W).toBeLessThanOrEqual(layout.width);
      expect(a.y + NODE_H).toBeLessThanOrEqual(layout.height);
      for (const b of layout.placed) {
        if (a === b || a.col !== b.col) continue;
        expect(Math.abs(a.y - b.y)).toBeGreaterThanOrEqual(NODE_H);
      }
    }
  });

  it("draws edges from the right edge of the source to the left edge of the target", () => {
    const [a, b] = layout.placed;
    expect(edgePath(a, layout.placed[2])).toMatch(new RegExp(`^M ${a.x + NODE_W} `));
    expect(b).toBeDefined();
  });

  it("moves keyboard focus within and across columns", () => {
    expect(nodeKeyTarget(layout, "provider:claude", "ArrowDown")).toBe("provider:codex");
    expect(nodeKeyTarget(layout, "provider:codex", "ArrowDown")).toBeNull();
    expect(nodeKeyTarget(layout, "provider:codex", "ArrowUp")).toBe("provider:claude");
    expect(nodeKeyTarget(layout, "provider:claude", "ArrowRight")).toBe(PACING_NODE_ID);
    expect(nodeKeyTarget(layout, PACING_NODE_ID, "ArrowLeft")).toBe("provider:claude");
    expect(nodeKeyTarget(layout, WATCHER_NODE_ID, "ArrowRight")).toBe(HEALTH_NODE_ID);
    expect(nodeKeyTarget(layout, DATA_SOURCE_NODE_ID, "ArrowRight")).toBeNull();
    expect(nodeKeyTarget(layout, DATA_SOURCE_NODE_ID, "ArrowLeft")).toBe(WATCHER_NODE_ID);
    expect(nodeKeyTarget(layout, WATCHER_NODE_ID, "Home")).toBe("provider:claude");
    expect(nodeKeyTarget(layout, "provider:claude", "End")).toBe(DATA_SOURCE_NODE_ID);
    expect(nodeKeyTarget(layout, "provider:claude", "x")).toBeNull();
    expect(nodeKeyTarget(layout, "missing", "ArrowDown")).toBeNull();
  });

  it("skips an empty provider column", () => {
    const l = layoutGraph(buildFleetGraph({ ...DEMO_SNAPSHOT, meters: [] }, LIVE));
    expect(nodeKeyTarget(l, PACING_NODE_ID, "ArrowLeft")).toBeNull();
    expect(nodeKeyTarget(l, PACING_NODE_ID, "Home")).toBe(PACING_NODE_ID);
  });
});
