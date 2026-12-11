import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { OrbisFlowchartView } from "./OrbisFlowchartView";
import {
  buildOrbisFlowGraph, diffOrbisFlowGraphs, initialOrbisFlowState, orbisFlowchartReducer,
  selectEdgeTone, selectFlowLanes, selectNodeTone, selectOrbisDependencyOff, selectPrNextGates,
} from "./orbisFlowchartState";
import type { OrbisFlowAction, OrbisFlowSnapshot, OrbisFlowState } from "./orbisFlowchartState";

const interaction = vi.hoisted(() => ({
  state: undefined as OrbisFlowState | undefined,
  controls: new Map<string, { onClick?: () => void; onChange?: (event: { target: { value: string } }) => void }>(),
}));

// Desktop tests run in Node. Capture the rendered handlers and feed their
// reducer updates through the next real React render without adding a DOM dependency.
vi.mock("react", async (importOriginal) => ({
  ...await importOriginal<typeof import("react")>(),
  useReducer(reducer: typeof orbisFlowchartReducer, initial: OrbisFlowState) {
    return [interaction.state ?? initial, (action: OrbisFlowAction) => {
      interaction.state = reducer(interaction.state ?? initial, action);
    }];
  },
}));

vi.mock("react/jsx-dev-runtime", async (importOriginal) => {
  const runtime = await importOriginal<typeof import("react/jsx-dev-runtime")>();
  return {
    ...runtime,
    jsxDEV: (...args: Parameters<typeof runtime.jsxDEV>) => {
      const [type, rawProps] = args;
      if (type === "button" || type === "input" || type === "select") {
        const props = rawProps as {
          "aria-label"?: string;
          "data-flow-anchor"?: string;
          children?: unknown;
          onClick?: () => void;
          onChange?: (event: { target: { value: string } }) => void;
        };
        const key = props["aria-label"] ?? props["data-flow-anchor"] ?? props.children;
        if (typeof key === "string") interaction.controls.set(key, props);
      }
      return runtime.jsxDEV(...args);
    },
  };
});

const head = "a".repeat(40);
const differentHead = "a".repeat(39) + "b";
const snapshot: OrbisFlowSnapshot = {
  generated_at: "snapshot-1",
  backlog: {
    queued: [{ id: "todo", title: "Plan release", owner: "codex" }, { id: "unowned", title: "Triage backlog" }],
    staged_branches: [{ branch: "feat/release", owner: "codex" }, { branch: "work/local", subject: "Local draft" }],
  },
  services: { work_router: { role: "router", up: true }, unrelated: { up: true } },
  providers: { codex: { ok: true, status: "ready", session_pct: 0, weekly_pct: 12 } },
  open_prs: {
    items: [{ number: 7, title: "Release flow", headRefName: "feat/release", headRefOid: head, isDraft: true,
      mergeable: "CONFLICTING", url: "https://example.test/pull/7" }],
  },
  gate_queue: {
    queued: [
      { id: "exact", pr: 7, head, provider: "codex", slot: "CORE", blocked: true },
      { id: "different", pr: 7, head: differentHead },
      { id: "short", pr: 7, head: head.slice(0, 7) },
      { id: "wrong-pr", pr: 8, head },
    ],
    recent_completed: [{ id: "prior", pr: 7, state: "passed" }],
  },
  team_gate: { pools: [{ name: "Pool", state: "held" }] },
};

const dependencies = (enabled = true, alternate = false, root = true) => [
  { id: "fw-daemon", enabled: root, neighbors: alternate ? ["relay", "backup"] : ["relay"] },
  { id: "relay", enabled, neighbors: ["codex"] },
  { id: "backup", enabled: true, neighbors: ["codex"] },
  { id: "codex", enabled: true, neighbors: ["relay", "fw-daemon"] },
];

function render(data: OrbisFlowSnapshot | null = snapshot, dependencyNodes = dependencies(), isDemo = false) {
  interaction.controls.clear();
  return renderToStaticMarkup(<OrbisFlowchartView snapshot={data} dependencyNodes={dependencyNodes} isDemo={isDemo} />);
}

function click(label: string) {
  const handler = interaction.controls.get(label)?.onClick;
  expect(handler, label).toBeTypeOf("function");
  handler?.();
}

function change(label: string, value: string) {
  const handler = interaction.controls.get(label)?.onChange;
  expect(handler, label).toBeTypeOf("function");
  handler?.({ target: { value } });
}

beforeEach(() => { interaction.state = undefined; });

describe("Orbis PM Flowchart", () => {
  it("groups real records into five lanes and only links matching full heads and PRs", () => {
    const graph = buildOrbisFlowGraph(snapshot);
    expect(Object.values(graph.lanes).map((lane) => lane.length)).toEqual([2, 3, 2, 5, 0]);
    expect(graph.edges.map((edge) => edge.kind)).toEqual(["intake-route", "route-work", "work-gate"]);
    expect(graph.edges[2].to.raw.id).toBe("exact");
    const html = render();
    expect(html).toContain("Review &amp; CORE Gate");
    expect(html).toContain("1 PRs · 1 staged");
    expect(html).toContain("4 active");
    expect(html).toContain("Not reported");
    for (const badge of ["draft", "conflict", "blocked", "unassigned"]) expect(html).toContain(">" + badge + "<");
  });

  it("cascades off through a disabled parent or root and preserves an alternate enabled path", () => {
    expect(selectOrbisDependencyOff(dependencies(false)).get("relay")).toBe("OFF (MANUAL)");
    expect(selectOrbisDependencyOff(dependencies(false)).get("codex")).toBe("OFF (DEPENDENCY)");
    expect(selectOrbisDependencyOff(dependencies(false, true)).has("codex")).toBe(false);
    expect(selectOrbisDependencyOff(dependencies(true, true, false)).get("codex")).toBe("OFF (DEPENDENCY)");
    expect(render(snapshot, dependencies(true, true, false))).toContain("OFF (DEPENDENCY)");
    expect(render(snapshot, dependencies(false, true))).not.toContain("OFF (DEPENDENCY)");
  });

  it("opens the inspector through the PR button and closes through its control", () => {
    expect(render()).not.toContain("Raw fields");
    const pr = buildOrbisFlowGraph(snapshot).lanes.work.find((node) => node.source === "open_prs")!;
    click(pr.id);
    const html = render();
    expect(html).toContain("<dialog");
    expect(html).toContain("SHA · " + head);
    expect(html).toContain("Source · open_prs");
    expect(html).toContain("https://example.test/pull/7");
    expect(html).toContain("Recent gate history for this PR");
    expect(html).toContain("Provider codex · ok true · status ready");
    click("Close");
    expect(render()).not.toContain("<dialog");
  });

  it("updates zoom and reset, then combines search with the blocker and off filters", () => {
    expect(render()).toContain(">100%</output>");
    click("Zoom in");
    expect(render()).toContain(">125%</output>");
    click("Zoom out");
    expect(render()).toContain(">100%</output>");
    click("Zoom out");
    expect(render()).toContain(">75%</output>");
    click("Reset view");
    expect(render()).toContain(">100%</output>");
    change("Search flowchart", "release");
    expect(render()).not.toContain("Local draft");
    change("Filter nodes", "blockers");
    const blocked = render();
    expect(blocked).toContain("Release flow");
    expect(blocked).not.toContain("Plan release");
    change("Filter nodes", "off");
    expect(render(snapshot, dependencies(false))).toContain("OFF (DEPENDENCY)");
    expect(render()).toContain("No matching nodes");
  });

  it("keeps unavailable values distinct from reported zero, including in the inspector", () => {
    expect(render(null)).toContain("Snapshot unavailable");
    expect(render({})).toContain("No routing or provider data reported");
    expect(buildOrbisFlowGraph({}).mergedCount).toBeNull();
    expect(buildOrbisFlowGraph({ merged: [] }).mergedCount).toBe(0);
    const unknown = { providers: { codex: { ok: false, status: "unknown", session_pct: 0, weekly_pct: 0 } } };
    const html = render(unknown, [], true);
    expect(html).toContain("Demo data");
    expect(html).toContain("Session unknown · Weekly unknown");
    expect(html).not.toContain("Session 0%");
    expect(html).not.toContain("Weekly 0%");
    click(buildOrbisFlowGraph(unknown).lanes.routing[0].id);
    expect(render(unknown)).toContain("&quot;session_pct&quot;: &quot;unknown&quot;");
    expect(render(snapshot)).toContain("Session 0% · Weekly 12%");
  });

  it("emits forward and reverse pulses only on changed polls", () => {
    const prior = buildOrbisFlowGraph({ ...snapshot, gate_queue: {} });
    const active = buildOrbisFlowGraph({ ...snapshot, generated_at: "snapshot-2" });
    expect(diffOrbisFlowGraphs(null, active)).toEqual([]);
    expect(diffOrbisFlowGraphs(buildOrbisFlowGraph(snapshot), active)).toEqual([]);
    expect(diffOrbisFlowGraphs(prior, active).map((pulse) => pulse.direction)).toEqual(["forward"]);
    const rerun = buildOrbisFlowGraph({
      ...snapshot,
      generated_at: "snapshot-3",
      gate_queue: { recent_completed: [{ id: "exact", pr: 7, head_short: head.slice(0, 7), state: "failed" }] },
    });
    expect(diffOrbisFlowGraphs(active, rerun)).toMatchObject([{ direction: "reverse", from: "gate" }]);
  });

  it("colors nodes and wires by status, never reading unknown as healthy or off", () => {
    const graph = buildOrbisFlowGraph(snapshot);
    const none = selectOrbisDependencyOff([]);
    const tones = (off = none) => graph.edges.map((edge) => selectEdgeTone(edge, off));
    expect(tones()).toEqual(["route", "hold", "hold"]);
    expect(selectNodeTone(graph.providers.get("codex")!, none)).toBe("active");
    expect(selectNodeTone(buildOrbisFlowGraph({ providers: { codex: { ok: false, status: "unknown" } } })
      .providers.get("codex")!, none)).toBe("unknown");
    expect(tones(selectOrbisDependencyOff(dependencies(true, true, false)))).toEqual(["off", "off", "off"]);
    const html = render(snapshot, dependencies(true, true, false));
    expect(html).toContain('data-tone="off"');
    expect(html).toContain('data-tone="hold"');
  });

  it("maps unknown endpoints, prototype-key statuses and the shipped terminal to unknown", () => {
    const none = selectOrbisDependencyOff([]);
    const node = (status: string) => ({ ...buildOrbisFlowGraph({ providers: { codex: { ok: true, status: "ready" } } })
      .providers.get("codex")!, status });
    for (const key of ["constructor", "__proto__", "toString", "hasOwnProperty"]) {
      expect(selectNodeTone(node(key), none)).toBe("unknown");
    }
    const edge = (from: string, to: string) => ({ kind: "work-gate" as const, from: node(from), to: node(to) });
    expect(selectEdgeTone(edge("unknown", "ready"), none)).toBe("unknown");
    expect(selectEdgeTone(edge("ready", "unknown"), none)).toBe("unknown");
    expect(selectEdgeTone(edge("ready", "ready"), none)).toBe("active");
    expect(render({ generated_at: "s" })).toMatch(/orbis-flow-terminal"[^>]*data-tone="unknown"/);
    expect(render({ ...snapshot, merged_recent: { items: [{ number: 9, headRefOid: head }] } }))
      .toMatch(/orbis-flow-terminal"[^>]*data-tone="active"/);
  });

  it("caps each lane and only expands the lane requested by its control", () => {
    const graph = buildOrbisFlowGraph({ backlog: { queued: Array.from({ length: 22 }, (_, id) => ({ id, title: "Task " + id })) } });
    const off = selectOrbisDependencyOff([]);
    const capped = selectFlowLanes(graph, initialOrbisFlowState, off);
    expect(capped[0].visible).toHaveLength(20);
    const expanded = orbisFlowchartReducer(initialOrbisFlowState, { type: "expand", lane: "intake" });
    expect(selectFlowLanes(graph, expanded, off)[0].visible).toHaveLength(22);
  });

  it("shows Queue #21 current-head CORE gate in PR inspector even behind the 20-card lane cap and opens it in one action", () => {
    const fillerHead = "b".repeat(40);
    const queued = [
      ...Array.from({ length: 20 }, (_, idx) => ({
        id: "filler-" + idx, pr: 100 + idx, head: fillerHead, slot: "CORE",
      })),
      { id: "target-21", pr: 7, head, slot: "CORE" },
    ];
    const cappedSnapshot: OrbisFlowSnapshot = {
      ...snapshot,
      gate_queue: { queued },
    };
    const graph = buildOrbisFlowGraph(cappedSnapshot);
    const pr = graph.lanes.work.find((node) => node.source === "open_prs")!;
    const canvasHtml = render(cappedSnapshot);
    expect(canvasHtml).not.toContain("Queue #21");
    expect(selectPrNextGates(graph, pr).map((gate) => gate.queuePosition)).toEqual([21]);

    click(pr.id);
    const prInspectorHtml = render(cappedSnapshot);
    expect(prInspectorHtml).toContain("Next CORE gate");
    expect(prInspectorHtml).toContain("CORE gate · PR #7");
    expect(prInspectorHtml).toContain("Queue #21");

    click("Open CORE gate · PR #7 (queued, Queue #21, CORE)");
    const gateInspectorHtml = render(cappedSnapshot);
    expect(gateInspectorHtml).toContain("<dialog");
    expect(gateInspectorHtml).toContain("Source · gate_queue");
    expect(gateInspectorHtml).toContain("CORE · Queue #21");
    expect(gateInspectorHtml).toContain("&quot;id&quot;: &quot;target-21&quot;");
  });

  it("navigates to a filtered-out gate from the PR inspector while preserving filter, zoom, and scroll", () => {
    const queued = [
      ...Array.from({ length: 20 }, (_, idx) => ({
        id: "filler-" + idx, pr: 100 + idx, head: "b".repeat(40), slot: "CORE",
      })),
      { id: "target-21", pr: 7, head, slot: "CORE", blocked: false },
    ];
    const filteredSnapshot: OrbisFlowSnapshot = {
      ...snapshot,
      gate_queue: { queued },
    };
    const graph = buildOrbisFlowGraph(filteredSnapshot);
    const pr = graph.lanes.work.find((node) => node.source === "open_prs")!;

    render(filteredSnapshot);
    click("Zoom in");
    change("Filter nodes", "blockers");
    change("Search flowchart", "Release");
    const filteredCanvas = render(filteredSnapshot);
    expect(filteredCanvas).toContain("Release flow");
    expect(filteredCanvas).toContain("No matching nodes");
    expect(filteredCanvas).toContain(">125%</output>");

    click(pr.id);
    const prInspectorHtml = render(filteredSnapshot);
    expect(prInspectorHtml).toContain("Queue #21");

    click("Open CORE gate · PR #7 (queued, Queue #21, CORE)");
    const gateInspectorHtml = render(filteredSnapshot);
    expect(gateInspectorHtml).toContain("Source · gate_queue");
    expect(gateInspectorHtml).toContain("&quot;id&quot;: &quot;target-21&quot;");
    expect(gateInspectorHtml).toContain(">125%</output>");
    expect(interaction.state?.filter).toBe("blockers");
    expect(interaction.state?.query).toBe("Release");
    expect(interaction.state?.zoom).toBe(125);
  });

  it("shows zero stale-head links in the PR inspector", () => {
    const staleOnlySnapshot: OrbisFlowSnapshot = {
      ...snapshot,
      gate_queue: {
        queued: [
          { id: "different", pr: 7, head: differentHead, slot: "CORE" },
          { id: "short", pr: 7, head: head.slice(0, 7), slot: "CORE" },
          { id: "wrong-pr", pr: 8, head, slot: "CORE" },
        ],
        recent_completed: [{ id: "prior", pr: 7, head, state: "passed" }],
      },
    };
    const graph = buildOrbisFlowGraph(staleOnlySnapshot);
    const pr = graph.lanes.work.find((node) => node.source === "open_prs")!;
    expect(selectPrNextGates(graph, pr)).toEqual([]);

    render(staleOnlySnapshot);
    click(pr.id);
    const html = render(staleOnlySnapshot);
    expect(html).toContain("Next CORE gate");
    expect(html).toContain("No current-head CORE gate queued or running");
    expect(html).not.toContain("orbis-flow-gate-link");

    // Also verify default snapshot only links the exact current-head gate and excludes stale-head siblings.
    interaction.state = undefined;
    render(snapshot);
    click(pr.id);
    const defaultPrHtml = render(snapshot);
    const dialogHtml = defaultPrHtml.slice(defaultPrHtml.indexOf("<dialog"));
    expect(dialogHtml).toContain("Open CORE gate · PR #7 (queued, Queue #1, CORE)");
    expect(dialogHtml).not.toContain("Queue #2");
    expect(dialogHtml).not.toContain("Queue #3");
    expect(dialogHtml).not.toContain("PR #8");
  });
});
