import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

import { App, VIEWS, type LoadState } from "./App";
import { OFFLINE } from "./api";
import { DEMO_SNAPSHOT } from "./demo";
import { DATA_SOURCE_NODE_ID, HEALTH_NODE_ID, PACING_NODE_ID, WATCHER_NODE_ID, buildFleetGraph } from "./fleetGraph";
import { FleetGraphPanel, FleetGraphView, LABEL_CHARS, clipLabel } from "./FleetGraphPanel";
import type { DataSource } from "./daemonApi";
import type { DashboardSnapshot } from "./types";

const LIVE = { kind: "live" as const, reason: null };
const live: LoadState<DashboardSnapshot> = { data: DEMO_SNAPSHOT, offline: null, error: null, errorCode: null };
const demo: LoadState<DashboardSnapshot> = { data: DEMO_SNAPSHOT, offline: OFFLINE.message, error: null, errorCode: null };
const failed: LoadState<DashboardSnapshot> = { data: null, offline: null, error: "Fleet Watch could not be reached.", errorCode: "x" };

const count = (html: string, needle: string) => html.split(needle).length - 1;

function render(snap: LoadState<DashboardSnapshot> | null, initialSelected: string | null = null, source: DataSource | null = LIVE) {
  return renderToStaticMarkup(<FleetGraphPanel snap={snap} source={source} initialSelected={initialSelected} />);
}

/// Expand a hook-free element tree (function components called directly) so handlers can be found and invoked
/// without a DOM.
function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") return expand((el.type as (p: unknown) => ReactNode)(el.props));
  return [el, ...expand(el.props.children as ReactNode)];
}

function view(selected: string | null, onSelect = vi.fn()) {
  const graph = buildFleetGraph(DEMO_SNAPSHOT, LIVE);
  const tree = expand(<FleetGraphView snap={live} graph={graph} selected={selected} onSelect={onSelect} />);
  return { tree, onSelect };
}

const byProp = (tree: ReactElement[], prop: string, value: string) =>
  tree.find((el) => (el.props as Record<string, unknown>)[prop] === value) as ReactElement<Record<string, unknown>>;

describe("FleetGraphPanel states", () => {
  it("shows loading before the snapshot arrives", () => {
    const html = render(null);
    expect(html).toContain("Loading…");
    expect(html).not.toContain("<svg");
  });

  it("shows a clean unavailable state with no snapshot, and never a 0", () => {
    const html = render(failed);
    expect(html).toContain("Topology unavailable.");
    expect(html).toContain("Could not load topology.");
    expect(html).not.toContain("<svg");
    expect(html).not.toMatch(/>0%?</);
  });

  it("labels demo data when offline and still draws the topology", () => {
    const html = render(demo, null, { kind: "demo", reason: "Demo." });
    expect(html).toContain("Demo data.");
    expect(html).toContain("<svg");
    expect(html).toContain("Demo");
  });

  it("keeps the last live graph on a refresh error", () => {
    const html = render({ ...live, error: "Refresh broke." });
    expect(html).toContain("Refresh failed.");
    expect(html).toContain("<svg");
  });
});

describe("FleetGraphPanel accessibility", () => {
  const html = render(live);
  const nodeCount = buildFleetGraph(DEMO_SNAPSHOT, LIVE).nodes.length;

  it("draws one focusable button per node in a labelled SVG group", () => {
    expect(html).toContain('role="group" aria-label="Fleet topology"');
    expect(count(html, 'role="button"')).toBe(nodeCount);
    expect(count(html, 'aria-pressed="false"')).toBe(nodeCount);
    expect(count(html, 'tabindex="0"')).toBe(1);
    expect(count(html, 'tabindex="-1"')).toBe(nodeCount - 1);
  });

  it("names each node with its kind, status and metric", () => {
    expect(html).toContain('aria-label="Claude, Providers, status OK, 38% weekly"');
    expect(html).toContain('aria-label="Codex, Providers, status Warning, 55% weekly"');
    expect(html).toContain('aria-label="Watcher daemon, Watcher, status OK, Running"');
  });

  it("uses status token classes and draws edges as decoration", () => {
    expect(html).toContain("graph-node status-ok");
    expect(html).toContain("graph-node status-warn");
    expect(count(html, 'class="graph-edge"')).toBe(5);
    expect(html).toContain('<g aria-hidden="true">');
  });

  it("prompts for a selection when nothing is selected", () => {
    expect(html).toContain('aria-label="Node details"');
    expect(html).toContain("No node selected.");
  });

  it("shows the selected node's metrics and links in the inspector", () => {
    const sel = render(live, PACING_NODE_ID);
    expect(count(sel, 'aria-pressed="true"')).toBe(1);
    expect(sel).toMatch(/data-node="pacing:weekly"[^>]*class="graph-node status-ok selected"/);
    expect(sel).toMatch(/aria-pressed="true"[^>]*data-node="pacing:weekly"/);
    expect(sel).toContain("<h2>Weekly pacing</h2>");
    expect(sel).toContain("<dt>Even pace</dt><dd>41%</dd>");
    expect(sel).toContain("Incoming links");
    expect(sel).toContain('data-link="provider:claude"');
    expect(sel).toContain('data-link="provider:codex"');
    expect(sel).toContain(`data-link="${WATCHER_NODE_ID}"`);
    expect(count(sel, 'class="graph-edge active"')).toBe(3);
  });

  it("shows unknown metrics as ? and Unavailable in the canvas and inspector", () => {
    const unknown: DashboardSnapshot = { ...DEMO_SNAPSHOT, watcher: "unknown", health: "unknown", weekly_pct: null, weekly_elapsed_pct: null,
      meters: [{ ...DEMO_SNAPSHOT.meters[0], week: null, five_hour: null }] };
    const out = renderToStaticMarkup(<FleetGraphPanel snap={{ ...live, data: unknown }} source={null} initialSelected={WATCHER_NODE_ID} />);
    expect(out).toContain(">? weekly<");
    expect(out).toContain(">Unavailable<");
    expect(out).toContain(">Pace unknown<");
    expect(out).not.toMatch(/>0%? weekly</);
    expect(out).toContain("graph-node status-unknown");
  });
});

describe("FleetGraphView interaction", () => {
  it("selects a node on click and on Enter/Space", () => {
    const { tree, onSelect } = view(null);
    const node = byProp(tree, "data-node", HEALTH_NODE_ID);
    (node.props.onClick as () => void)();
    expect(onSelect).toHaveBeenLastCalledWith(HEALTH_NODE_ID);
    const preventDefault = vi.fn();
    (node.props.onKeyDown as (e: unknown) => void)({ key: " ", preventDefault });
    expect(onSelect).toHaveBeenCalledTimes(2);
    expect(preventDefault).toHaveBeenCalled();
  });

  it("moves selection with arrow keys and ignores other keys", () => {
    const { tree, onSelect } = view(WATCHER_NODE_ID);
    const node = byProp(tree, "data-node", WATCHER_NODE_ID);
    const key = (k: string) => (node.props.onKeyDown as (e: unknown) => void)({ key: k, preventDefault: () => undefined });
    key("ArrowRight");
    expect(onSelect).toHaveBeenLastCalledWith(HEALTH_NODE_ID);
    key("ArrowLeft");
    expect(onSelect).toHaveBeenLastCalledWith(PACING_NODE_ID);
    key("a");
    expect(onSelect).toHaveBeenCalledTimes(2);
  });

  it("selects a linked neighbour from the inspector", () => {
    const { tree, onSelect } = view(WATCHER_NODE_ID);
    (byProp(tree, "data-link", DATA_SOURCE_NODE_ID).props.onClick as () => void)();
    expect(onSelect).toHaveBeenLastCalledWith(DATA_SOURCE_NODE_ID);
    (byProp(tree, "data-link", PACING_NODE_ID).props.onClick as () => void)();
    expect(onSelect).toHaveBeenLastCalledWith(PACING_NODE_ID);
  });

  it("treats a stale selection as none", () => {
    const { tree } = view("provider:gone");
    expect(tree.some((el) => (el.props as Record<string, unknown>)["aria-pressed"] === true)).toBe(false);
  });
});

describe("Graph tab wiring", () => {
  it("opens Graph within System", () => {
    expect(VIEWS.map((v) => v.id)).toContain("system");
    const html = renderToStaticMarkup(<App initialView="graph" />);
    expect(html).toContain('id="tab-system" aria-selected="true" aria-controls="panel-system" tabindex="0"');
    expect(html).toContain(">Orbit</button>");
  });

  it("clips long canvas labels", () => {
    expect(clipLabel("x".repeat(LABEL_CHARS + 5))).toHaveLength(LABEL_CHARS);
    expect(clipLabel("Claude")).toBe("Claude");
  });
});
