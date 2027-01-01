// Visualizer: one panel, three live modes - Obsidian Graph (hover-spotlight node-link graph with drag, zoom, pan),
// Pulse Spectrum (telemetry-driven aurora ribbons + radial rings) and Graph Charts (sparkline/area series).
// Pure React + SVG: no innerHTML, no external deps, animation off under prefers-reduced-motion.

import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type ReactNode, type PointerEvent as ReactPointerEvent } from "react";
import {
  CHART_H, CHART_SERIES, CHART_W, DEFAULT_MODE, DEFAULT_VIEW, MAX_ZOOM, MIN_ZOOM, SPECTRUM_PHASE_STEP, VIEW_H, VIEW_W, VISUALIZER_MODES, ZOOM_STEP,
  buildVisualizerGraph, clampZoom, computeSeriesPath, computeSpectrumBands, edgeOpacity, fitAll, formatLatest, moveNode, nodeOpacity, panView,
  resetView, zoomView,
  type SpectrumResult, type ViewState, type VisualizerGraph, type VisualizerHistory, type VisualizerMode, type VisualizerSeed, type VisualizerTelemetry,
} from "./visualizerModel";
import "./visualizer.css";

/// Pixels a node moves per arrow-key press (keyboard alternative to dragging).
export const KEY_NUDGE = 12;
const NUDGE_KEYS: Record<string, [number, number]> = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };
export const SPECTRUM_BAR_COUNT = 40;
export const SPECTRUM_TICK_MS = 32;
const RING_BASE_R = 34;
const RING_STEP = 16;
const SPECTRUM_VIEW_W = 720;
const SPECTRUM_VIEW_H = 240;

const percent = (zoom: number) => `${Math.round(zoom * 100)}%`;

// ---------------------------------------------------------------------------------------------------------
// Toolbar
// ---------------------------------------------------------------------------------------------------------

export interface VisualizerToolbarProps {
  mode: VisualizerMode;
  onMode: (mode: VisualizerMode) => void;
  zoom: number;
  onZoom: (zoom: number) => void;
  onFit: () => void;
  onReset: () => void;
  idPrefix: string;
  actions?: ReactNode;
}

export function VisualizerToolbar({ mode, onMode, zoom, onZoom, onFit, onReset, idPrefix, actions }: VisualizerToolbarProps) {
  return (
    <div className="viz-toolbar">
      <div className="viz-controls">
        <select
          className="viz-select"
          id={idPrefix}
          aria-label="Visualizer mode"
          value={mode}
          onChange={(e) => {
            const selected = VISUALIZER_MODES.find((option) => option.id === e.currentTarget.value);
            if (selected) onMode(selected.id);
          }}
        >
          {VISUALIZER_MODES.map((option) => <option key={option.id} value={option.id}>{option.label}</option>)}
        </select>
        {actions}
      </div>
      {mode === "obsidian" && (
        <div className="viz-zoom" role="group" aria-label="Zoom controls">
          <button type="button" className="viz-btn" aria-label="Zoom out" disabled={zoom <= MIN_ZOOM} onClick={() => onZoom(zoom - ZOOM_STEP)}>−</button>
          <input
            className="viz-zoom-range"
            type="range"
            aria-label="Zoom level"
            min={Math.round(MIN_ZOOM * 100)}
            max={Math.round(MAX_ZOOM * 100)}
            step={5}
            value={Math.round(zoom * 100)}
            onChange={(e) => onZoom(Number(e.currentTarget.value) / 100)}
          />
          <button type="button" className="viz-btn" aria-label="Zoom in" disabled={zoom >= MAX_ZOOM} onClick={() => onZoom(zoom + ZOOM_STEP)}>+</button>
          <output className="viz-zoom-value" aria-live="polite">{percent(zoom)}</output>
          <button type="button" className="viz-btn" onClick={onFit}>Fit All</button>
          <button type="button" className="viz-btn" onClick={onReset}>Reset</button>
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------------------------------------
// Obsidian Graph view
// ---------------------------------------------------------------------------------------------------------

export interface ObsidianGraphViewProps {
  graph: VisualizerGraph;
  view: ViewState;
  /// Node currently hovered, focused or dragged (drives the spotlight).
  activeId: string | null;
  onHover?: (id: string | null) => void;
  onFocusNode?: (id: string | null) => void;
  onNodeKeyDown?: (id: string, e: KeyboardEvent<SVGGElement>) => void;
  onNodePointerDown?: (id: string, e: ReactPointerEvent<SVGGElement>) => void;
}

export function ObsidianGraphView({ graph, view, activeId, onHover, onFocusNode, onNodeKeyDown, onNodePointerDown }: ObsidianGraphViewProps) {
  if (graph.nodes.length === 0) {
    return <p className="viz-empty" role="status">No graph data yet. Nodes appear here as soon as the fleet reports links.</p>;
  }
  const byId = new Map(graph.nodes.map((n) => [n.id, n]));
  return (
    <g className="viz-graph" transform={`translate(${view.panX} ${view.panY}) scale(${view.zoom})`}>
      {graph.edges.map((e) => {
        const a = byId.get(e.source)!;
        const b = byId.get(e.target)!;
        const op = edgeOpacity(graph, activeId, e);
        return (
          <line
            key={e.id}
            className={`viz-edge${activeId != null && (e.source === activeId || e.target === activeId) ? " viz-edge--lit" : ""}`}
            x1={a.x} y1={a.y} x2={b.x} y2={b.y}
            opacity={op}
            data-edge={e.id}
          />
        );
      })}
      {graph.nodes.map((n) => {
        const op = nodeOpacity(graph, activeId, n.id);
        return (
          <g
            key={n.id}
            className={`viz-node viz-node--${n.group}${activeId === n.id ? " viz-node--active" : ""}`}
            transform={`translate(${n.x} ${n.y})`}
            opacity={op}
            data-node={n.id}
            data-dimmed={op < 1 ? "true" : "false"}
            tabIndex={0}
            role="button"
            aria-label={`${n.label}, ${n.degree} ${n.degree === 1 ? "connection" : "connections"}. Arrow keys move it.`}
            onPointerEnter={onHover ? () => onHover(n.id) : undefined}
            onPointerLeave={onHover ? () => onHover(null) : undefined}
            onFocus={onFocusNode ? () => onFocusNode(n.id) : undefined}
            onBlur={onFocusNode ? () => onFocusNode(null) : undefined}
            onKeyDown={onNodeKeyDown ? (e) => onNodeKeyDown(n.id, e) : undefined}
            onPointerDown={onNodePointerDown ? (e) => onNodePointerDown(n.id, e) : undefined}
          >
            <circle className="viz-node-dot" r={n.radius} />
            <text className="viz-node-label" y={n.radius + 13} textAnchor="middle">{n.label}</text>
          </g>
        );
      })}
    </g>
  );
}

// ---------------------------------------------------------------------------------------------------------
// Pulse Spectrum view
// ---------------------------------------------------------------------------------------------------------

function ribbonPath(bands: number[], layer: number): string {
  const points = bands.map((band, index) => ({
    x: 14 + (index / Math.max(1, bands.length - 1)) * 484,
    y: 126 + layer * 13 - 96 * (bands[(index + layer * 2) % bands.length] + band) / 2,
  }));
  const curve = (edge: typeof points) => edge.slice(1).map((point, index) => {
    const previous = edge[index];
    const before = edge[index - 1] ?? previous;
    const after = edge[index + 2] ?? point;
    const first = { x: previous.x + (point.x - before.x) / 6, y: previous.y + (point.y - before.y) / 6 };
    const second = { x: point.x - (after.x - previous.x) / 6, y: point.y - (after.y - previous.y) / 6 };
    return `C${first.x.toFixed(1)} ${first.y.toFixed(1)} ${second.x.toFixed(1)} ${second.y.toFixed(1)} ${point.x.toFixed(1)} ${point.y.toFixed(1)}`;
  }).join(" ");
  if (!points.length) return "";
  const lower = points.map((point, index) => ({
    x: point.x,
    y: point.y + 3 + (16 + bands[index] * 34) * Math.sin(Math.PI * index / Math.max(1, points.length - 1)),
  })).reverse();
  return `M${points[0].x} ${points[0].y} ${curve(points)} L${lower[0].x} ${lower[0].y} ${curve(lower)} Z`;
}

export function SpectrumView({ result }: { result: SpectrumResult }) {
  const unavailable = result.telemetryUnavailable || result.activity === null;
  const gradientId = useId();
  const ringCx = SPECTRUM_VIEW_W * 0.82;
  const ringCy = SPECTRUM_VIEW_H / 2;
  const summary = result.activity === null || result.telemetryUnavailable
    ? "Pulse Spectrum: telemetry unavailable"
    : `Pulse Spectrum: ${result.state}, activity ${Math.round(result.activity * 100)}%`;
  return (
    <div className="viz-spectrum" data-state={result.state}>
      <svg className="viz-svg viz-svg--spectrum" viewBox={`0 0 ${SPECTRUM_VIEW_W} ${SPECTRUM_VIEW_H}`} role="img" aria-label={summary}>
        {!unavailable && (
          <g className="viz-aurora">
            <defs>
              <linearGradient id={gradientId}>
                <stop offset="0" stopColor="#5e73ff" stopOpacity="0.28" />
                <stop offset="0.46" stopColor="#ad79ff" />
                <stop offset="0.78" stopColor="#65f3d5" />
                <stop offset="1" stopColor="#70acff" stopOpacity="0.16" />
              </linearGradient>
            </defs>
            {[0, 1, 2].map((layer) => (
              <path key={layer} className="viz-ribbon" d={ribbonPath(result.bands, layer)}
                fill={`url(#${gradientId})`} stroke={`url(#${gradientId})`} opacity={0.38 - layer * 0.09} />
            ))}
          </g>
        )}
        <g className="viz-rings">
          {result.rings.map((r, i) => {
            const radius = RING_BASE_R + i * RING_STEP;
            const circ = 2 * Math.PI * radius;
            // Unavailable telemetry means every ring is unknown: never emit a numeric value (e.g. a bare 0) beside the notice.
            const value = unavailable ? null : r.value;
            return (
              <g key={r.key} data-ring={r.key} data-value={value == null ? "unknown" : value}>
                <circle className="viz-ring-track" cx={ringCx} cy={ringCy} r={radius} />
                {value != null && (
                  <circle
                    className="viz-ring-value"
                    cx={ringCx} cy={ringCy} r={radius}
                    strokeDasharray={`${(value * circ).toFixed(2)} ${circ.toFixed(2)}`}
                    transform={`rotate(-90 ${ringCx} ${ringCy})`}
                  />
                )}
              </g>
            );
          })}
        </g>
      </svg>
      {unavailable ? (
        <p className="viz-empty" role="status">Telemetry unavailable.</p>
      ) : (
        <ul className="viz-legend" aria-label="Spectrum inputs">
          {result.rings.map((r) => (
            <li key={r.key}><span className={`viz-swatch viz-swatch--${r.key}`} aria-hidden="true" />{r.label}: {r.value == null ? "unknown" : `${Math.round(r.value * 100)}%`}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------------------------------------
// Graph Charts view
// ---------------------------------------------------------------------------------------------------------

export function ChartsView({ history }: { history: VisualizerHistory | null | undefined }) {
  return (
    <div className="viz-charts">
      {CHART_SERIES.map((def) => {
        const values = history?.[def.key] ?? null;
        const path = computeSeriesPath(values, CHART_W, CHART_H, def.range);
        const last = path.points[path.points.length - 1];
        return (
          <figure key={def.key} className="viz-chart" data-series={def.key} data-state={path.state}>
            <figcaption className="viz-chart-head">
              <span>{def.label}</span>
              <strong>{formatLatest(def, values)}</strong>
            </figcaption>
            <svg className="viz-svg viz-svg--chart" viewBox={`0 0 ${CHART_W} ${CHART_H}`} role="img" aria-label={`${def.label}, ${path.state === "empty" ? "no data" : `${path.points.length} ${path.points.length === 1 ? "sample" : "samples"}, latest ${[formatLatest(def, values), def.unit].filter(Boolean).join(" ")}`}`}>
              {path.area && <path className={`viz-area viz-area--${def.key}`} d={path.area} />}
              {path.points.length >= 2 && <path className={`viz-line viz-line--${def.key}`} d={path.line} fill="none" />}
              {last && <circle className={`viz-dot viz-dot--${def.key}`} cx={last.x} cy={last.y} r={3} />}
            </svg>
            {path.state === "empty" && <p className="viz-empty viz-empty--chart" role="status">No data yet</p>}
          </figure>
        );
      })}
    </div>
  );
}

// ---------------------------------------------------------------------------------------------------------
// Panel
// ---------------------------------------------------------------------------------------------------------

export interface VisualizerPanelProps {
  seed?: VisualizerSeed | null;
  telemetry?: VisualizerTelemetry | null;
  history?: VisualizerHistory | null;
  title?: string;
  initialMode?: VisualizerMode;
  /// Node hovered on first render (tests, deep links).
  initialHoveredId?: string | null;
  initialZoom?: number;
  /// Fixed spectrum phase; leaves animation off (tests, screenshots).
  spectrumPhase?: number;
}

interface VisualizerTileProps extends VisualizerPanelProps {
  mode?: VisualizerMode;
  onMode?: (mode: VisualizerMode) => void;
  actions?: ReactNode;
  showHeader?: boolean;
  /// Precomputed spectrum from a shared deck clock; skips per-tile timers and band calculation.
  sharedSpectrum?: SpectrumResult;
}

type Drag =
  | { kind: "node"; pointerId: number; id: string; offsetX: number; offsetY: number }
  | { kind: "pan"; pointerId: number; x: number; y: number };

const REDUCED_MOTION_QUERY = "(prefers-reduced-motion: reduce)";

export type MotionQuery = Pick<MediaQueryList, "matches"> & {
  addEventListener?: (type: "change", listener: () => void) => void;
  removeEventListener?: (type: "change", listener: () => void) => void;
};

function reducedMotionQuery(): MotionQuery | null {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" ? window.matchMedia(REDUCED_MOTION_QUERY) : null;
}

/// Tick `onTick` every `intervalMs` unless the user prefers reduced motion. Follows live OS preference changes
/// (pausing/resuming while open). Returns a cleanup that stops the timer and unsubscribes.
export function startSpectrumAnimation(onTick: () => void, intervalMs: number, query: MotionQuery | null = reducedMotionQuery()): () => void {
  let timer: ReturnType<typeof setInterval> | undefined;
  const stop = () => {
    if (timer !== undefined) clearInterval(timer);
    timer = undefined;
  };
  const sync = () => {
    stop();
    if (!query?.matches) timer = setInterval(onTick, intervalMs);
  };
  sync();
  query?.addEventListener?.("change", sync);
  return () => {
    stop();
    query?.removeEventListener?.("change", sync);
  };
}

export function VisualizerPanel({
  seed = null, telemetry = null, history = null, title = "Visualizer", initialMode = DEFAULT_MODE, initialHoveredId = null, initialZoom, spectrumPhase,
  mode: controlledMode, onMode, actions, showHeader = true, sharedSpectrum,
}: VisualizerTileProps) {
  const idPrefix = useId();
  const [localMode, setMode] = useState<VisualizerMode>(initialMode);
  const mode = controlledMode ?? localMode;
  const [view, setView] = useState<ViewState>({ ...DEFAULT_VIEW, zoom: clampZoom(initialZoom ?? DEFAULT_VIEW.zoom) });
  const [hovered, setHovered] = useState<string | null>(initialHoveredId);
  const [focused, setFocused] = useState<string | null>(null);
  const [dragging, setDragging] = useState<string | null>(null);
  const [phase, setPhase] = useState(spectrumPhase ?? 0);
  const base = useMemo(() => buildVisualizerGraph(seed), [seed]);
  const [moved, setMoved] = useState<{ base: VisualizerGraph; graph: VisualizerGraph }>({ base, graph: base });
  const graph = moved.base === base ? moved.graph : base;
  const svgRef = useRef<SVGSVGElement>(null);
  const drag = useRef<Drag | null>(null);
  const graphRef = useRef(graph);
  graphRef.current = graph;

  const activeId = dragging ?? hovered ?? focused;
  const spectrum = useMemo(
    () => sharedSpectrum ?? (mode === "spectrum" ? computeSpectrumBands(telemetry, SPECTRUM_BAR_COUNT, phase) : null),
    [sharedSpectrum, mode, telemetry, phase],
  );

  // Spectrum animation: only while visible, never when driven by a shared deck clock, when a phase is pinned, or when the user prefers reduced motion.
  // eslint-disable-next-line no-restricted-syntax -- spectrum animation timer, stopped on cleanup.
  useEffect(() => {
    if (sharedSpectrum !== undefined || mode !== "spectrum" || spectrumPhase !== undefined || !spectrum || spectrum.telemetryUnavailable) return;
    return startSpectrumAnimation(() => setPhase((p) => p + SPECTRUM_PHASE_STEP * SPECTRUM_TICK_MS / 120), SPECTRUM_TICK_MS);
  }, [sharedSpectrum, mode, spectrumPhase, spectrum?.telemetryUnavailable]);

  // Wheel zoom needs a non-passive listener so the page does not scroll underneath.
  // eslint-disable-next-line no-restricted-syntax -- non-passive wheel listener so zooming does not scroll the page.
  useEffect(() => {
    const svg = svgRef.current;
    if (mode !== "obsidian" || !svg) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      setView((v) => zoomView(v, v.zoom + (e.deltaY < 0 ? ZOOM_STEP : -ZOOM_STEP)));
    };
    svg.addEventListener("wheel", onWheel, { passive: false });
    return () => svg.removeEventListener("wheel", onWheel);
  }, [mode, graph.nodes.length]);

  const commitGraph = (next: VisualizerGraph) => setMoved({ base, graph: next });
  const toViewBox = (clientX: number, clientY: number) => {
    const matrix = svgRef.current?.getScreenCTM();
    if (!matrix) return null;
    const point = new DOMPoint(clientX, clientY).matrixTransform(matrix.inverse());
    return Number.isFinite(point.x) && Number.isFinite(point.y) ? point : null;
  };

  const onNodePointerDown = (id: string, e: ReactPointerEvent<SVGGElement>) => {
    e.stopPropagation();
    if (drag.current || e.button !== 0) return;
    const point = toViewBox(e.clientX, e.clientY);
    const node = graph.nodes.find((candidate) => candidate.id === id);
    if (!point || !node) return;
    drag.current = {
      kind: "node", pointerId: e.pointerId, id,
      offsetX: (point.x - view.panX) / view.zoom - node.x,
      offsetY: (point.y - view.panY) / view.zoom - node.y,
    };
    setDragging(id);
    svgRef.current?.setPointerCapture(e.pointerId);
  };
  const onBackgroundPointerDown = (e: ReactPointerEvent<SVGSVGElement>) => {
    if (drag.current || e.button !== 0) return;
    const point = toViewBox(e.clientX, e.clientY);
    if (!point) return;
    drag.current = { kind: "pan", pointerId: e.pointerId, x: point.x, y: point.y };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const onPointerMove = (e: ReactPointerEvent<SVGSVGElement>) => {
    const d = drag.current;
    if (!d || d.pointerId !== e.pointerId) return;
    const point = toViewBox(e.clientX, e.clientY);
    if (!point) return;
    if (d.kind === "node") {
      commitGraph(moveNode(graphRef.current, d.id, (point.x - view.panX) / view.zoom - d.offsetX, (point.y - view.panY) / view.zoom - d.offsetY));
    } else {
      setView((v) => panView(v, point.x - d.x, point.y - d.y));
      drag.current = { ...d, x: point.x, y: point.y };
    }
  };
  const endDrag = (e: ReactPointerEvent<SVGSVGElement>) => {
    if (drag.current?.pointerId !== e.pointerId) return;
    drag.current = null;
    setDragging(null);
  };
  const onNodeKeyDown = (id: string, e: KeyboardEvent<SVGGElement>) => {
    const dir = NUDGE_KEYS[e.key];
    const node = graph.nodes.find((n) => n.id === id);
    if (!dir || !node) return;
    e.preventDefault();
    commitGraph(moveNode(graph, id, node.x + dir[0] * KEY_NUDGE, node.y + dir[1] * KEY_NUDGE));
  };

  return (
    <section className="viz-panel" aria-label={title}>
      {showHeader && <header className="viz-header"><h2>{title}</h2></header>}
      <VisualizerToolbar
        mode={mode}
        onMode={(next) => {
          drag.current = null;
          setDragging(null);
          setHovered(null);
          setFocused(null);
          (onMode ?? setMode)(next);
        }}
        actions={actions}
        zoom={view.zoom}
        onZoom={(z) => setView((v) => zoomView(v, z))}
        onFit={() => setView(fitAll(graph))}
        onReset={() => { setView(resetView()); commitGraph(base); }}
        idPrefix={idPrefix}
      />
      <div className="viz-stage">
        {mode === "obsidian" && graph.nodes.length > 0 && (
          <svg
            ref={svgRef}
            className="viz-svg viz-svg--graph"
            viewBox={`0 0 ${VIEW_W} ${VIEW_H}`}
            role="group"
            aria-label="Obsidian Graph. Hover or focus a node to spotlight its connections; drag or use arrow keys to move it."
            onPointerDown={onBackgroundPointerDown}
            onPointerMove={onPointerMove}
            onPointerUp={endDrag}
            onPointerCancel={endDrag}
            onLostPointerCapture={endDrag}
          >
            <ObsidianGraphView
              graph={graph} view={view} activeId={activeId}
              onHover={setHovered} onFocusNode={setFocused} onNodeKeyDown={onNodeKeyDown} onNodePointerDown={onNodePointerDown}
            />
          </svg>
        )}
        {mode === "obsidian" && graph.nodes.length === 0 && <ObsidianGraphView graph={graph} view={view} activeId={null} />}
        {mode === "spectrum" && spectrum && <SpectrumView result={spectrum} />}
        {mode === "charts" && <ChartsView history={history} />}
      </div>
    </section>
  );
}
