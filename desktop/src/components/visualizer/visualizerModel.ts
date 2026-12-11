// Visualizer model: pure, deterministic, DOM-free logic behind the three live visual modes.
//   obsidian  - Obsidian Graph: force-relaxed node-link graph with degree sizing, hover spotlight, drag, zoom/pan.
//   spectrum  - Pulse Spectrum: harmonic bars + radial rings driven by live fleet telemetry (fail-closed).
//   charts    - Graph Charts: normalized multi-series sparkline/area paths.
// Nothing here touches React, the DOM or the clock, so every rule is unit-testable.

// ---------------------------------------------------------------------------------------------------------
// Modes
// ---------------------------------------------------------------------------------------------------------

export type VisualizerMode = "obsidian" | "spectrum" | "charts";

export const VISUALIZER_MODES: readonly { id: VisualizerMode; label: string }[] = [
  { id: "obsidian", label: "Obsidian Graph" },
  { id: "spectrum", label: "Pulse Spectrum" },
  { id: "charts", label: "Graph Charts" },
];

export const DEFAULT_MODE: VisualizerMode = "obsidian";

export function isVisualizerMode(value: unknown): value is VisualizerMode {
  return VISUALIZER_MODES.some((m) => m.id === value);
}

const finite = (n: unknown): n is number => typeof n === "number" && Number.isFinite(n);
const clamp = (n: number, lo: number, hi: number) => (n < lo ? lo : n > hi ? hi : n);
const clamp01 = (n: number) => clamp(n, 0, 1);
const round2 = (n: number) => Math.round(n * 100) / 100;

// ---------------------------------------------------------------------------------------------------------
// Obsidian Graph
// ---------------------------------------------------------------------------------------------------------

/// Logical canvas the graph is laid out in (SVG viewBox units).
export const VIEW_W = 720;
export const VIEW_H = 420;
export const GRAPH_PAD = 28;

export const MIN_ZOOM = 0.2;
export const MAX_ZOOM = 2.2;
export const ZOOM_STEP = 0.15;
export const DEFAULT_ZOOM = 1;
export const FIT_PADDING = 36;

/// Opacity of a node/edge outside the hovered node's neighbourhood.
export const DIM_OPACITY = 0.18;
export const LIT_OPACITY = 1;
/// Resting edge opacity while nothing is hovered or focused.
export const BASE_EDGE_OPACITY = 0.5;

const NODE_BASE_RADIUS = 6;
const NODE_DEGREE_GAIN = 3.2;
const NODE_MAX_RADIUS = 22;
const RELAX_ITERATIONS = 140;

export interface VisualizerSeedNode {
  id: string;
  label: string;
  /// Optional category, used only for styling.
  group?: string;
}

export interface VisualizerSeedEdge {
  source: string;
  target: string;
}

export interface VisualizerSeed {
  nodes: readonly VisualizerSeedNode[];
  edges: readonly VisualizerSeedEdge[];
}

export interface VisualizerNode {
  id: string;
  label: string;
  group: string;
  x: number;
  y: number;
  /// Number of distinct neighbours.
  degree: number;
  /// Degree-based drawing radius.
  radius: number;
}

export interface VisualizerEdge {
  id: string;
  source: string;
  target: string;
}

export interface VisualizerGraph {
  nodes: readonly VisualizerNode[];
  edges: readonly VisualizerEdge[];
}

export interface GraphBounds {
  width: number;
  height: number;
  pad: number;
}

export const DEFAULT_BOUNDS: GraphBounds = { width: VIEW_W, height: VIEW_H, pad: GRAPH_PAD };

export const EMPTY_GRAPH: VisualizerGraph = { nodes: [], edges: [] };

export function nodeRadius(degree: number): number {
  const d = finite(degree) && degree > 0 ? degree : 0;
  return Math.min(NODE_MAX_RADIUS, NODE_BASE_RADIUS + Math.sqrt(d) * NODE_DEGREE_GAIN);
}

/// Stable 0..1 pseudo-random from an integer, so the layout is identical on every run.
function unit(seed: number): number {
  const x = Math.sin(seed * 12.9898 + 78.233) * 43758.5453;
  return x - Math.floor(x);
}

/// Build the graph: dedupe nodes, drop self-loops / duplicate / dangling edges, size by degree and relax
/// positions with a small deterministic force simulation.
export function buildVisualizerGraph(seed: VisualizerSeed | null | undefined, bounds: GraphBounds = DEFAULT_BOUNDS): VisualizerGraph {
  if (!seed || seed.nodes.length === 0) return EMPTY_GRAPH;
  const ids = new Set<string>();
  const seeds: VisualizerSeedNode[] = [];
  for (const n of seed.nodes) {
    if (!n || typeof n.id !== "string" || ids.has(n.id)) continue;
    ids.add(n.id);
    seeds.push(n);
  }

  const seen = new Set<string>();
  const edges: VisualizerEdge[] = [];
  for (const e of seed.edges ?? []) {
    if (!e || e.source === e.target || !ids.has(e.source) || !ids.has(e.target)) continue;
    const key = e.source < e.target ? `${e.source}\u0000${e.target}` : `${e.target}\u0000${e.source}`;
    if (seen.has(key)) continue;
    seen.add(key);
    edges.push({ id: `${e.source}->${e.target}`, source: e.source, target: e.target });
  }

  const neighbours = new Map<string, Set<string>>(seeds.map((n) => [n.id, new Set<string>()]));
  for (const e of edges) {
    neighbours.get(e.source)?.add(e.target);
    neighbours.get(e.target)?.add(e.source);
  }

  const cx = bounds.width / 2;
  const cy = bounds.height / 2;
  const ring = Math.min(bounds.width, bounds.height) / 2 - bounds.pad;
  const pos = seeds.map((_, i) => {
    const a = (i / seeds.length) * Math.PI * 2 + unit(i + 1) * 0.5;
    const r = ring * (0.55 + unit(i + 101) * 0.4);
    return { x: cx + Math.cos(a) * r * (bounds.width / bounds.height) * 0.8, y: cy + Math.sin(a) * r };
  });
  const index = new Map(seeds.map((n, i) => [n.id, i]));
  const area = bounds.width * bounds.height;
  const k = Math.sqrt(area / seeds.length) * 0.7;

  for (let step = 0; step < RELAX_ITERATIONS; step++) {
    const temp = 1 - step / RELAX_ITERATIONS;
    const dx = new Array<number>(seeds.length).fill(0);
    const dy = new Array<number>(seeds.length).fill(0);
    for (let i = 0; i < seeds.length; i++) {
      for (let j = i + 1; j < seeds.length; j++) {
        let vx = pos[i].x - pos[j].x;
        let vy = pos[i].y - pos[j].y;
        let d = Math.hypot(vx, vy);
        if (d < 0.01) {
          vx = unit(i * 31 + j) - 0.5;
          vy = unit(j * 17 + i) - 0.5;
          d = 0.01;
        }
        const f = (k * k) / d;
        dx[i] += (vx / d) * f; dy[i] += (vy / d) * f;
        dx[j] -= (vx / d) * f; dy[j] -= (vy / d) * f;
      }
    }
    for (const e of edges) {
      const i = index.get(e.source)!;
      const j = index.get(e.target)!;
      const vx = pos[i].x - pos[j].x;
      const vy = pos[i].y - pos[j].y;
      const d = Math.max(0.01, Math.hypot(vx, vy));
      const f = (d * d) / k;
      dx[i] -= (vx / d) * f; dy[i] -= (vy / d) * f;
      dx[j] += (vx / d) * f; dy[j] += (vy / d) * f;
    }
    const maxMove = 24 * temp + 0.5;
    for (let i = 0; i < seeds.length; i++) {
      dx[i] += (cx - pos[i].x) * 0.6; dy[i] += (cy - pos[i].y) * 0.6;
      const m = Math.hypot(dx[i], dy[i]);
      const s = m > maxMove ? maxMove / m : 1;
      pos[i].x = clamp(pos[i].x + dx[i] * s, bounds.pad, bounds.width - bounds.pad);
      pos[i].y = clamp(pos[i].y + dy[i] * s, bounds.pad, bounds.height - bounds.pad);
    }
  }

  const nodes = seeds.map((n, i): VisualizerNode => {
    const degree = neighbours.get(n.id)?.size ?? 0;
    return { id: n.id, label: n.label, group: n.group ?? "default", x: round2(pos[i].x), y: round2(pos[i].y), degree, radius: round2(nodeRadius(degree)) };
  });
  return { nodes, edges };
}

/// The node plus its 1-hop neighbours. Unknown id -> empty set.
export function getConnectedIds(graph: VisualizerGraph, id: string | null | undefined): ReadonlySet<string> {
  const out = new Set<string>();
  if (id == null || !graph.nodes.some((n) => n.id === id)) return out;
  out.add(id);
  for (const e of graph.edges) {
    if (e.source === id) out.add(e.target);
    else if (e.target === id) out.add(e.source);
  }
  return out;
}

/// Opacity of a node under the spotlight: the active node and its 1-hop neighbours stay lit, others dim.
export function nodeOpacity(graph: VisualizerGraph, activeId: string | null | undefined, nodeId: string): number {
  if (activeId == null) return LIT_OPACITY;
  const connected = getConnectedIds(graph, activeId);
  if (connected.size === 0) return LIT_OPACITY; // stale active id: never dim everything
  return connected.has(nodeId) ? LIT_OPACITY : DIM_OPACITY;
}

/// Opacity of an edge: only edges touching the active node glow; the rest dim. Resting opacity when idle.
export function edgeOpacity(graph: VisualizerGraph, activeId: string | null | undefined, edge: VisualizerEdge): number {
  if (activeId == null || !graph.nodes.some((n) => n.id === activeId)) return BASE_EDGE_OPACITY;
  return edge.source === activeId || edge.target === activeId ? LIT_OPACITY : DIM_OPACITY;
}

/// Move one node (drag / keyboard nudge), clamped to the canvas. Immutable; returns the same graph reference when
/// the id is unknown or the target is not finite.
export function moveNode(graph: VisualizerGraph, id: string, x: number, y: number, bounds: GraphBounds = DEFAULT_BOUNDS): VisualizerGraph {
  if (!finite(x) || !finite(y) || !graph.nodes.some((n) => n.id === id)) return graph;
  const nx = round2(clamp(x, bounds.pad, bounds.width - bounds.pad));
  const ny = round2(clamp(y, bounds.pad, bounds.height - bounds.pad));
  return { ...graph, nodes: graph.nodes.map((n) => (n.id === id ? { ...n, x: nx, y: ny } : n)) };
}

export interface ViewState {
  zoom: number;
  panX: number;
  panY: number;
}

export const DEFAULT_VIEW: ViewState = { zoom: DEFAULT_ZOOM, panX: 0, panY: 0 };

export function clampZoom(zoom: number): number {
  return finite(zoom) ? clamp(zoom, MIN_ZOOM, MAX_ZOOM) : DEFAULT_ZOOM;
}

/// Back to 100% zoom with no pan.
export function resetView(): ViewState {
  return { ...DEFAULT_VIEW };
}

/// Change zoom while keeping a viewport point (default: its centre) fixed on screen.
export function zoomView(view: ViewState, nextZoom: number, center: { x: number; y: number } = { x: VIEW_W / 2, y: VIEW_H / 2 }): ViewState {
  const zoom = clampZoom(nextZoom);
  const ratio = zoom / view.zoom;
  return { zoom, panX: round2(center.x - (center.x - view.panX) * ratio), panY: round2(center.y - (center.y - view.panY) * ratio) };
}

export function panView(view: ViewState, dx: number, dy: number): ViewState {
  if (!finite(dx) || !finite(dy)) return view;
  return { ...view, panX: round2(view.panX + dx), panY: round2(view.panY + dy) };
}

/// Zoom and pan so every node fits inside the viewport with padding ("Fit All").
export function fitAll(graph: VisualizerGraph, viewport: { width: number; height: number } = { width: VIEW_W, height: VIEW_H }, padding: number = FIT_PADDING): ViewState {
  if (graph.nodes.length === 0) return resetView();
  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  for (const n of graph.nodes) {
    minX = Math.min(minX, n.x - n.radius); maxX = Math.max(maxX, n.x + n.radius);
    minY = Math.min(minY, n.y - n.radius); maxY = Math.max(maxY, n.y + n.radius);
  }
  const bw = Math.max(1, maxX - minX);
  const bh = Math.max(1, maxY - minY);
  const zoom = clampZoom(Math.min((viewport.width - padding * 2) / bw, (viewport.height - padding * 2) / bh));
  return {
    zoom,
    panX: round2(viewport.width / 2 - ((minX + maxX) / 2) * zoom),
    panY: round2(viewport.height / 2 - ((minY + maxY) / 2) * zoom),
  };
}

// ---------------------------------------------------------------------------------------------------------
// Pulse Spectrum
// ---------------------------------------------------------------------------------------------------------

/// Live fleet telemetry. Every field is nullable: `null`/missing means "unknown", never zero.
export interface VisualizerTelemetry {
  activeAgents?: number | null;
  tokensPerMin?: number | null;
  /// 0..1
  cacheHitRatio?: number | null;
  gateQueueDepth?: number | null;
  burnMode?: boolean | null;
}

export const DEFAULT_BAR_COUNT = 32;
export const MAX_BAR_COUNT = 128;
/// Values at which each telemetry input saturates its normalized 0..1 range.
export const AGENTS_FULL = 30;
export const TOKENS_PER_MIN_FULL = 200_000;
export const QUEUE_FULL = 20;
/// Activity below this (and no burn) reads as idle.
export const IDLE_THRESHOLD = 0.04;
export const SPECTRUM_PHASE_STEP = 0.35;

const ACTIVITY_WEIGHTS = { agents: 0.35, tokens: 0.35, queue: 0.15, burn: 0.15 } as const;
const IDLE_BASE = 0.14;
const IDLE_SWING = 0.06;
const ACTIVE_FLOOR = 0.2;
const BURN_BOOST = 0.1;
const CACHE_TILT = 0.4;
const NEUTRAL_CACHE = 0.75;
const TWO_PI = Math.PI * 2;
/// Every phase multiplier in the spectrum (1, 1.7, 2.3) is a whole number at 10 turns, so wrapping the phase at
/// this period keeps the animation seamless while bounding the argument (huge phases never overflow to Infinity/NaN).
const PHASE_PERIOD = TWO_PI * 10;

function wrapPhase(phase: number): number {
  if (!finite(phase)) return 0;
  const wrapped = ((phase % PHASE_PERIOD) + PHASE_PERIOD) % PHASE_PERIOD;
  return finite(wrapped) ? wrapped : 0;
}

export type SpectrumState = "unavailable" | "idle" | "active";

export interface SpectrumRing {
  key: "agents" | "throughput" | "cache" | "queue";
  label: string;
  /// Normalized 0..1, or null when that input is unknown.
  value: number | null;
}

export interface SpectrumResult {
  state: SpectrumState;
  /// Set when no activity input is usable: the UI must say so instead of drawing a "live" flat line.
  telemetryUnavailable: boolean;
  /// `barCount` values in 0..1. Empty when telemetry is unavailable: missing data is never drawn or exposed as 0.
  bands: number[];
  rings: SpectrumRing[];
  /// 0..1 overall activity (0 when idle); null when telemetry is unavailable.
  activity: number | null;
}

function norm(value: unknown, full: number): number | null {
  return finite(value) ? clamp01(Math.max(0, value) / full) : null;
}

export function normalizeBarCount(count: number): number {
  return finite(count) ? clamp(Math.floor(count), 1, MAX_BAR_COUNT) : DEFAULT_BAR_COUNT;
}

/// Compute the spectrum. Unknown telemetry fails closed (`telemetryUnavailable`, no bands, null activity); idle telemetry draws
/// a smooth ambient wave; active/burn telemetry draws energetic harmonic peaks. Deterministic for a given phase.
export function computeSpectrumBands(telemetry: VisualizerTelemetry | null | undefined, barCount: number = DEFAULT_BAR_COUNT, phase: number = 0): SpectrumResult {
  const n = normalizeBarCount(barCount);
  const t = telemetry ?? {};
  const agents = norm(t.activeAgents, AGENTS_FULL);
  const tokens = norm(t.tokensPerMin, TOKENS_PER_MIN_FULL);
  const queue = norm(t.gateQueueDepth, QUEUE_FULL);
  const cache = finite(t.cacheHitRatio) ? clamp01(t.cacheHitRatio) : null;
  const burn = typeof t.burnMode === "boolean" ? (t.burnMode ? 1 : 0) : null;

  const rings: SpectrumRing[] = [
    { key: "agents", label: "Active agents", value: agents },
    { key: "throughput", label: "Tokens per minute", value: tokens },
    { key: "cache", label: "Cache hit ratio", value: cache },
    { key: "queue", label: "Gate queue depth", value: queue },
  ];

  const known: [number, number][] = [];
  if (agents != null) known.push([agents, ACTIVITY_WEIGHTS.agents]);
  if (tokens != null) known.push([tokens, ACTIVITY_WEIGHTS.tokens]);
  if (queue != null) known.push([queue, ACTIVITY_WEIGHTS.queue]);
  if (burn != null) known.push([burn, ACTIVITY_WEIGHTS.burn]);
  if (known.length === 0) {
    return { state: "unavailable", telemetryUnavailable: true, bands: [], rings, activity: null };
  }

  const weight = known.reduce((s, [, w]) => s + w, 0);
  const activity = clamp01(known.reduce((s, [v, w]) => s + v * w, 0) / weight);
  const isActive = burn === 1 || activity >= IDLE_THRESHOLD;
  const p = wrapPhase(phase);
  const bands: number[] = [];

  if (!isActive) {
    for (let i = 0; i < n; i++) {
      const pos = n === 1 ? 0 : i / (n - 1);
      bands.push(round2(IDLE_BASE + IDLE_SWING * Math.sin(p + pos * TWO_PI * 1.5)) );
    }
    return { state: "idle", telemetryUnavailable: false, bands, rings, activity: 0 };
  }

  const amp = clamp01(0.3 + 0.7 * activity + (burn === 1 ? BURN_BOOST : 0));
  const bass = cache ?? NEUTRAL_CACHE;
  for (let i = 0; i < n; i++) {
    const pos = n === 1 ? 0 : i / (n - 1);
    const harmonic =
      0.5 * Math.sin(TWO_PI * 2 * pos + p) +
      0.3 * Math.sin(TWO_PI * 5 * pos + p * 1.7 + 1) +
      0.2 * Math.sin(TWO_PI * 11 * pos + p * 2.3 + 2);
    const h = (harmonic + 1) / 2;
    const tilt = 1 - CACHE_TILT * (1 - bass) * pos;
    bands.push(round2(clamp01(ACTIVE_FLOOR + amp * (1 - ACTIVE_FLOOR) * h * tilt)));
  }
  return { state: "active", telemetryUnavailable: false, bands, rings, activity: round2(activity) };
}

// ---------------------------------------------------------------------------------------------------------
// Graph Charts
// ---------------------------------------------------------------------------------------------------------

export const CHART_W = 240;
export const CHART_H = 80;
export const CHART_PAD = 6;
const FLAT_EPSILON = 1e-9;

export type SeriesState = "empty" | "single" | "flat" | "ok";

export interface SeriesPath {
  state: SeriesState;
  /// SVG path `d` for the line ("" when empty).
  line: string;
  /// SVG path `d` for the filled area under the line ("" unless there are >= 2 points).
  area: string;
  points: { x: number; y: number }[];
  min: number;
  max: number;
}

export interface SeriesOptions {
  /// Fixed axis range (e.g. 0..1 for a ratio); defaults to the data range.
  min?: number;
  max?: number;
  pad?: number;
}

/// Clamp to 0..1; a non-finite ratio falls back to mid height instead of poisoning the path.
const ratio01 = (n: number) => (finite(n) ? clamp01(n) : 0.5);

const EMPTY_SERIES: SeriesPath = { state: "empty", line: "", area: "", points: [], min: 0, max: 0 };

/// Normalize values into an SVG line + area path. Non-finite values are dropped; empty -> "empty", one value ->
/// "single" (one point, no fabricated trend), zero span -> "flat" (drawn at mid height). Never divides by zero.
export function computeSeriesPath(values: readonly number[] | null | undefined, width: number = CHART_W, height: number = CHART_H, options: SeriesOptions = {}): SeriesPath {
  if (!finite(width) || !finite(height) || width <= 0 || height <= 0) return EMPTY_SERIES;
  const data = (values ?? []).filter(finite);
  if (data.length === 0) return EMPTY_SERIES;
  const pad = finite(options.pad) ? Math.max(0, Math.min(options.pad, Math.min(width, height) / 2 - 0.5)) : Math.min(CHART_PAD, Math.min(width, height) / 4);
  const lo = finite(options.min) ? options.min : Math.min(...data);
  const hiRaw = finite(options.max) ? options.max : Math.max(...data);
  const hi = hiRaw < lo ? lo : hiRaw;
  // Work in halves so `hi - lo` cannot overflow on extreme finite values like +/-Number.MAX_VALUE.
  const halfSpan = hi / 2 - lo / 2;
  const flat = !finite(halfSpan) || halfSpan * 2 <= FLAT_EPSILON;
  const innerW = width - pad * 2;
  const innerH = height - pad * 2;
  const points = data.map((v, i) => ({
    x: round2(data.length === 1 ? width / 2 : pad + (i / (data.length - 1)) * innerW),
    y: round2(flat ? height / 2 : pad + (1 - ratio01((v / 2 - lo / 2) / halfSpan)) * innerH),
  }));
  const state: SeriesState = data.length === 1 ? "single" : flat ? "flat" : "ok";
  const line = points.map((p, i) => `${i === 0 ? "M" : "L"}${p.x} ${p.y}`).join(" ");
  const area = points.length >= 2 ? `${line} L${points[points.length - 1].x} ${height - pad} L${points[0].x} ${height - pad} Z` : "";
  return { state, line, area, points, min: lo, max: hi };
}

export interface VisualizerHistory {
  throughput?: readonly number[] | null;
  concurrency?: readonly number[] | null;
  cacheHit?: readonly number[] | null;
}

export interface ChartSeriesDef {
  key: keyof VisualizerHistory;
  label: string;
  unit: string;
  /// Fixed axis range, or undefined to fit the data.
  range?: { min: number; max: number };
}

export const CHART_SERIES: readonly ChartSeriesDef[] = [
  { key: "throughput", label: "Live throughput", unit: "tok/min" },
  { key: "concurrency", label: "Concurrency", unit: "agents" },
  { key: "cacheHit", label: "Cache hit ratio", unit: "", range: { min: 0, max: 1 } },
];

/// Latest finite value formatted for the chart header; "–" when there is none (never a fake 0).
export function formatLatest(def: ChartSeriesDef, values: readonly number[] | null | undefined): string {
  const data = (values ?? []).filter(finite);
  if (data.length === 0) return "–";
  const v = data[data.length - 1];
  if (def.key === "cacheHit") return `${Math.round(clamp01(v) * 100)}%`;
  return Math.abs(v) >= 1000 ? `${(v / 1000).toFixed(1)}k` : String(Math.round(v * 10) / 10);
}
