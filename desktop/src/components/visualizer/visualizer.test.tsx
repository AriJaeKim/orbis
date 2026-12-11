import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { MultiVisualizerDeck, parseVisualizerInstances, VISUALIZER_INSTANCES_KEY } from "./MultiVisualizerDeck";
import { ChartsView, KEY_NUDGE, ObsidianGraphView, SPECTRUM_BAR_COUNT, SPECTRUM_TICK_MS, SpectrumView, VisualizerPanel, VisualizerToolbar, startSpectrumAnimation } from "./VisualizerPanel";
import { createSharedSpectrumClock, type IntersectionObserverCallbackLike, type IntersectionObserverLike } from "./sharedSpectrumClock";
import {
  BASE_EDGE_OPACITY, CHART_SERIES, DEFAULT_BOUNDS, DEFAULT_VIEW, DIM_OPACITY, LIT_OPACITY, MAX_ZOOM, MIN_ZOOM, VISUALIZER_MODES,
  buildVisualizerGraph, clampZoom, computeSeriesPath, computeSpectrumBands, edgeOpacity, fitAll, formatLatest, getConnectedIds, moveNode,
  nodeOpacity, nodeRadius, panView, resetView, zoomView,
  type VisualizerSeed, type VisualizerTelemetry,
} from "./visualizerModel";

const SEED: VisualizerSeed = {
  nodes: [
    { id: "hub", label: "Hub" },
    { id: "a", label: "Alpha" },
    { id: "b", label: "Beta" },
    { id: "c", label: "Gamma" },
    { id: "far", label: "Far" },
    { id: "far2", label: "Far Two" },
    { id: "lonely", label: "Lonely" },
  ],
  edges: [
    { source: "hub", target: "a" },
    { source: "hub", target: "b" },
    { source: "hub", target: "c" },
    { source: "a", target: "b" },
    { source: "far", target: "far2" },
  ],
};
const GRAPH = buildVisualizerGraph(SEED);
const node = (g: typeof GRAPH, id: string) => g.nodes.find((n) => n.id === id)!;

const BUSY: VisualizerTelemetry = { activeAgents: 24, tokensPerMin: 180_000, cacheHitRatio: 0.9, gateQueueDepth: 12, burnMode: true };
const IDLE: VisualizerTelemetry = { activeAgents: 0, tokensPerMin: 0, cacheHitRatio: 0.5, gateQueueDepth: 0, burnMode: false };

const mean = (xs: number[]) => xs.reduce((s, x) => s + x, 0) / xs.length;

/// Expand a hook-free element tree (function components called directly) so handlers can be found and invoked
/// without a DOM.
function expand(n: ReactNode): ReactElement[] {
  if (Array.isArray(n)) return n.flatMap(expand);
  if (!isValidElement(n)) return [];
  const el = n as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") return expand((el.type as (p: unknown) => ReactNode)(el.props));
  return [el, ...expand(el.props.children as ReactNode)];
}

describe("Obsidian Graph model", () => {
  it("is deterministic and keeps every node inside the canvas", () => {
    expect(buildVisualizerGraph(SEED)).toEqual(GRAPH);
    for (const n of GRAPH.nodes) {
      expect(n.x).toBeGreaterThanOrEqual(DEFAULT_BOUNDS.pad);
      expect(n.x).toBeLessThanOrEqual(DEFAULT_BOUNDS.width - DEFAULT_BOUNDS.pad);
      expect(n.y).toBeGreaterThanOrEqual(DEFAULT_BOUNDS.pad);
      expect(n.y).toBeLessThanOrEqual(DEFAULT_BOUNDS.height - DEFAULT_BOUNDS.pad);
    }
  });

  it("sizes nodes by degree", () => {
    expect(node(GRAPH, "hub").degree).toBe(3);
    expect(node(GRAPH, "lonely").degree).toBe(0);
    expect(node(GRAPH, "hub").radius).toBeGreaterThan(node(GRAPH, "a").radius);
    expect(node(GRAPH, "a").radius).toBeGreaterThan(node(GRAPH, "lonely").radius);
    expect(nodeRadius(10_000)).toBeLessThanOrEqual(22);
    expect(nodeRadius(Number.NaN)).toBe(nodeRadius(0));
  });

  it("drops duplicate nodes, self-loops, duplicate and dangling edges", () => {
    const g = buildVisualizerGraph({
      nodes: [{ id: "x", label: "X" }, { id: "x", label: "X again" }, { id: "y", label: "Y" }],
      edges: [{ source: "x", target: "y" }, { source: "y", target: "x" }, { source: "x", target: "x" }, { source: "x", target: "ghost" }],
    });
    expect(g.nodes).toHaveLength(2);
    expect(g.edges).toHaveLength(1);
    expect(g.nodes.every((n) => n.degree === 1)).toBe(true);
  });

  it("handles empty and null seeds", () => {
    expect(buildVisualizerGraph(null).nodes).toEqual([]);
    expect(buildVisualizerGraph({ nodes: [], edges: [] }).nodes).toEqual([]);
    const one = buildVisualizerGraph({ nodes: [{ id: "solo", label: "Solo" }], edges: [] });
    expect(one.nodes).toHaveLength(1);
    expect(Number.isFinite(one.nodes[0].x) && Number.isFinite(one.nodes[0].y)).toBe(true);
  });

  it("finds a node and its 1-hop neighbours", () => {
    expect([...getConnectedIds(GRAPH, "hub")].sort()).toEqual(["a", "b", "c", "hub"]);
    expect([...getConnectedIds(GRAPH, "a")].sort()).toEqual(["a", "b", "hub"]);
    expect([...getConnectedIds(GRAPH, "lonely")]).toEqual(["lonely"]);
    expect(getConnectedIds(GRAPH, "nope").size).toBe(0);
    expect(getConnectedIds(GRAPH, null).size).toBe(0);
  });

  it("spotlights the hovered node, its neighbours and incident edges; dims everything else", () => {
    for (const id of ["hub", "a", "b", "c"]) expect(nodeOpacity(GRAPH, "hub", id)).toBe(LIT_OPACITY);
    for (const id of ["far", "far2", "lonely"]) expect(nodeOpacity(GRAPH, "hub", id)).toBe(DIM_OPACITY);
    expect(DIM_OPACITY).toBeCloseTo(0.18, 2);
    const byId = (id: string) => GRAPH.edges.find((e) => e.id === id)!;
    expect(edgeOpacity(GRAPH, "hub", byId("hub->a"))).toBe(LIT_OPACITY);
    // a->b links two lit neighbours but does not touch the hovered node, so it dims.
    expect(edgeOpacity(GRAPH, "hub", byId("a->b"))).toBe(DIM_OPACITY);
    expect(edgeOpacity(GRAPH, "hub", byId("far->far2"))).toBe(DIM_OPACITY);
  });

  it("shows everything at rest and never dims on a stale active id", () => {
    expect(nodeOpacity(GRAPH, null, "far")).toBe(LIT_OPACITY);
    expect(edgeOpacity(GRAPH, null, GRAPH.edges[0])).toBe(BASE_EDGE_OPACITY);
    expect(nodeOpacity(GRAPH, "removed", "far")).toBe(LIT_OPACITY);
    expect(edgeOpacity(GRAPH, "removed", GRAPH.edges[0])).toBe(BASE_EDGE_OPACITY);
  });

  it("moves one node immutably and clamps to the canvas", () => {
    const moved = moveNode(GRAPH, "a", 300, 200);
    expect(node(moved, "a")).toMatchObject({ x: 300, y: 200 });
    expect(node(GRAPH, "a").x).not.toBe(300);
    expect(node(moved, "b")).toBe(node(GRAPH, "b"));
    const clamped = moveNode(GRAPH, "a", -999, 99_999);
    expect(node(clamped, "a")).toMatchObject({ x: DEFAULT_BOUNDS.pad, y: DEFAULT_BOUNDS.height - DEFAULT_BOUNDS.pad });
    expect(moveNode(GRAPH, "ghost", 10, 10)).toBe(GRAPH);
    expect(moveNode(GRAPH, "a", Number.NaN, 10)).toBe(GRAPH);
    expect(moveNode(GRAPH, "a", 10, Infinity)).toBe(GRAPH);
  });

  it("zooms within 20%..220%, keeps the centre fixed, pans and resets", () => {
    expect(MIN_ZOOM).toBe(0.2);
    expect(MAX_ZOOM).toBe(2.2);
    expect(clampZoom(0.01)).toBe(MIN_ZOOM);
    expect(clampZoom(50)).toBe(MAX_ZOOM);
    expect(clampZoom(Number.NaN)).toBe(1);
    const z = zoomView(DEFAULT_VIEW, 2);
    expect(z.zoom).toBe(2);
    expect(zoomView(z, 99).zoom).toBe(MAX_ZOOM);
    // centre (360, 210) maps to itself after zooming about the centre
    expect(360 * z.zoom + z.panX).toBeCloseTo(360, 1);
    expect(210 * z.zoom + z.panY).toBeCloseTo(210, 1);
    const panned = panView(z, 15, -10);
    expect(panned).toMatchObject({ panX: z.panX + 15, panY: z.panY - 10 });
    expect(panView(z, Number.NaN, 1)).toBe(z);
    expect(resetView()).toEqual(DEFAULT_VIEW);
    expect(resetView()).not.toBe(DEFAULT_VIEW);
  });

  it("fits all nodes into the viewport", () => {
    const spread = moveNode(moveNode(GRAPH, "a", 28, 28), "b", 692, 392);
    const v = fitAll(spread);
    expect(v.zoom).toBeGreaterThanOrEqual(MIN_ZOOM);
    expect(v.zoom).toBeLessThanOrEqual(MAX_ZOOM);
    for (const n of spread.nodes) {
      expect(n.x * v.zoom + v.panX).toBeGreaterThan(0);
      expect(n.x * v.zoom + v.panX).toBeLessThan(720);
      expect(n.y * v.zoom + v.panY).toBeGreaterThan(0);
      expect(n.y * v.zoom + v.panY).toBeLessThan(420);
    }
    expect(fitAll({ nodes: [], edges: [] })).toEqual(DEFAULT_VIEW);
    const single = fitAll(buildVisualizerGraph({ nodes: [{ id: "s", label: "S" }], edges: [] }));
    expect(Number.isFinite(single.zoom + single.panX + single.panY)).toBe(true);
  });
});

describe("Pulse Spectrum model", () => {
  it("fails closed on null / missing / non-finite telemetry", () => {
    for (const t of [null, undefined, {}, { activeAgents: null, tokensPerMin: null }, { activeAgents: Number.NaN, tokensPerMin: Infinity }, { cacheHitRatio: 0.9 }]) {
      const r = computeSpectrumBands(t, 16);
      expect(r.state).toBe("unavailable");
      expect(r.telemetryUnavailable).toBe(true);
      expect(r.bands).toEqual([]);
      expect(r.activity).toBeNull();
    }
    // unknown rings stay null, never a fabricated 0
    const rings = computeSpectrumBands(null).rings;
    expect(rings.every((r) => r.value === null)).toBe(true);
  });

  it("draws a smooth low ambient wave when idle", () => {
    const r = computeSpectrumBands(IDLE, 32, 0.7);
    expect(r.state).toBe("idle");
    expect(r.telemetryUnavailable).toBe(false);
    expect(r.bands).toHaveLength(32);
    expect(Math.max(...r.bands)).toBeLessThanOrEqual(0.25);
    expect(Math.min(...r.bands)).toBeGreaterThan(0);
    for (let i = 1; i < r.bands.length; i++) expect(Math.abs(r.bands[i] - r.bands[i - 1])).toBeLessThan(0.05);
    expect(computeSpectrumBands(IDLE, 32, 0.7)).toEqual(r);
    expect(computeSpectrumBands(IDLE, 32, 0.7 + 2).bands).not.toEqual(r.bands);
  });

  it("draws energetic harmonic peaks during an active burn", () => {
    const active = computeSpectrumBands(BUSY, 32, 0);
    const idle = computeSpectrumBands(IDLE, 32, 0);
    expect(active.state).toBe("active");
    expect(active.activity).toBeGreaterThan(0.5);
    expect(Math.max(...active.bands)).toBeGreaterThan(0.7);
    expect(mean(active.bands)).toBeGreaterThan(mean(idle.bands) * 1.5);
    expect(active.bands.every((b) => b >= 0 && b <= 1)).toBe(true);
    expect(active.rings.map((r) => r.key)).toEqual(["agents", "throughput", "cache", "queue"]);
    expect(active.rings.find((r) => r.key === "cache")?.value).toBe(0.9);
  });

  it("burn mode alone counts as active; higher load is more energetic", () => {
    expect(computeSpectrumBands({ burnMode: true }, 8).state).toBe("active");
    const low = computeSpectrumBands({ activeAgents: 3, tokensPerMin: 10_000, burnMode: false }, 32, 0.3);
    const high = computeSpectrumBands({ activeAgents: 28, tokensPerMin: 190_000, burnMode: false }, 32, 0.3);
    expect(mean(high.bands)).toBeGreaterThan(mean(low.bands));
  });

  it("a poor cache hit ratio tilts energy away from the high bands", () => {
    const hi = computeSpectrumBands({ ...BUSY, cacheHitRatio: 1 }, 32, 0);
    const lo = computeSpectrumBands({ ...BUSY, cacheHitRatio: 0 }, 32, 0);
    expect(mean(lo.bands.slice(16))).toBeLessThan(mean(hi.bands.slice(16)));
  });

  it("clamps out-of-range inputs and guards the bar count", () => {
    const r = computeSpectrumBands({ activeAgents: 9999, tokensPerMin: -5, cacheHitRatio: 7, gateQueueDepth: 1e9, burnMode: null });
    expect(r.rings.map((x) => x.value)).toEqual([1, 0, 1, 1]);
    expect(computeSpectrumBands(BUSY, 0).bands).toHaveLength(1);
    expect(computeSpectrumBands(BUSY, 100_000).bands).toHaveLength(128);
    expect(computeSpectrumBands(BUSY, Number.NaN).bands).toHaveLength(32);
    expect(computeSpectrumBands(BUSY, 5.9).bands).toHaveLength(5);
    expect(computeSpectrumBands(BUSY, 8, Number.NaN).bands.every(Number.isFinite)).toBe(true);
  });
});

describe("Graph Charts model", () => {
  it("is empty for no usable data or a bad canvas", () => {
    for (const v of [[], null, undefined, [Number.NaN, Infinity]]) {
      const p = computeSeriesPath(v as number[] | null | undefined);
      expect(p).toMatchObject({ state: "empty", line: "", area: "", points: [] });
    }
    expect(computeSeriesPath([1, 2], 0, 80).state).toBe("empty");
    expect(computeSeriesPath([1, 2], 240, Number.NaN).state).toBe("empty");
  });

  it("draws a single point without inventing a trend", () => {
    const p = computeSeriesPath([42], 240, 80);
    expect(p.state).toBe("single");
    expect(p.points).toHaveLength(1);
    expect(p.points[0].x).toBe(120);
    expect(p.area).toBe("");
    expect(p.line).not.toMatch(/NaN|Infinity/);
  });

  it("draws a flat line at mid height with no division by zero", () => {
    for (const v of [[5, 5, 5], [0, 0, 0, 0]]) {
      const p = computeSeriesPath(v, 240, 80);
      expect(p.state).toBe("flat");
      expect(p.points.every((pt) => pt.y === 40)).toBe(true);
      expect(`${p.line}${p.area}`).not.toMatch(/NaN|Infinity/);
    }
    expect(computeSeriesPath([3, 3], 240, 80, { min: 3, max: 1 }).state).toBe("flat");
  });

  it("normalizes a rising series: first point low, last point high, inside the padding", () => {
    const p = computeSeriesPath([0, 5, 10], 240, 80, { pad: 10 });
    expect(p.state).toBe("ok");
    expect(p.points[0]).toEqual({ x: 10, y: 70 });
    expect(p.points[2]).toEqual({ x: 230, y: 10 });
    expect(p.line.startsWith("M10 70 L")).toBe(true);
    expect(p.area.endsWith("Z")).toBe(true);
    expect(p).toMatchObject({ min: 0, max: 10 });
  });

  it("drops NaN samples, respects a fixed axis range and clamps outliers", () => {
    const p = computeSeriesPath([0.2, Number.NaN, 0.8, 5], 240, 80, { min: 0, max: 1, pad: 0 });
    expect(p.points).toHaveLength(3);
    expect(p.points[2].y).toBe(0);
    expect(`${p.line}${p.area}`).not.toMatch(/NaN|Infinity/);
  });

  it("formats the latest value and never fakes zero", () => {
    const [thr, conc, cache] = CHART_SERIES;
    expect(formatLatest(thr, [10, 12_500])).toBe("12.5k");
    expect(formatLatest(conc, [3, 7.25])).toBe("7.3");
    expect(formatLatest(cache, [0.5, 0.874])).toBe("87%");
    expect(formatLatest(thr, [])).toBe("–");
    expect(formatLatest(thr, null)).toBe("–");
    expect(formatLatest(thr, [Number.NaN])).toBe("–");
  });
});

describe("Visualizer UI", () => {
  const render = (props: Parameters<typeof VisualizerPanel>[0] = {}) => renderToStaticMarkup(<VisualizerPanel {...props} />);

  it("shows the three mode dropdown, zoom controls and Fit All", () => {
    const html = render({ seed: SEED });
    expect(VISUALIZER_MODES.map((m) => m.label)).toEqual(["Obsidian Graph", "Pulse Spectrum", "Graph Charts"]);
    for (const label of ["Obsidian Graph", "Pulse Spectrum", "Graph Charts"]) expect(html).toContain(label);
    expect(html).toMatch(/<select[^>]*aria-label="Visualizer mode"/);
    expect(html).toMatch(/<option value="obsidian" selected="">Obsidian Graph/);
    expect(html).toContain("Fit All");
    expect(html).toContain('aria-label="Zoom out"');
    expect(html).toContain('aria-label="Zoom in"');
    expect(html).toContain('min="20"');
    expect(html).toContain('max="220"');
    expect(html).toContain("100%");
  });

  it("renders nodes and edges with accessible labels and no innerHTML", () => {
    const html = render({ seed: SEED });
    expect(html.match(/data-node=/g)).toHaveLength(SEED.nodes.length);
    expect(html.match(/data-edge=/g)).toHaveLength(SEED.edges.length);
    expect(html).toContain('tabindex="0"');
    expect(html).toContain("Hub, 3 connections");
    expect(html).toContain("Lonely, 0 connections");
    expect(html).not.toContain("dangerouslySetInnerHTML");
    expect(html).not.toMatch(/https?:\/\/(?!www\.w3\.org)/);
  });

  it("renders the hover spotlight: neighbours lit, others dimmed", () => {
    const html = render({ seed: SEED, initialHoveredId: "hub" });
    const dimmed = (id: string) => new RegExp(`data-node="${id}" data-dimmed="true"`).test(html);
    const lit = (id: string) => new RegExp(`data-node="${id}" data-dimmed="false"`).test(html);
    for (const id of ["hub", "a", "b", "c"]) expect(lit(id)).toBe(true);
    for (const id of ["far", "far2", "lonely"]) expect(dimmed(id)).toBe(true);
    expect(html).toContain('opacity="0.18"');
    expect(html).toContain("viz-edge--lit");
    expect(html).toContain("viz-node--active");
    const idle = render({ seed: SEED });
    expect(idle).not.toContain('data-dimmed="true"');
    expect(idle).not.toContain("viz-edge--lit");
  });

  it("wires hover, focus, drag and keyboard nudge handlers on nodes", () => {
    const onHover = vi.fn(), onFocusNode = vi.fn(), onNodePointerDown = vi.fn(), onNodeKeyDown = vi.fn();
    const tree = expand(<ObsidianGraphView graph={GRAPH} view={DEFAULT_VIEW} activeId={null} onHover={onHover} onFocusNode={onFocusNode} onNodePointerDown={onNodePointerDown} onNodeKeyDown={onNodeKeyDown} />);
    const hub = tree.find((e) => e.props["data-node"] === "hub")!;
    (hub.props.onPointerEnter as () => void)();
    (hub.props.onPointerLeave as () => void)();
    (hub.props.onFocus as () => void)();
    (hub.props.onBlur as () => void)();
    (hub.props.onPointerDown as (e: unknown) => void)({});
    (hub.props.onKeyDown as (e: unknown) => void)({ key: "ArrowRight" });
    expect(onHover.mock.calls).toEqual([["hub"], [null]]);
    expect(onFocusNode.mock.calls).toEqual([["hub"], [null]]);
    expect(onNodePointerDown).toHaveBeenCalledWith("hub", {});
    expect(onNodeKeyDown).toHaveBeenCalledWith("hub", { key: "ArrowRight" });
    expect(KEY_NUDGE).toBeGreaterThan(0);
  });

  it("applies pan and zoom to the graph group", () => {
    const html = render({ seed: SEED, initialZoom: 1.5 });
    expect(html).toContain("scale(1.5)");
    expect(html).toContain("150%");
    expect(render({ seed: SEED, initialZoom: 99 })).toContain("220%");
    expect(render({ seed: SEED, initialZoom: 0 })).toContain("20%");
  });

  it("wires the mode dropdown and zoom buttons", () => {
    const onMode = vi.fn(), onZoom = vi.fn(), onFit = vi.fn(), onReset = vi.fn();
    const tree = expand(<VisualizerToolbar mode="obsidian" onMode={onMode} zoom={1} onZoom={onZoom} onFit={onFit} onReset={onReset} idPrefix="t" />);
    const buttons = tree.filter((e) => e.type === "button");
    const byText = (text: string) => buttons.find((b) => b.props.children === text || b.props["aria-label"] === text)!;
    const select = tree.find((element) => element.type === "select")!;
    (select.props.onChange as (event: unknown) => void)({ currentTarget: { value: "spectrum" } });
    (byText("Zoom in").props.onClick as () => void)();
    (byText("Zoom out").props.onClick as () => void)();
    (byText("Fit All").props.onClick as () => void)();
    (byText("Reset").props.onClick as () => void)();
    expect(onMode).toHaveBeenCalledWith("spectrum");
    expect(onZoom.mock.calls[0][0]).toBeCloseTo(1.15, 5);
    expect(onZoom.mock.calls[1][0]).toBeCloseTo(0.85, 5);
    expect(onFit).toHaveBeenCalledOnce();
    expect(onReset).toHaveBeenCalledOnce();
  });

  it("disables zoom buttons at the limits and hides zoom outside Obsidian mode", () => {
    const at = (zoom: number) => renderToStaticMarkup(<VisualizerToolbar mode="obsidian" onMode={vi.fn()} onZoom={vi.fn()} onFit={vi.fn()} onReset={vi.fn()} zoom={zoom} idPrefix="t" />);
    expect(at(MIN_ZOOM)).toMatch(/aria-label="Zoom out" disabled/);
    expect(at(MAX_ZOOM)).toMatch(/aria-label="Zoom in" disabled/);
    expect(render({ seed: SEED, initialMode: "spectrum" })).not.toContain("Fit All");
    expect(render({ seed: SEED, initialMode: "charts" })).not.toContain("Fit All");
  });

  it("shows an empty state without graph data", () => {
    const html = render();
    expect(html).toContain("No graph data yet");
    expect(html).not.toContain("<svg");
  });

  it("Pulse Spectrum: draws live ribbons and ring legend for active telemetry", () => {
    const html = render({ initialMode: "spectrum", telemetry: BUSY, spectrumPhase: 0 });
    expect(html.match(/class="viz-ribbon"/g)).toHaveLength(3);
    expect(html).toMatch(/class="viz-ribbon" d="M[^"]+C[^"]+Z"/);
    expect(html.match(/data-ring=/g)).toHaveLength(4);
    expect(html).toContain("Pulse Spectrum: active");
    expect(html).toContain("Active agents: 80%");
    expect(html).not.toContain("Telemetry unavailable");
  });

  it("Pulse Spectrum: idle is ambient, not unavailable", () => {
    const html = render({ initialMode: "spectrum", telemetry: IDLE, spectrumPhase: 0 });
    expect(html).toContain("Pulse Spectrum: idle");
    expect(html).not.toContain("Telemetry unavailable");
  });

  it("Pulse Spectrum: null telemetry says unavailable and draws no live rings", () => {
    const html = render({ initialMode: "spectrum", telemetry: null, spectrumPhase: 0 });
    expect(html).toContain("Pulse Spectrum: telemetry unavailable");
    expect(html).toContain("Telemetry unavailable");
    expect(html).not.toContain("viz-ribbon");
    expect(html).not.toContain("viz-ring-value");
    expect(html).not.toContain("data-band");
    expect(html).not.toMatch(/data-band="0"/);
    expect(html).not.toMatch(/NaN|Infinity/);
    expect(html).not.toContain("Spectrum inputs");
    expect(renderToStaticMarkup(<SpectrumView result={computeSpectrumBands(undefined, 8)} />)).toContain("Telemetry unavailable");
  });

  it("Pulse Spectrum: partial zero telemetry is unavailable and never emits a numeric ring value", () => {
    const html = render({ initialMode: "spectrum", telemetry: { cacheHitRatio: 0 } as never, spectrumPhase: 0 });
    expect(html).toContain("Telemetry unavailable");
    expect(html).not.toMatch(/data-value="0"/);
    expect(html).not.toMatch(/data-value="[0-9.]/);
    expect(html).not.toContain("viz-ring-value");
  });

  it("Pulse Spectrum: a huge phase wraps instead of overflowing to NaN", () => {
    for (const t of [BUSY, IDLE]) {
      for (const phase of [Number.MAX_VALUE, -Number.MAX_VALUE, 1e300]) {
        const r = computeSpectrumBands(t, 16, phase);
        expect(r.bands).toHaveLength(16);
        expect(r.bands.every((b) => Number.isFinite(b) && b >= 0 && b <= 1)).toBe(true);
      }
    }
    // wrapping is seamless: a phase one full period away draws the same bands
    const period = Math.PI * 2 * 10;
    expect(computeSpectrumBands(BUSY, 16, 3 + period).bands).toEqual(computeSpectrumBands(BUSY, 16, 3).bands);
    const html = render({ initialMode: "spectrum", telemetry: BUSY, spectrumPhase: Number.MAX_VALUE });
    expect(html).not.toMatch(/NaN|Infinity/);
  });

  it("Pulse Spectrum: follows live prefers-reduced-motion changes", () => {
    vi.useFakeTimers();
    try {
      const listeners = new Set<() => void>();
      const query = {
        matches: false,
        addEventListener: (_: "change", l: () => void) => { listeners.add(l); },
        removeEventListener: (_: "change", l: () => void) => { listeners.delete(l); },
      };
      const tick = vi.fn();
      const stop = startSpectrumAnimation(tick, 100, query);
      vi.advanceTimersByTime(300);
      expect(tick).toHaveBeenCalledTimes(3);
      query.matches = true;
      listeners.forEach((l) => l());
      vi.advanceTimersByTime(500);
      expect(tick).toHaveBeenCalledTimes(3); // paused
      query.matches = false;
      listeners.forEach((l) => l());
      vi.advanceTimersByTime(200);
      expect(tick).toHaveBeenCalledTimes(5); // resumed
      stop();
      expect(listeners.size).toBe(0);
      vi.advanceTimersByTime(500);
      expect(tick).toHaveBeenCalledTimes(5);
      // starts paused when reduced motion is already on
      const paused = startSpectrumAnimation(tick, 100, { matches: true });
      vi.advanceTimersByTime(500);
      expect(tick).toHaveBeenCalledTimes(5);
      paused();
    } finally {
      vi.useRealTimers();
    }
  });

  it("Graph Charts: extreme finite values do not overflow", () => {
    const p = computeSeriesPath([-Number.MAX_VALUE, Number.MAX_VALUE], 240, 80);
    expect(p.state).toBe("ok");
    expect(p.points[0].y).toBeGreaterThan(p.points[1].y); // min low on screen, max high
    expect(`${p.line}${p.area}`).not.toMatch(/NaN|Infinity/);
    expect(p.points.every((pt) => Number.isFinite(pt.x) && Number.isFinite(pt.y))).toBe(true);
    const mid = computeSeriesPath([-Number.MAX_VALUE, 0, Number.MAX_VALUE]);
    expect(mid.points[1].y).toBeCloseTo(40, 0);
    const html = renderToStaticMarkup(<ChartsView history={{ throughput: [-Number.MAX_VALUE, Number.MAX_VALUE] }} />);
    expect(html).not.toMatch(/NaN|Infinity/);
  });

  it("Graph Charts: renders one chart per series with paths and latest values", () => {
    const html = render({
      initialMode: "charts",
      history: { throughput: [100, 400, 250, 900], concurrency: [2, 4, 3, 6], cacheHit: [0.5, 0.6, 0.9] },
    });
    for (const s of CHART_SERIES) expect(html).toContain(`data-series="${s.key}"`);
    expect(html.match(/class="viz-line /g)).toHaveLength(3);
    expect(html).toContain("viz-area");
    expect(html).toContain("<strong>900</strong>");
    expect(html).toContain("<strong>90%</strong>");
    expect(html).not.toMatch(/NaN|Infinity/);
  });

  it("Graph Charts: empty, single, NaN and flat inputs render safely", () => {
    expect(renderToStaticMarkup(<ChartsView history={null} />).match(/No data yet/g)).toHaveLength(3);
    const html = renderToStaticMarkup(<ChartsView history={{ throughput: [7], concurrency: [Number.NaN], cacheHit: [0.4, 0.4, 0.4] }} />);
    expect(html).toContain('data-state="single"');
    expect(html).toContain('data-state="empty"');
    expect(html).toContain('data-series="cacheHit" data-state="ok"'); // constant ratio on a fixed 0..1 axis is a real level, not "flat"
    expect(html).toContain('latest 40%"');
    expect(html).toContain("1 sample,");
    const flat = renderToStaticMarkup(<ChartsView history={{ throughput: [5, 5, 5] }} />);
    expect(flat).toContain('data-series="throughput" data-state="flat"');
    expect(`${html}${flat}`).not.toMatch(/NaN|Infinity/);
  });

  it("never says Constellation anywhere in the UI", () => {
    const pages = [
      render(),
      render({ seed: SEED, initialHoveredId: "hub" }),
      render({ initialMode: "spectrum", telemetry: BUSY, spectrumPhase: 1 }),
      render({ initialMode: "spectrum", telemetry: null }),
      render({ initialMode: "charts", history: { throughput: [1, 2, 3] } }),
      render({ initialMode: "charts" }),
    ];
    for (const html of pages) expect(html.toLowerCase()).not.toContain("constellation");
    expect(render()).toContain("<h2>Visualizer</h2>");
  });
});

describe("Multi-Visualizer deck", () => {
  it("renders a mode dropdown and duplicate control on the primary tile", () => {
    const html = renderToStaticMarkup(<MultiVisualizerDeck initialMode="charts" />);
    expect(html).toContain('value="charts" selected=""');
    expect(html).toContain("+ Duplicate");
    expect(html).not.toContain("× Remove");
  });

  it("restores independently selected modes in the saved tile order", () => {
    const tiles = [{ id: 3, mode: "spectrum" }, { id: 0, mode: "charts" }, { id: 1, mode: "obsidian" }];
    const getItem = vi.fn(() => JSON.stringify(tiles));
    vi.stubGlobal("window", { localStorage: { getItem } });
    try {
      const html = renderToStaticMarkup(<MultiVisualizerDeck />);
      expect(getItem).toHaveBeenCalledWith(VISUALIZER_INSTANCES_KEY);
      expect([...html.matchAll(/value="([^"]+)" selected=""/g)].map((match) => match[1])).toEqual(tiles.map((tile) => tile.mode));
      expect(html.match(/× Remove/g)).toHaveLength(2);
      expect(html.match(/Drag to reorder/g)).toHaveLength(3);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("falls back to one primary tile for invalid or oversized saved layouts", () => {
    const primary = { id: 0, mode: "charts" };
    for (const raw of [
      null, "{", "[]", "{}", "[null]", JSON.stringify([{ id: 1, mode: "charts" }]),
      JSON.stringify([primary, primary]), JSON.stringify([{ id: 0, mode: "unknown" }]),
      JSON.stringify(Array.from({ length: 7 }, (_, id) => ({ id, mode: "charts" }))),
    ]) {
      expect(parseVisualizerInstances(raw, "obsidian")).toEqual([{ id: 0, mode: "obsidian" }]);
    }
  });

  it("disables duplication when all six slots are occupied", () => {
    const tiles = Array.from({ length: 6 }, (_, id) => ({ id, mode: "charts" }));
    vi.stubGlobal("window", { localStorage: { getItem: () => JSON.stringify(tiles) } });
    try {
      const html = renderToStaticMarkup(<MultiVisualizerDeck />);
      expect(html.match(/disabled="">[+] Duplicate/g)).toHaveLength(6);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("renders a 6-tile Pulse Spectrum deck with identical telemetry and retained per-tile controls", () => {
    const tiles = Array.from({ length: 6 }, (_, id) => ({ id, mode: "spectrum" }));
    vi.stubGlobal("window", { localStorage: { getItem: () => JSON.stringify(tiles) } });
    try {
      const html = renderToStaticMarkup(<MultiVisualizerDeck telemetry={BUSY} />);
      expect(html.match(/Pulse Spectrum: active/g)).toHaveLength(6);
      expect(html.match(/Active agents: 80%/g)).toHaveLength(6);
      expect(html.match(/class="viz-ribbon"/g)).toHaveLength(18);
      expect(html.match(/× Remove/g)).toHaveLength(5);
      expect(html.match(/Drag to reorder/g)).toHaveLength(6);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("Shared Pulse Spectrum animation clock & IntersectionObserver", () => {
  function makeMockIntersectionObserver() {
    const instances: {
      observed: Set<Element>;
      disconnected: boolean;
      emit: (entries: readonly { target: Element; isIntersecting: boolean }[]) => void;
    }[] = [];

    class MockIntersectionObserver implements IntersectionObserverLike {
      observed = new Set<Element>();
      disconnected = false;
      private readonly callback: IntersectionObserverCallbackLike;
      constructor(callback: IntersectionObserverCallbackLike) {
        this.callback = callback;
        instances.push(this);
      }
      observe(target: Element) {
        this.observed.add(target);
      }
      unobserve(target: Element) {
        this.observed.delete(target);
      }
      disconnect() {
        this.disconnected = true;
        this.observed.clear();
      }
      emit(entries: readonly { target: Element; isIntersecting: boolean }[]) {
        this.callback(entries);
      }
    }

    return { MockIntersectionObserver, instances };
  }

  function makeFakeElements(count: number): Element[] {
    return Array.from({ length: count }, (_, id) => ({ id }) as unknown as Element);
  }

  it("runs 1 shared clock and 1 band calculation per animation tick across a 6-tile deck with identical telemetry", () => {
    vi.useFakeTimers();
    const setIntervalSpy = vi.spyOn(globalThis, "setInterval");
    try {
      const { MockIntersectionObserver, instances } = makeMockIntersectionObserver();
      const computeBands = vi.fn(computeSpectrumBands);
      const elements = makeFakeElements(6);
      const clock = createSharedSpectrumClock({
        telemetry: BUSY,
        motionQuery: { matches: false },
        intersectionObserver: MockIntersectionObserver,
        computeBands,
      });
      const onTickNotify = vi.fn();
      const unsubscribe = clock.subscribe(onTickNotify);

      // Register all 6 tiles using stable per-tile ref callbacks.
      for (let id = 0; id < 6; id++) {
        expect(clock.getTileRef(id)).toBe(clock.getTileRef(id));
        clock.getTileRef(id)(elements[id]);
      }
      clock.sync({ telemetry: BUSY, spectrumTileIds: [0, 1, 2, 3, 4, 5] });
      clock.start();

      // 1 IntersectionObserver observing all 6 tiles; clock waits for confirmed visibility before starting.
      expect(instances).toHaveLength(1);
      expect(instances[0].observed.size).toBe(6);
      expect(setIntervalSpy).toHaveBeenCalledTimes(0);

      // Confirm visibility via IntersectionObserver: 1 shared interval timer starts (not 6).
      instances[0].emit(elements.map((target) => ({ target, isIntersecting: true })));
      expect(setIntervalSpy).toHaveBeenCalledTimes(1);

      // Initial render read by all 6 tiles hits the memoized snapshot.
      const initialSnapshots = elements.map(() => clock.getSpectrum(BUSY));
      expect(new Set(initialSnapshots).size).toBe(1);
      expect(computeBands).toHaveBeenCalledTimes(1);

      // Advance 1 tick: 1 band calculation across all 6 tiles.
      computeBands.mockClear();
      vi.advanceTimersByTime(SPECTRUM_TICK_MS);
      const tick1Snapshots = elements.map(() => clock.getSpectrum(BUSY));
      expect(onTickNotify).toHaveBeenCalledTimes(1);
      expect(computeBands).toHaveBeenCalledTimes(1);
      expect(computeBands).toHaveBeenCalledWith(BUSY, SPECTRUM_BAR_COUNT, clock.getPhase());
      expect(new Set(tick1Snapshots).size).toBe(1);
      expect(tick1Snapshots[0].bands).not.toEqual(initialSnapshots[0].bands);

      // Advance 4 more ticks (5 ticks total): 1 band calculation per tick (not 6 per tick).
      for (let step = 0; step < 4; step++) {
        vi.advanceTimersByTime(SPECTRUM_TICK_MS);
        const reads = elements.map(() => clock.getSpectrum(BUSY));
        expect(new Set(reads).size).toBe(1);
      }
      expect(onTickNotify).toHaveBeenCalledTimes(5);
      expect(computeBands).toHaveBeenCalledTimes(5);
      expect(setIntervalSpy).toHaveBeenCalledTimes(1);

      unsubscribe();
      clock.stop();
      expect(instances[0].disconnected).toBe(true);
    } finally {
      setIntervalSpy.mockRestore();
      vi.useRealTimers();
    }
  });

  it("emits 0 animation ticks when all spectrum tiles are offscreen and resumes cleanly with unchanged readings", () => {
    vi.useFakeTimers();
    try {
      const { MockIntersectionObserver, instances } = makeMockIntersectionObserver();
      const computeBands = vi.fn(computeSpectrumBands);
      const elements = makeFakeElements(6);
      const clock = createSharedSpectrumClock({
        telemetry: BUSY,
        motionQuery: { matches: false },
        intersectionObserver: MockIntersectionObserver,
        computeBands,
      });
      const ticks = vi.fn();
      clock.subscribe(ticks);

      for (let id = 0; id < 6; id++) clock.setTileElement(id, elements[id]);
      clock.sync({ telemetry: BUSY, spectrumTileIds: [0, 1, 2, 3, 4, 5] });
      clock.start();

      // Before any IntersectionObserver entry confirms visibility, emit 0 animation ticks.
      computeBands.mockClear();
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 5);
      expect(ticks).toHaveBeenCalledTimes(0);
      expect(computeBands).toHaveBeenCalledTimes(0);

      // Once a tile reports isIntersecting: true, the shared clock starts cleanly;
      // when it reports isIntersecting: false while sibling tiles are still unreported, it stops again.
      instances[0].emit([{ target: elements[0], isIntersecting: true }]);
      vi.advanceTimersByTime(SPECTRUM_TICK_MS);
      expect(ticks).toHaveBeenCalledTimes(1);
      instances[0].emit([{ target: elements[0], isIntersecting: false }]);
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 3);
      expect(ticks).toHaveBeenCalledTimes(1);

      // Mark all 6 tiles visible and advance 2 ticks.
      ticks.mockClear();
      instances[0].emit(elements.map((target) => ({ target, isIntersecting: true })));
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 2);
      expect(ticks).toHaveBeenCalledTimes(2);

      // Mark 5 of 6 tiles offscreen: 1 visible tile keeps the shared clock running.
      instances[0].emit(elements.slice(0, 5).map((target) => ({ target, isIntersecting: false })));
      vi.advanceTimersByTime(SPECTRUM_TICK_MS);
      expect(ticks).toHaveBeenCalledTimes(3);

      // Mark the final spectrum tile offscreen: ALL spectrum tiles are now offscreen.
      const beforeOffscreen = clock.getSpectrum(BUSY);
      const phaseBeforeOffscreen = clock.getPhase();
      instances[0].emit([{ target: elements[5], isIntersecting: false }]);

      ticks.mockClear();
      computeBands.mockClear();
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 10);
      expect(ticks).toHaveBeenCalledTimes(0);
      expect(computeBands).toHaveBeenCalledTimes(0);
      expect(clock.getPhase()).toBe(phaseBeforeOffscreen);

      // Scroll one tile back into view: readings are immediately unchanged and animation resumes cleanly.
      instances[0].emit([{ target: elements[2], isIntersecting: true }]);
      const onReturn = clock.getSpectrum(BUSY);
      expect(clock.getPhase()).toBe(phaseBeforeOffscreen);
      expect(onReturn).toEqual(beforeOffscreen);
      expect(onReturn.state).toBe(beforeOffscreen.state);
      expect(onReturn.activity).toBe(beforeOffscreen.activity);
      expect(onReturn.rings).toEqual(beforeOffscreen.rings);
      expect(onReturn.bands).toEqual(beforeOffscreen.bands);

      // Next tick advances smoothly from the saved phase with unchanged telemetry readings.
      vi.advanceTimersByTime(SPECTRUM_TICK_MS);
      expect(ticks).toHaveBeenCalledTimes(1);
      expect(computeBands).toHaveBeenCalledTimes(1);
      const afterResumeTick = clock.getSpectrum(BUSY);
      expect(clock.getPhase()).toBeGreaterThan(phaseBeforeOffscreen);
      expect(afterResumeTick.state).toBe(beforeOffscreen.state);
      expect(afterResumeTick.activity).toBe(beforeOffscreen.activity);
      expect(afterResumeTick.rings).toEqual(beforeOffscreen.rings);
      expect(afterResumeTick.bands).not.toEqual(beforeOffscreen.bands);

      // Only non-spectrum tiles visible (e.g. tile 2 switched to charts) stops the clock.
      clock.sync({ telemetry: BUSY, spectrumTileIds: [0, 1, 3, 4, 5] });
      ticks.mockClear();
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 5);
      expect(ticks).toHaveBeenCalledTimes(0);

      clock.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("emits 0 animation ticks when prefers-reduced-motion is enabled and follows live toggles", () => {
    vi.useFakeTimers();
    try {
      const { MockIntersectionObserver, instances } = makeMockIntersectionObserver();
      const listeners = new Set<() => void>();
      const motionQuery = {
        matches: true,
        addEventListener: (_: "change", listener: () => void) => { listeners.add(listener); },
        removeEventListener: (_: "change", listener: () => void) => { listeners.delete(listener); },
      };
      const computeBands = vi.fn(computeSpectrumBands);
      const elements = makeFakeElements(6);
      const clock = createSharedSpectrumClock({
        telemetry: BUSY,
        motionQuery,
        intersectionObserver: MockIntersectionObserver,
        computeBands,
      });
      const ticks = vi.fn();
      clock.subscribe(ticks);

      for (let id = 0; id < 6; id++) clock.setTileElement(id, elements[id]);
      clock.sync({ telemetry: BUSY, spectrumTileIds: [0, 1, 2, 3, 4, 5] });
      clock.start();
      instances[0].emit(elements.map((target) => ({ target, isIntersecting: true })));

      // 0 ticks while reduced motion is initially enabled.
      computeBands.mockClear();
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 10);
      expect(ticks).toHaveBeenCalledTimes(0);
      expect(computeBands).toHaveBeenCalledTimes(0);

      // Disable reduced motion -> resumes cleanly.
      const beforeResume = clock.getSpectrum(BUSY);
      motionQuery.matches = false;
      listeners.forEach((listener) => listener());
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 2);
      expect(ticks).toHaveBeenCalledTimes(2);
      expect(computeBands).toHaveBeenCalledTimes(2);
      expect(clock.getSpectrum(BUSY).rings).toEqual(beforeResume.rings);

      // Re-enable reduced motion -> pauses again with 0 ticks.
      ticks.mockClear();
      computeBands.mockClear();
      motionQuery.matches = true;
      listeners.forEach((listener) => listener());
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 10);
      expect(ticks).toHaveBeenCalledTimes(0);
      expect(computeBands).toHaveBeenCalledTimes(0);

      clock.stop();
      expect(listeners.size).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("falls back safely when IntersectionObserver is unavailable", () => {
    vi.useFakeTimers();
    try {
      const computeBands = vi.fn(computeSpectrumBands);
      const clock = createSharedSpectrumClock({
        telemetry: BUSY,
        motionQuery: { matches: false },
        intersectionObserver: null,
        computeBands,
      });
      const ticks = vi.fn();
      clock.subscribe(ticks);

      clock.sync({ telemetry: BUSY, spectrumTileIds: [0, 1, 2, 3, 4, 5] });
      clock.start();

      computeBands.mockClear();
      vi.advanceTimersByTime(SPECTRUM_TICK_MS * 3);
      expect(ticks).toHaveBeenCalledTimes(3);
      expect(computeBands).toHaveBeenCalledTimes(3);

      clock.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});
