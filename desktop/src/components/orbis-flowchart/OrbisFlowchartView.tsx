import { useEffect, useId, useMemo, useReducer, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent, PointerEvent } from "react";
import {
  buildOrbisFlowGraph, diffOrbisFlowGraphs, flowAnchor, FLOW_LANE_LIMIT, FLOW_MAX_ZOOM, FLOW_MIN_ZOOM,
  FLOW_PULSE_MS, FLOW_TONES, FLOW_ZOOM_STEP, initialOrbisFlowState, orbisFlowchartReducer, selectEdgeTone,
  selectFlowLanes, selectNodeOff, selectNodeTone, selectOrbisDependencyOff, selectPrNextGates,
} from "./orbisFlowchartState";
import type {
  FlowEdgeKind, FlowLane, FlowOff, FlowPulse, FlowTone, OrbisDependencyNode, OrbisFlowGraph, OrbisFlowNode,
  OrbisFlowSnapshot,
} from "./orbisFlowchartState";
import "./orbisFlowchart.css";
import { startVisibleInterval } from "../../useIdlePreload";

export interface OrbisFlowchartViewProps {
  /** Feed snapshots from the active source. Pass null on a fetch failure. */
  snapshot?: OrbisFlowSnapshot | null;
  isDemo?: boolean;
  dependencyNodes?: readonly OrbisDependencyNode[];
}

type Point = { x: number; y: number };
type Line = Omit<FlowPulse, "direction"> & {
  direction: FlowPulse["direction"] | "base";
  tone?: FlowTone;
  kind?: FlowEdgeKind;
};
type DrawnLine = { line: Line; path: string; back?: string };
const NO_DEPENDENCIES: readonly OrbisDependencyNode[] = [];
const PHONE_QUERY = "(max-width: 720px)";
/** Seconds for one travelling pulse dot to cross a wire. */
const FLOW_DOT_SECONDS = 2.8;
/** Offsets neighbouring dots so wires do not pulse in lockstep. */
const FLOW_DOT_STAGGER_SECONDS = 0.45;
/** Caps animated dots so very large graphs stay smooth. */
const FLOW_MAX_DOTS = 48;
/** Vertical gap between a forward wire and its subtle return wire. */
const FLOW_RETURN_OFFSET = 7;
/** Redraw wires after the staggered entrance settles its transforms. */
const FLOW_ENTRANCE_SETTLE_MS = 1200;
/** Entrance stagger caps the per-lane index so long lanes still land quickly. */
const FLOW_STAGGER_CAP = 8;
const ARROW_MARKERS = [...FLOW_TONES, "forward", "reverse", "return"] as const;

type IconKey = OrbisFlowNode["source"];
const ICON_PATHS: Record<IconKey, string> = {
  backlog: "M5 21V4m0 0h11l-2 4 2 4H5",
  services: "M4 12h5l4-6h7M13 18h7M9 12l4 6m4-15 3 3-3 3m0 6 3 3-3 3",
  providers: "M13 2 4 14h7l-1 8 9-12h-7z",
  open_prs: "M6 3.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 1 0 0-5zM6 8.5V21m12-5.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 1 0 0-5zm0 0V9a3 3 0 0 0-3-3h-4m2-2-2 2 2 2",
  gate_queue: "M12 3l7 3v6c0 4.5-3 7.5-7 9-4-1.5-7-4.5-7-9V6zM9 12l2 2 4-4",
  team_gate: "M4 16a8 8 0 1 1 16 0M12 16l4-4",
  merged: "M12 3a9 9 0 1 0 0 18 9 9 0 1 0 0-18zM8 12.5l2.5 2.5L16 9.5",
};

function FlowIcon({ source }: { source: IconKey }) {
  return (
    <span className="orbis-flow-icon" aria-hidden="true">
      <svg viewBox="0 0 24 24" focusable="false"><path d={ICON_PATHS[source]} /></svg>
    </span>
  );
}

function laneCount(lane: FlowLane, graph: OrbisFlowGraph) {
  switch (lane) {
    case "work": return graph.prCount + " PRs · " + (graph.lanes.work.length - graph.prCount) + " staged";
    case "gate": return graph.gateCount + " active";
    case "shipped": return graph.mergedCount;
    default: return graph.lanes[lane].length;
  }
}

function sourceUrl(raw: unknown) {
  if (typeof raw !== "string") return undefined;
  try {
    const url = new URL(raw);
    if (url.protocol === "https:" || url.protocol === "http:") return url.href;
  } catch {
    // The original value is still available in the raw record.
  }
}

function displayRaw(node: OrbisFlowNode) {
  if (node.source !== "providers") return node.raw;
  const raw = { ...node.raw };
  for (const field of ["session_pct", "weekly_pct"]) {
    if (!(field in raw)) continue;
    const value = raw[field];
    if (node.status === "unknown" || typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > 100) {
      raw[field] = "unknown";
    }
  }
  return raw;
}

function NodeInspector({ node, provider, off, offMap, nextGates, onSelectNode, onClose }: {
  node: OrbisFlowNode;
  provider?: OrbisFlowNode;
  off?: FlowOff;
  offMap: ReadonlyMap<string, FlowOff>;
  nextGates: readonly OrbisFlowNode[];
  onSelectNode: (id: string) => void;
  onClose: () => void;
}) {
  const titleId = useId();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const href = sourceUrl(node.raw.url);
  // eslint-disable-next-line no-restricted-syntax -- open the native dialog and restore focus on close.
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const opener = dialog.ownerDocument.activeElement;
    dialog.showModal();
    return () => {
      dialog.close();
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus({ preventScroll: true });
    };
  }, []);
  return (
    <dialog className="orbis-flow-drawer" ref={dialogRef} aria-labelledby={titleId}
      onCancel={(event) => { event.preventDefault(); onClose(); }}>
      <header className="orbis-flow-drawer-header">
        <h2 id={titleId}>{node.title}</h2>
        <button className="btn" type="button" onClick={onClose}>Close</button>
      </header>
      <div className="orbis-flow-details">
        <p>Source · {node.source}</p>
        {off && <p>{off}</p>}
        {node.summary && <p>{node.summary}</p>}
        {node.head && <p className="orbis-flow-sha">SHA · {node.head}</p>}
        {href && <a href={href} target="_blank" rel="noopener noreferrer">Open source</a>}
        {provider && node !== provider && (
          <p>Provider {provider.owner} · ok {typeof provider.raw.ok === "boolean" ? String(provider.raw.ok) : "unknown"} · status {provider.status}</p>
        )}
        {node.source === "open_prs" && (
          <section className="orbis-flow-inspector-section" aria-label="Next CORE gate">
            <h3>Next CORE gate</h3>
            {nextGates.length ? (
              <ul className="orbis-flow-gate-links">
                {nextGates.map((gate) => {
                  const gateOff = selectNodeOff(gate, offMap);
                  const gateStatus = gateOff || gate.status;
                  const gateTone = selectNodeTone(gate, offMap);
                  const slot = typeof gate.raw.slot === "string" ? gate.raw.slot : "";
                  const ariaDetails = [
                    gateStatus,
                    gate.queuePosition != null ? "Queue #" + gate.queuePosition : null,
                    slot || null,
                  ].filter(Boolean).join(", ");
                  return (
                    <li key={gate.id}>
                      <button
                        className="btn orbis-flow-gate-link"
                        type="button"
                        data-tone={gateTone}
                        aria-label={`Open ${gate.title} (${ariaDetails})`}
                        onClick={() => onSelectNode(gate.id)}
                      >
                        <span className="orbis-flow-gate-link-title">{gate.title}</span>
                        <span className="orbis-flow-badges">
                          <span className="chip orbis-flow-status" data-state={gateOff ? "off" : gateStatus.toLowerCase()}>
                            {gateStatus}
                          </span>
                          {gate.queuePosition != null && <span className="chip">Queue #{gate.queuePosition}</span>}
                          {slot && <span className="chip">{slot}</span>}
                        </span>
                      </button>
                    </li>
                  );
                })}
              </ul>
            ) : (
              <p>No current-head CORE gate queued or running</p>
            )}
          </section>
        )}
        {node.history && <>
          <h3>Recent gate history for this PR</h3>
          {node.history.length ? <pre>{JSON.stringify(node.history, null, 2)}</pre> : <p>No recent results reported</p>}
        </>}
        <h3>Raw fields</h3>
        <pre>{JSON.stringify(displayRaw(node), null, 2)}</pre>
      </div>
    </dialog>
  );
}

function edgePath(start: Point, end: Point, vertical: boolean, width: number) {
  if (vertical) {
    const track = (Math.max(start.x, end.x) + width) / 2;
    return `M ${start.x} ${start.y} H ${track} V ${end.y} H ${end.x}`;
  }
  const middle = (start.x + end.x) / 2;
  return `M ${start.x} ${start.y} C ${middle} ${start.y}, ${middle} ${end.y}, ${end.x} ${end.y}`;
}

function OrbisFlowchartSession({ snapshot, isDemo, dependencyNodes = NO_DEPENDENCIES }: OrbisFlowchartViewProps) {
  const id = useId();
  const [state, dispatch] = useReducer(orbisFlowchartReducer, initialOrbisFlowState);
  const incoming = useMemo(() => snapshot ? buildOrbisFlowGraph(snapshot) : null, [snapshot]);
  const [last, setLast] = useState(incoming);
  const [staleSeconds, setStaleSeconds] = useState(0);
  const [pulses, setPulses] = useState<FlowPulse[]>([]);
  const [paths, setPaths] = useState<DrawnLine[]>([]);
  const [canvasWidth, setCanvasWidth] = useState<number>();
  const gridRef = useRef<HTMLDivElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const pointers = useRef(new Map<number, Point>());
  const pinch = useRef<{ distance: number; zoom: number } | null>(null);
  const graph = incoming ?? last;
  const off = useMemo(() => selectOrbisDependencyOff(dependencyNodes), [dependencyNodes]);
  const lanes = useMemo(() => graph ? selectFlowLanes(graph, state, off) : [], [graph, state, off]);
  const selected = state.selectedId ? graph?.nodes.get(state.selectedId) : undefined;
  const hasGraph = graph !== null;

  // eslint-disable-next-line no-restricted-syntax -- ResizeObserver on the viewport, disconnected on cleanup.
  useEffect(() => {
    const viewport = viewportRef.current;
    if (!viewport) return;
    const measure = () => setCanvasWidth(viewport.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(viewport);
    return () => observer.disconnect();
  }, [hasGraph]);

  // Keep the newest graph for stale display and pulse whatever changed since the previous one.
  if (incoming && incoming !== last) {
    const changes = diffOrbisFlowGraphs(last, incoming);
    setLast(incoming);
    if (changes.length) setPulses(changes);
  }

  // eslint-disable-next-line no-restricted-syntax -- pulse timer, cleared on cleanup.
  useEffect(() => {
    if (!pulses.length) return;
    const timer = window.setTimeout(() => setPulses([]), FLOW_PULSE_MS);
    return () => window.clearTimeout(timer);
  }, [pulses]);

  // eslint-disable-next-line no-restricted-syntax -- stale-age timer while no live graph is available.
  useEffect(() => {
    if (incoming || !last) return;
    const started = Date.now();
    const stop = startVisibleInterval(() => setStaleSeconds(Math.floor((Date.now() - started) / 1000)), 1000);
    return () => {
      stop();
      setStaleSeconds(0);
    };
  }, [incoming, last]);

  // eslint-disable-next-line no-restricted-syntax -- move focus to search when the selected node disappears.
  useEffect(() => {
    if (state.selectedId && !selected) {
      dispatch({ type: "select", id: null });
      searchRef.current?.focus();
    }
  }, [selected, state.selectedId]);

  // eslint-disable-next-line no-restricted-syntax -- measure DOM anchors and redraw when the layout changes.
  useEffect(() => {
    const grid = gridRef.current;
    if (!grid || !graph) {
      setPaths([]);
      return;
    }
    const phone = window.matchMedia(PHONE_QUERY);
    const anchors = new Map(Array.from(grid.querySelectorAll<HTMLElement>("[data-flow-anchor]"))
      .map((element) => [element.dataset.flowAnchor, element]));
    const lines: Line[] = [
      ...graph.edges.map((edge): Line => ({
        id: edge.id, from: flowAnchor(edge.from), to: flowAnchor(edge.to), direction: "base",
        tone: selectEdgeTone(edge, off), kind: edge.kind,
      })),
      ...pulses,
    ];
    function draw() {
      if (!grid) return;
      const bounds = grid.getBoundingClientRect();
      if (!bounds.width || !bounds.height) return;
      const scaleX = grid.offsetWidth / bounds.width;
      const scaleY = grid.offsetHeight / bounds.height;
      const vertical = phone.matches;
      function point(element: HTMLElement, outgoing: boolean, offset = 0): Point {
        const rect = element.getBoundingClientRect();
        return {
          x: ((vertical || outgoing ? rect.right : rect.left) - bounds.left) * scaleX,
          y: (rect.top + rect.height / 2 - bounds.top) * scaleY + offset,
        };
      }
      const visible = lines.flatMap((line): DrawnLine[] => {
        const from = anchors.get(line.from);
        const to = anchors.get(line.to);
        if (!from || !to) return [];
        const forward = line.direction !== "reverse";
        const path = edgePath(point(from, forward), point(to, !forward), vertical, grid.offsetWidth);
        // Gate results flow back to the PR that fed them, drawn as a quiet return wire.
        const back = !vertical && line.kind === "work-gate" && line.tone !== "off"
          ? edgePath(point(to, false, FLOW_RETURN_OFFSET), point(from, true, FLOW_RETURN_OFFSET), false, grid.offsetWidth)
          : undefined;
        return [{ line, path, back }];
      });
      setPaths(visible);
    }
    draw();
    const settle = window.setTimeout(draw, FLOW_ENTRANCE_SETTLE_MS);
    const observer = new ResizeObserver(draw);
    observer.observe(grid);
    for (const anchor of anchors.values()) observer.observe(anchor);
    phone.addEventListener("change", draw);
    return () => {
      window.clearTimeout(settle);
      observer.disconnect();
      phone.removeEventListener("change", draw);
    };
  }, [canvasWidth, graph, lanes, off, pulses, state.zoom]);

  function resetView() {
    dispatch({ type: "resetView" });
    const viewport = viewportRef.current;
    if (viewport) viewport.scrollTo(0, 0);
  }

  function moveFocus(event: KeyboardEvent<HTMLButtonElement>, laneIndex: number, nodeIndex: number) {
    let next: OrbisFlowNode | undefined;
    switch (event.key) {
      case "ArrowUp": next = lanes[laneIndex].visible[nodeIndex - 1]; break;
      case "ArrowDown": next = lanes[laneIndex].visible[nodeIndex + 1]; break;
      case "ArrowLeft":
      case "ArrowRight": {
        const step = event.key === "ArrowLeft" ? -1 : 1;
        for (let index = laneIndex + step; index >= 0 && index < lanes.length; index += step) {
          if (lanes[index].id === "shipped") continue;
          const cards = lanes[index].visible;
          if (!cards.length) continue;
          next = cards[Math.min(nodeIndex, cards.length - 1)];
          break;
        }
        break;
      }
      case "Home": next = lanes[laneIndex].visible[0]; break;
      case "End": next = lanes[laneIndex].visible[lanes[laneIndex].visible.length - 1]; break;
      default: return;
    }
    event.preventDefault();
    if (next) {
      const buttons = gridRef.current?.querySelectorAll<HTMLButtonElement>("button[data-flow-anchor]");
      Array.from(buttons ?? []).find((button) => button.dataset.flowAnchor === next.id)?.focus();
    }
  }

  function startPan(event: PointerEvent<HTMLDivElement>) {
    const target = event.target as Element;
    if (event.button !== 0 || pointers.current.size >= 2 || !gridRef.current?.contains(target)) return;
    if (target.closest("button, a") && event.pointerType !== "touch") return;
    const active = pointers.current;
    active.set(event.pointerId, { x: event.clientX, y: event.clientY });
    if (event.pointerType !== "touch") event.currentTarget.setPointerCapture(event.pointerId);
    if (active.size === 2) {
      const [first, second] = active.values();
      pinch.current = { distance: Math.hypot(second.x - first.x, second.y - first.y), zoom: state.zoom };
      for (const pointerId of active.keys()) event.currentTarget.setPointerCapture(pointerId);
    }
  }

  function movePan(event: PointerEvent<HTMLDivElement>) {
    const active = pointers.current;
    const previous = active.get(event.pointerId);
    if (!previous) return;
    if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
      if (active.size === 1 && Math.hypot(event.clientX - previous.x, event.clientY - previous.y) < 6) return;
      event.currentTarget.setPointerCapture(event.pointerId);
    }
    active.set(event.pointerId, { x: event.clientX, y: event.clientY });
    if (active.size === 2 && pinch.current?.distance) {
      const [first, second] = active.values();
      const distance = Math.hypot(second.x - first.x, second.y - first.y);
      dispatch({ type: "zoom", zoom: pinch.current.zoom * distance / pinch.current.distance });
    } else if (active.size === 1) {
      event.currentTarget.scrollLeft -= event.clientX - previous.x;
      event.currentTarget.scrollTop -= event.clientY - previous.y;
    }
  }

  function stopPan(event: PointerEvent<HTMLDivElement>) {
    if (event.type === "lostpointercapture" && event.target !== event.currentTarget) return;
    pointers.current.delete(event.pointerId);
    if (pointers.current.size < 2) pinch.current = null;
  }

  let dotIndex = 0;
  return (
    <section className="orbis-flow" aria-label="PM Flowchart">
      <div className="orbis-flow-toolbar">
        <input type="search" aria-label="Search flowchart" placeholder="Search flowchart" ref={searchRef}
          value={state.query} onChange={(event) => dispatch({ type: "search", query: event.target.value })} />
        <select aria-label="Filter nodes" value={state.filter}
          onChange={(event) => dispatch({ type: "filter", filter: event.target.value as typeof state.filter })}>
          <option value="all">All nodes</option>
          <option value="blockers">Blockers</option>
          <option value="off">Off</option>
        </select>
        <div className="orbis-flow-zoom" role="group" aria-label="Zoom controls">
          <button className="btn" type="button" aria-label="Zoom out" disabled={state.zoom <= FLOW_MIN_ZOOM}
            onClick={() => dispatch({ type: "zoom", zoom: state.zoom - FLOW_ZOOM_STEP })}>−</button>
          <output aria-label="Zoom level">{state.zoom}%</output>
          <button className="btn" type="button" aria-label="Zoom in" disabled={state.zoom >= FLOW_MAX_ZOOM}
            onClick={() => dispatch({ type: "zoom", zoom: state.zoom + FLOW_ZOOM_STEP })}>+</button>
          <button className="btn" type="button" onClick={resetView}>Reset view</button>
        </div>
        {isDemo && <span className="badge source-demo">Demo data</span>}
      </div>
      {!incoming && <p className="orbis-flow-stale">
        {graph ? "Stale data · fetch failed " + staleSeconds + "s ago" : "Snapshot unavailable"}
      </p>}
      {graph && (
        <div className="orbis-flow-viewport" ref={viewportRef} role="region" tabIndex={0}
          aria-label="Flowchart canvas" onPointerDown={startPan} onPointerMove={movePan}
          onPointerUp={stopPan} onPointerCancel={stopPan} onLostPointerCapture={stopPan}>
          <div className="orbis-flow-grid" ref={gridRef} style={{ width: canvasWidth, zoom: state.zoom / 100 }}>
            {lanes.map((lane, laneIndex) => {
              const count = laneCount(lane.id, graph);
              const headingId = id + "-" + lane.id;
              const filtering = state.filter !== "all" || Boolean(state.query.trim());
              const shipped = lane.id === "shipped";
              return (
                <section className="orbis-flow-lane" aria-labelledby={headingId} key={lane.id} data-lane={lane.id}
                  style={{ "--lane": laneIndex } as CSSProperties}>
                  <h2 id={headingId} data-flow-anchor={shipped ? undefined : lane.id}>
                    <span className="orbis-flow-step" aria-hidden="true">{String(laneIndex + 1).padStart(2, "0")}</span>
                    <span className="orbis-flow-lane-title">{lane.title}</span>
                    {count !== null && !shipped && <span className="orbis-flow-count">{count}</span>}
                  </h2>
                  {shipped && (
                    <div className="orbis-flow-terminal" data-flow-anchor="shipped"
                      data-tone={count === null ? "unknown" : "active"}>
                      <FlowIcon source="merged" />
                      {count === null
                        ? <p className="orbis-flow-summary">{lane.empty}</p>
                        : <span className="orbis-flow-terminal-count"><strong>{count}</strong> merged</span>}
                    </div>
                  )}
                  {!shipped && !lane.visible.length && (
                    <p className="orbis-flow-summary orbis-flow-empty">{filtering ? "No matching nodes" : lane.empty}</p>
                  )}
                  {!shipped && lane.visible.map((node, nodeIndex) => {
                    const disabled = selectNodeOff(node, off);
                    const status = disabled || node.status;
                    const tone = selectNodeTone(node, off);
                    return (
                      <button className="orbis-flow-node" key={node.id} data-flow-anchor={node.id} data-tone={tone}
                        style={{ "--i": Math.min(nodeIndex, FLOW_STAGGER_CAP) } as CSSProperties}
                        type="button" aria-haspopup="dialog" onClick={() => dispatch({ type: "select", id: node.id })}
                        onKeyDown={(event) => moveFocus(event, laneIndex, nodeIndex)}>
                        <span className="orbis-flow-node-head">
                          <FlowIcon source={node.source} />
                          <strong>{node.title}</strong>
                        </span>
                        {node.summary && !disabled && <span className="orbis-flow-summary orbis-flow-metric">{node.summary}</span>}
                        <span className="orbis-flow-badges">
                          <span className="chip orbis-flow-status" data-state={disabled ? "off" : status.toLowerCase()}>{status}</span>
                          <span className="chip">{node.owner || "unassigned"}</span>
                          {node.source === "backlog" && <span className="chip">{node.source}</span>}
                          {node.blockers?.map((blocker) => <span className="chip orbis-flow-blocker" key={blocker}>{blocker}</span>)}
                        </span>
                      </button>
                    );
                  })}
                  {!shipped && lane.matching.length > FLOW_LANE_LIMIT && (
                    <button className="btn orbis-flow-more" type="button" aria-expanded={lane.expanded}
                      onClick={() => dispatch({ type: "expand", lane: lane.id })}>
                      {lane.expanded ? "Show fewer" : "Show " + (lane.matching.length - FLOW_LANE_LIMIT) + " more"}
                    </button>
                  )}
                </section>
              );
            })}
            <svg className="orbis-flow-arrows" aria-hidden="true" focusable="false">
              <defs>
                {ARROW_MARKERS.map((marker) => (
                  <marker key={marker} id={id + "-" + marker} viewBox="0 0 10 10"
                    refX="8.5" refY="5" markerWidth="7" markerHeight="7" orient="auto" markerUnits="userSpaceOnUse">
                    <path className="orbis-flow-arrowhead" data-tone={marker} d="M 1 1.2 L 9 5 L 1 8.8 L 2.6 5 z" />
                  </marker>
                ))}
              </defs>
              {paths.map(({ line, path, back }) => {
                if (line.direction !== "base") {
                  return (
                    <path key={line.direction + line.id} d={path} className={"orbis-flow-edge orbis-flow-edge-" + line.direction}
                      style={{ animationDuration: FLOW_PULSE_MS + "ms" }}
                      markerEnd={"url(#" + id + "-" + line.direction + ")"} />
                  );
                }
                const tone = line.tone ?? "unknown";
                const streaming = tone !== "off";
                const dot = streaming && dotIndex < FLOW_MAX_DOTS ? dotIndex++ : null;
                return (
                  <g key={"base" + line.id} className="orbis-flow-wire" data-tone={tone}>
                    {back && <path className="orbis-flow-return" d={back} markerEnd={"url(#" + id + "-return)"} />}
                    <path className="orbis-flow-edge orbis-flow-edge-base" d={path} markerEnd={"url(#" + id + "-" + tone + ")"} />
                    {streaming && <path className="orbis-flow-stream" d={path} />}
                    {dot !== null && (
                      <circle className="orbis-flow-dot" r="3.2">
                        <animateMotion dur={FLOW_DOT_SECONDS + "s"} repeatCount="indefinite" path={path}
                          begin={-((dot * FLOW_DOT_STAGGER_SECONDS) % FLOW_DOT_SECONDS) + "s"}
                          keyPoints="0;1" keyTimes="0;1" calcMode="spline" keySplines="0.45 0 0.55 1" />
                      </circle>
                    )}
                  </g>
                );
              })}
            </svg>
          </div>
        </div>
      )}
      {selected && graph && (
        <NodeInspector key={selected.id} node={selected} off={selectNodeOff(selected, off)} offMap={off}
          provider={graph.providers.get(selected.owner)}
          nextGates={selectPrNextGates(graph, selected)}
          onSelectNode={(nextId) => dispatch({ type: "select", id: nextId })}
          onClose={() => dispatch({ type: "select", id: null })} />
      )}
    </section>
  );
}

export function OrbisFlowchartView(props: OrbisFlowchartViewProps) {
  return <OrbisFlowchartSession key={props.isDemo ? "demo" : "live"} {...props} />;
}
