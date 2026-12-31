// Graph: the live fleet topology (Providers -> pacing -> watcher daemon -> health and data source) as a fixed,
// layered SVG with keyboard-focusable nodes and an inspector listing the selected node's metrics, links and
// backlinks. Pure React + SVG; the graph and layout rules live in fleetGraph.ts.

import { lazyPanel } from "./lazyPanels";
import { Suspense, useMemo, useRef, useState, type KeyboardEvent } from "react";
import type { LoadState } from "./App";
import { ErrorBanner, OfflineBanner } from "./Banners";
import type { DataSource } from "./daemonApi";
import {
  HEADER_H, KIND_LABEL, NODE_H, NODE_W, PAD, STATUS_LABEL, buildFleetGraph, edgePath, findNode, layoutGraph,
  nodeKeyTarget, nodeNeighbors, type FleetGraph, type GraphLayout, type GraphNode,
} from "./fleetGraph";
import { useReducedMapMotion } from "./components/orbit/mapMotion";
import type { DashboardSnapshot } from "./types";

/// Characters of a node label drawn on the canvas before it is cut with an ellipsis (the full label stays in
/// aria-label and the inspector).
export const LABEL_CHARS = 20;
const LABEL_X = 14;
const LABEL_Y = 21;
const METRIC_Y = 39;
const DOT_R = 4;
const DOT_INSET = 14;
const ACTIVATE_KEYS = new Set(["Enter", " "]);

export function clipLabel(label: string, max: number = LABEL_CHARS): string {
  return label.length > max ? `${label.slice(0, max - 1)}…` : label;
}

export function nodeAriaLabel(n: GraphNode): string {
  return `${n.label}, ${KIND_LABEL[n.kind]}, status ${STATUS_LABEL[n.status]}, ${n.metric}`;
}

export interface FleetGraphPanelProps {
  snap: LoadState<DashboardSnapshot> | null;
  source: DataSource | null;
  /// Node selected on first render (tests, deep links); otherwise nothing is selected.
  initialSelected?: string | null;
}

const { Panel: LiveOrbitMap } = lazyPanel(() => import("./components/orbit/LiveOrbitMap"));

export function FleetGraphPanel(props: FleetGraphPanelProps) {
  const [requested, setRequested] = useState("topology");
  const reduced = useReducedMapMotion();
  const mode = reduced && requested === "3d" ? "2d" : requested;
  return (
    <>
      <label className="fw-map-mode">
        Map
        <select value={mode} onChange={(event) => setRequested(event.target.value)}>
          <option value="topology">Topology</option>
          <option value="2d">Orbit 2D</option>
          <option value="3d" disabled={reduced}>Orbit 3D</option>
        </select>
        {reduced && <span className="muted">Reduced motion uses 2D for Orbit.</span>}
      </label>
      {mode === "topology" ? <Topology {...props} /> : (
        <Suspense fallback={<p className="muted" role="status">Loading Map…</p>}>
          <LiveOrbitMap perspective={mode === "3d"} />
        </Suspense>
      )}
    </>
  );
}

function Topology({ snap, source, initialSelected = null }: FleetGraphPanelProps) {
  const [selected, setSelected] = useState<string | null>(initialSelected);
  const nodeRefs = useRef(new Map<string, SVGGElement>());
  const graph = useMemo(() => buildFleetGraph(snap?.data ?? null, source), [snap, source]);
  const select = (id: string, focus = false) => {
    setSelected(id);
    if (focus) nodeRefs.current.get(id)?.focus();
  };
  return (
    <FleetGraphView
      snap={snap}
      graph={graph}
      selected={selected}
      onSelect={(id) => select(id, true)}
      nodeRef={(id, el) => { if (el) nodeRefs.current.set(id, el); else nodeRefs.current.delete(id); }}
    />
  );
}

export interface FleetGraphViewProps {
  snap: LoadState<DashboardSnapshot> | null;
  graph: FleetGraph;
  selected: string | null;
  onSelect: (id: string) => void;
  nodeRef?: (id: string, el: SVGGElement | null) => void;
}

/// Stateless view: everything it shows comes from props, so it renders the same for the same input.
export function FleetGraphView({ snap, graph, selected, onSelect, nodeRef }: FleetGraphViewProps) {
  const data = snap?.data ?? null;
  const offline = snap?.offline ?? null;
  const error = snap?.error ?? null;
  const hasLiveData = data !== null && offline === null;
  const current = findNode(graph, selected);
  return (
    <section className="graph-panel">
      <header className="head">
        <div>
          <h1>Graph</h1>
          <p className="muted">How providers, pacing, the watcher daemon and data health connect. Select a node to inspect it.</p>
        </div>
      </header>
      {!snap && <p className="muted">Loading…</p>}
      <OfflineBanner reason={offline} />
      <ErrorBanner error={error} hasLiveData={hasLiveData} subject="topology" />
      {snap && graph.nodes.length === 0 && (
        <div className="empty" role="status" aria-live="polite">
          <strong>Topology unavailable.</strong> The graph appears once Fleet Watch can read a snapshot.
        </div>
      )}
      {graph.nodes.length > 0 && (
        <div className="graph-layout">
          <GraphCanvas graph={graph} selected={current?.id ?? null} onSelect={onSelect} nodeRef={nodeRef} />
          <Inspector graph={graph} node={current} onSelect={onSelect} />
        </div>
      )}
    </section>
  );
}

function GraphCanvas({ graph, selected, onSelect, nodeRef }: {
  graph: FleetGraph;
  selected: string | null;
  onSelect: (id: string) => void;
  nodeRef?: (id: string, el: SVGGElement | null) => void;
}) {
  const layout: GraphLayout = layoutGraph(graph);
  const at = new Map(layout.placed.map((p) => [p.node.id, p]));
  const tabStop = selected ?? layout.placed[0]?.node.id ?? null;
  const onKeyDown = (id: string) => (e: KeyboardEvent<SVGGElement>) => {
    if (ACTIVATE_KEYS.has(e.key)) {
      e.preventDefault();
      onSelect(id);
      return;
    }
    const next = nodeKeyTarget(layout, id, e.key);
    if (next === null) return;
    e.preventDefault();
    onSelect(next);
  };
  return (
    <div className="graph-canvas">
      <svg viewBox={`0 0 ${layout.width} ${layout.height}`} role="group" aria-label="Fleet topology"
           preserveAspectRatio="xMidYMin meet">
        <g aria-hidden="true">
          {layout.columns.map((c) => (
            <text key={c.kind} className="graph-col" x={c.x} y={PAD + HEADER_H / 2}>{KIND_LABEL[c.kind]}</text>
          ))}
          {graph.edges.map((e) => {
            const a = at.get(e.from);
            const b = at.get(e.to);
            if (!a || !b) return null;
            const active = selected !== null && (e.from === selected || e.to === selected);
            return (
              <path key={`${e.from}->${e.to}`} className={`graph-edge${active ? " active" : ""}`} d={edgePath(a, b)}
                    data-edge={`${e.from}->${e.to}`} />
            );
          })}
        </g>
        {layout.placed.map(({ node, x, y }) => {
          const pressed = node.id === selected;
          return (
            <g
              key={node.id}
              ref={(el) => nodeRef?.(node.id, el)}
              role="button"
              tabIndex={node.id === tabStop ? 0 : -1}
              aria-pressed={pressed}
              aria-label={nodeAriaLabel(node)}
              data-node={node.id}
              className={`graph-node status-${node.status}${pressed ? " selected" : ""}`}
              transform={`translate(${x} ${y})`}
              onClick={() => onSelect(node.id)}
              onKeyDown={onKeyDown(node.id)}
            >
              <rect width={NODE_W} height={NODE_H} rx={10} />
              <circle className="graph-dot" cx={NODE_W - DOT_INSET} cy={DOT_INSET} r={DOT_R} />
              <text className="graph-label" x={LABEL_X} y={LABEL_Y}>{clipLabel(node.label)}</text>
              <text className="graph-metric" x={LABEL_X} y={METRIC_Y}>{node.metric}</text>
            </g>
          );
        })}
      </svg>
    </div>
  );
}

function Inspector({ graph, node, onSelect }: { graph: FleetGraph; node: GraphNode | null; onSelect: (id: string) => void }) {
  if (!node) {
    return (
      <aside className="graph-inspector" aria-label="Node details" aria-live="polite">
        <p className="muted">No node selected. Use Tab to reach the graph, arrow keys to move, Enter to select.</p>
      </aside>
    );
  }
  const { incoming, outgoing } = nodeNeighbors(graph, node.id);
  return (
    <aside className="graph-inspector" aria-label="Node details" aria-live="polite">
      <div className="card-head">
        <h2>{node.label}</h2>
        <span className={`chip graph-status status-${node.status}`}>{STATUS_LABEL[node.status]}</span>
      </div>
      <p className="muted small">{KIND_LABEL[node.kind]} · {node.metric}</p>
      <dl className="facts">
        {node.details.map((d) => (
          <div key={d.label} className="fact"><dt>{d.label}</dt><dd>{d.value}</dd></div>
        ))}
      </dl>
      <LinkList title="Incoming links" empty="No incoming links." items={incoming} onSelect={onSelect} />
      <LinkList title="Outgoing links" empty="No outgoing links." items={outgoing} onSelect={onSelect} />
    </aside>
  );
}

function LinkList({ title, empty, items, onSelect }: {
  title: string;
  empty: string;
  items: { node: GraphNode; label: string }[];
  onSelect: (id: string) => void;
}) {
  return (
    <div className="graph-links">
      <h3>{title}</h3>
      {items.length === 0 ? (
        <p className="muted small">{empty}</p>
      ) : (
        <ul>
          {items.map(({ node, label }) => (
            <li key={`${label}:${node.id}`}>
              <button type="button" className="link-btn" data-link={node.id} onClick={() => onSelect(node.id)}
                      aria-label={`Select ${node.label} (${label})`}>
                <span className={`graph-dot-inline status-${node.status}`} aria-hidden="true" />
                {node.label}
                <span className="muted small"> · {label}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
