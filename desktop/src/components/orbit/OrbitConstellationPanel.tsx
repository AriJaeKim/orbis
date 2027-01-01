// Live fleet constellation with a flat or perspective SVG projection.
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { useReducedMapMotion } from "./mapMotion";
import { OrbitAndFleetGuideModal } from "./OrbitAndFleetGuideModal";
import {
  MAX_ZOOM,
  MIN_ZOOM,
  ZOOM_STEP,
  clampZoom,
  layoutOrbitConstellation, projectedRing,
  resolveOrbitLabels,
  type PlacedOrbitNode,
  type ResolvedOrbitLabel,
} from "./orbitLayout";
import {
  LABEL_MODE_DISPLAY,
  ROLE_LABEL,
  ROLE_RING_LABEL,
  ROUTE_STATE_DISPLAY,
  STATUS_DISPLAY,
  applyOrbitEvent,
  formatUtilization,
  nextLabelMode,
  parseOrbitEventTimestamp,
  resolveOrbitRouteInspection,
  type OrbitGuideTab,
  type OrbitLabelMode,
  type OrbitLiveFeedCallbacks,
  type OrbitNode,
  type OrbitRoute,
  type OrbitRouteFilter,
  type OrbitSseEvent,
  type OrbitViewMode,
} from "./types";
import "./orbit.css";

const ACTIVATE_KEYS = new Set(["Enter", " "]);
const EMPTY_NODES: readonly OrbitNode[] = [];
const EMPTY_ROUTES: readonly OrbitRoute[] = [];
const EMPTY_EVENTS: readonly OrbitSseEvent[] = [];
const MAX_RECENT_EVENTS = 20;
const FLOW_DOT_OFFSETS: readonly { begin: string; r: number; opacity: number }[] = [
  { begin: "0s", r: 3.4, opacity: 0.98 },
  { begin: "0.22s", r: 2.5, opacity: 0.68 },
  { begin: "0.44s", r: 1.8, opacity: 0.4 },
];

export interface OrbitConstellationPanelProps extends OrbitLiveFeedCallbacks {
  nodes?: readonly OrbitNode[];
  routes?: readonly OrbitRoute[];
  title?: string;
  subtitle?: string;
  yaw?: number;
  initialLabelMode?: OrbitLabelMode;
  initialViewMode?: OrbitViewMode;
  initialRouteFilter?: OrbitRouteFilter;
  initialSelectedNodeId?: string | null;
  initialInspectedRouteId?: string | null;
  initialZoom?: number;
  initialGuideOpen?: boolean;
  initialGuideTab?: OrbitGuideTab;
  /** Initial viewport width in CSS px used for screen-space label collision avoidance (updated by ResizeObserver). */
  viewportWidth?: number;
  recentEvents?: readonly OrbitSseEvent[];
}

export interface OrbitConstellationViewProps {
  reduced?: boolean;
  nodes: readonly OrbitNode[];
  routes: readonly OrbitRoute[];
  title?: string;
  subtitle?: string;
  yaw?: number;
  labelMode: OrbitLabelMode;
  viewMode?: OrbitViewMode;
  routeFilter?: OrbitRouteFilter;
  selectedNodeId: string | null;
  inspectedRouteId?: string | null;
  zoom: number;
  panX: number;
  panY: number;
  viewportWidth: number;
  guideOpen: boolean;
  guideTab: OrbitGuideTab;
  recentEvents: readonly OrbitSseEvent[];
  onCycleLabelMode: () => void;
  onViewModeChange?: (mode: OrbitViewMode) => void;
  onRouteFilterChange?: (filter: OrbitRouteFilter) => void;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onResetView: () => void;
  onSelectNode: (nodeId: string | null) => void;
  onRouteClick?: (route: OrbitRoute) => void;
  onInspectRoute?: (routeId: string | null) => void;
  onCloseInspectRoute?: () => void;
  onRegisterTimetablePanelRef?: (el: HTMLDivElement | null) => void;
  onRegisterRouteInspectRef?: (routeId: string, el: HTMLButtonElement | null) => void;
  onRegisterRouteActionRef?: (routeId: string, el: HTMLButtonElement | null) => void;
  onRegisterRouteInspectorCloseRef?: (el: HTMLButtonElement | null) => void;
  onRouteControlFocus?: (kind: "inspect" | "action", routeId: string) => void;
  onTimetableKeyDown?: (e: KeyboardEvent<HTMLDivElement>) => void;
  onOpenGuide: (tab?: OrbitGuideTab) => void;
  onCloseGuide: () => void;
  onGuideTabChange: (tab: OrbitGuideTab) => void;
}

export function filterOrbitRoutes(
  routes: readonly OrbitRoute[],
  filter: OrbitRouteFilter = "all",
): OrbitRoute[] {
  const seen = new Set<string>();
  const result: OrbitRoute[] = [];
  for (const route of routes) {
    if (seen.has(route.id)) continue;
    seen.add(route.id);
    if (filter === "blocked" && route.state !== "blocked") continue;
    result.push(route);
  }
  return result;
}

export function orbitNodeAriaLabel(node: OrbitNode): string {
  const util = formatUtilization(node.utilizationPct);
  return `${node.label}, ${ROLE_LABEL[node.role]}, status ${STATUS_DISPLAY[node.status]}, utilization ${util}`;
}

function NodeGlyph({ placed }: { placed: PlacedOrbitNode }) {
  const { node, r } = placed;
  if (node.role === "machine") {
    const d = r + 2;
    return (
      <polygon
        className="orbit-node-body"
        points={`0,${-d} ${d},0 0,${d} ${-d},0`}
      />
    );
  }
  if (node.role === "safety") {
    const d = r + 1;
    return (
      <polygon
        className="orbit-node-body"
        points={`0,${-d} ${d * 0.9},${-d * 0.35} ${d * 0.72},${d * 0.75} 0,${d * 1.05} ${-d * 0.72},${d * 0.75} ${-d * 0.9},${-d * 0.35}`}
      />
    );
  }
  return <circle className="orbit-node-body" r={r} />;
}

/** Keep the orbit view hook-free so tests can invoke its handlers directly. */
export function OrbitConstellationView({
  nodes,
  routes,
  title = "Live Visualizer",
  yaw, reduced = false,
  subtitle = "Interactive 2D fleet routing view. Click or tap any node to inspect live status and route activity.",
  labelMode,
  viewMode = "2d",
  routeFilter = "all",
  selectedNodeId,
  inspectedRouteId = null,
  zoom,
  panX,
  panY,
  viewportWidth,
  guideOpen,
  guideTab,
  recentEvents,
  onCycleLabelMode,
  onViewModeChange,
  onRouteFilterChange,
  onZoomIn,
  onZoomOut,
  onResetView,
  onSelectNode,
  onRouteClick,
  onInspectRoute,
  onCloseInspectRoute,
  onRegisterTimetablePanelRef,
  onRegisterRouteInspectRef,
  onRegisterRouteActionRef,
  onRegisterRouteInspectorCloseRef,
  onRouteControlFocus,
  onTimetableKeyDown,
  onOpenGuide,
  onCloseGuide,
  onGuideTabChange,
}: OrbitConstellationViewProps) {
  const layout = layoutOrbitConstellation(nodes, routes, yaw);
  const clampedZoom = clampZoom(zoom);
  const zoomPct = Math.round(clampedZoom * 100);

  const activeNodeIds = new Set<string>();
  for (const r of routes) {
    if (r.state === "active") {
      activeNodeIds.add(r.from);
      activeNodeIds.add(r.to);
    }
  }

  const resolvedLabels: ResolvedOrbitLabel[] = resolveOrbitLabels({
    placedNodes: layout.placedNodes,
    labelMode,
    selectedId: selectedNodeId,
    activeNodeIds,
    viewportWidth,
    zoom: clampedZoom,
    canvasWidth: layout.width,
    canvasHeight: layout.height,
  });
  const labelByNodeId = new Map(resolvedLabels.map((l) => [l.nodeId, l]));
  const suppressedCount = resolvedLabels.filter((l) => l.suppressed).length;

  const nodeById = new Map(nodes.map((n) => [n.id, n]));
  const uniqueRoutes = filterOrbitRoutes(routes, "all");
  const blockedCount = uniqueRoutes.filter((r) => r.state === "blocked").length;
  const visibleRoutes = viewMode === "routes" ? filterOrbitRoutes(uniqueRoutes, routeFilter) : EMPTY_ROUTES;
  const inspectedRouteSummary =
    viewMode === "routes" && inspectedRouteId
      ? resolveOrbitRouteInspection(inspectedRouteId, uniqueRoutes, nodeById, recentEvents)
      : null;
  const inspectedRouteVisible = inspectedRouteId
    ? visibleRoutes.some((r) => r.id === inspectedRouteId)
    : false;
  const routeInspectorId = "orbit-route-inspector";
  const selectedNode = selectedNodeId ? nodeById.get(selectedNodeId) ?? null : null;
  const connectedRoutes = selectedNode
    ? routes.filter((r) => r.from === selectedNode.id || r.to === selectedNode.id)
    : [];
  const connectedRouteIds = new Set(connectedRoutes.map((r) => r.id));
  const nodeEvents = selectedNode
    ? recentEvents.filter(
        (ev) => ev.nodeId === selectedNode.id || (ev.routeId && connectedRouteIds.has(ev.routeId)),
      )
    : [];

  // Apply zoom and pan around canvas center.
  const transform = `translate(${layout.cx + panX} ${layout.cy + panY}) scale(${clampedZoom}) translate(${-layout.cx} ${-layout.cy})`;

  const handleNodeKeyDown = (nodeId: string) => (e: KeyboardEvent<SVGGElement>) => {
    if (ACTIVATE_KEYS.has(e.key)) {
      e.preventDefault();
      onSelectNode(nodeId);
    }
  };

  return (
    <section className="orbit-panel" aria-label={title} data-testid="orbit-constellation-panel">
      <header className="orbit-header">
        <div>
          <h2>{title}</h2>
          <p className="muted small">{subtitle}</p>
        </div>

        <div className="orbit-toolbar" role="toolbar" aria-label="Orbit controls" data-testid="orbit-toolbar">
          <button
            type="button"
            className={`orbit-btn${viewMode === "2d" ? " active" : ""}`}
            aria-pressed={viewMode === "2d"}
            data-testid="orbit-mode-2d"
            onClick={() => onViewModeChange?.("2d")}
          >
            {yaw === undefined ? "2D" : "3D"}
          </button>

          <button
            type="button"
            className={`orbit-btn${viewMode === "routes" ? " active" : ""}`}
            aria-pressed={viewMode === "routes"}
            data-testid="orbit-mode-routes"
            onClick={() => onViewModeChange?.("routes")}
          >
            Routes
          </button>

          {viewMode === "2d" && (
            <>
              <button
                type="button"
                className="orbit-btn"
                data-testid="orbit-labels-btn"
                onClick={onCycleLabelMode}
                aria-label={`Cycle label density (currently ${LABEL_MODE_DISPLAY[labelMode]})`}
              >
                Labels: {LABEL_MODE_DISPLAY[labelMode]}
              </button>

              <div className="orbit-tool-group" role="group" aria-label="Zoom controls">
                <button
                  type="button"
                  className="orbit-btn orbit-btn-compact"
                  data-testid="orbit-zoom-out"
                  aria-label="Zoom out"
                  disabled={clampedZoom <= MIN_ZOOM}
                  onClick={onZoomOut}
                >
                  −
                </button>
                <span className="orbit-zoom-readout" data-testid="orbit-zoom-readout">
                  {zoomPct}%
                </span>
                <button
                  type="button"
                  className="orbit-btn orbit-btn-compact"
                  data-testid="orbit-zoom-in"
                  aria-label="Zoom in"
                  disabled={clampedZoom >= MAX_ZOOM}
                  onClick={onZoomIn}
                >
                  +
                </button>
                <button
                  type="button"
                  className="orbit-btn orbit-btn-compact"
                  data-testid="orbit-zoom-reset"
                  onClick={onResetView}
                >
                  Reset
                </button>
              </div>
            </>
          )}

          <button
            type="button"
            className="orbit-btn"
            data-testid="orbit-guide-btn"
            aria-haspopup="dialog"
            onClick={(e) => {
              e.currentTarget.focus();
              onOpenGuide("controls");
            }}
          >
            ? Guide
          </button>
        </div>
      </header>

      {viewMode === "routes" ? (
        <div
          className="orbit-timetable-panel"
          data-testid="orbit-routes-timetable"
          tabIndex={-1}
          ref={onRegisterTimetablePanelRef}
          onKeyDown={onTimetableKeyDown}
        >
          <div className="orbit-timetable-bar">
            <span className="muted small" data-testid="orbit-routes-count">
              Showing {visibleRoutes.length} of {uniqueRoutes.length} routes
            </span>
            <button
              type="button"
              className={`orbit-btn${routeFilter === "blocked" ? " active" : ""}`}
              aria-pressed={routeFilter === "blocked"}
              data-testid="orbit-routes-filter-blocked"
              onClick={() => onRouteFilterChange?.(routeFilter === "blocked" ? "all" : "blocked")}
            >
              Blocked ({blockedCount})
            </button>
          </div>

          {visibleRoutes.length === 0 ? (
            <div className="empty" role="status" aria-live="polite" data-testid="orbit-routes-empty">
              {routeFilter === "blocked"
                ? "No blocked routes in the current snapshot."
                : "No routes available in the current snapshot."}
            </div>
          ) : (
            <div className="orbit-timetable-wrap">
              <table className="orbit-timetable" aria-label="Fleet route timetable" data-testid="orbit-routes-table">
                <thead>
                  <tr>
                    <th scope="col">Source</th>
                    <th scope="col">Destination</th>
                    <th scope="col">State</th>
                    <th scope="col">Last observation</th>
                    <th scope="col">Action</th>
                  </tr>
                </thead>
                <tbody>
                  {visibleRoutes.map((route) => {
                    const sourceLabel = nodeById.get(route.from)?.label ?? route.from;
                    const destLabel = nodeById.get(route.to)?.label ?? route.to;
                    const isInspected = inspectedRouteId === route.id;
                    return (
                      <tr
                        key={route.id}
                        data-route-id={route.id}
                        data-route-state={route.state}
                        data-route-inspected={isInspected ? "true" : undefined}
                      >
                        <td>{sourceLabel}</td>
                        <td>{destLabel}</td>
                        <td>
                          <span className={`orbit-pill orbit-route-pill orbit-route-state-${route.state}`}>
                            {ROUTE_STATE_DISPLAY[route.state]}
                          </span>
                        </td>
                        <td className="orbit-timetable-obs">{route.updatedAt ?? "Unknown"}</td>
                        <td>
                          <div className="orbit-timetable-actions">
                            <button
                              type="button"
                              className={`orbit-btn orbit-btn-compact${isInspected ? " active" : ""}`}
                              data-testid={`orbit-route-inspect-${route.id}`}
                              aria-label={`Inspect route ${sourceLabel} to ${destLabel} (${ROUTE_STATE_DISPLAY[route.state]})`}
                              aria-expanded={isInspected}
                              aria-controls={isInspected ? routeInspectorId : undefined}
                              ref={(el) => onRegisterRouteInspectRef?.(route.id, el)}
                              onFocus={() => onRouteControlFocus?.("inspect", route.id)}
                              onKeyDown={(e) => {
                                if (e.key === "Enter") {
                                  e.preventDefault();
                                  onInspectRoute?.(isInspected ? null : route.id);
                                }
                              }}
                              onClick={() => onInspectRoute?.(isInspected ? null : route.id)}
                            >
                              Inspect
                            </button>
                            <button
                              type="button"
                              className="orbit-btn orbit-btn-compact"
                              data-testid={`orbit-route-action-${route.id}`}
                              aria-label={`Open route ${sourceLabel} to ${destLabel} (${ROUTE_STATE_DISPLAY[route.state]})`}
                              disabled={!onRouteClick}
                              ref={(el) => onRegisterRouteActionRef?.(route.id, el)}
                              onFocus={() => onRouteControlFocus?.("action", route.id)}
                              onClick={() => onRouteClick?.(route)}
                            >
                              Open
                            </button>
                          </div>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}

          {inspectedRouteSummary && (
            <aside
              id={routeInspectorId}
              className="orbit-route-inspector"
              aria-labelledby="orbit-route-inspector-title"
              data-testid="orbit-route-inspector"
              data-inspected-route-id={inspectedRouteSummary.routeId}
            >
              <div className="orbit-inspector-head">
                <div>
                  <h3 id="orbit-route-inspector-title" className="orbit-inspector-title">
                    {inspectedRouteSummary.available
                      ? `${inspectedRouteSummary.fromLabel} → ${inspectedRouteSummary.toLabel}`
                      : "Inspected route unavailable"}
                  </h3>
                  <p className="muted small" style={{ margin: "2px 0 0" }} data-testid="orbit-route-inspector-id">
                    Route {inspectedRouteSummary.routeId}
                    {inspectedRouteSummary.route?.label ? ` · ${inspectedRouteSummary.route.label}` : ""}
                  </p>
                </div>
                <button
                  type="button"
                  className="orbit-btn orbit-btn-compact"
                  data-testid="orbit-route-inspector-close"
                  aria-label={`Close inspection for route ${inspectedRouteSummary.routeId}`}
                  ref={onRegisterRouteInspectorCloseRef}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      onCloseInspectRoute?.();
                    }
                  }}
                  onClick={() => onCloseInspectRoute?.()}
                >
                  Close
                </button>
              </div>

              {!inspectedRouteSummary.available ? (
                <div
                  className="orbit-route-inspector-unavailable"
                  role="status"
                  aria-live="polite"
                  data-testid="orbit-route-inspector-unavailable"
                >
                  Route <strong>{inspectedRouteSummary.routeId}</strong> is no longer present in live updates.
                  Close to return to the timetable.
                </div>
              ) : (
                <>
                  <dl className="orbit-facts">
                    <dt>Endpoints</dt>
                    <dd data-testid="orbit-route-inspector-endpoints">
                      {inspectedRouteSummary.fromLabel} → {inspectedRouteSummary.toLabel}
                    </dd>
                    <dt>State</dt>
                    <dd data-testid="orbit-route-inspector-state">
                      <span
                        className={`orbit-pill orbit-route-pill orbit-route-state-${inspectedRouteSummary.route!.state}`}
                      >
                        {inspectedRouteSummary.stateLabel}
                      </span>
                    </dd>
                    <dt>Observation time</dt>
                    <dd data-testid="orbit-route-inspector-observation">
                      {inspectedRouteSummary.observationTime}
                    </dd>
                    <dt>Latest event</dt>
                    <dd data-testid="orbit-route-inspector-event">
                      {inspectedRouteSummary.latestEventSummary ?? "No recent event summary"}
                      {inspectedRouteSummary.latestEventSummary &&
                      inspectedRouteSummary.latestEvent?.timestamp
                        ? ` (${inspectedRouteSummary.latestEvent.timestamp})`
                        : ""}
                    </dd>
                    {inspectedRouteSummary.route?.throughput && (
                      <>
                        <dt>Throughput</dt>
                        <dd data-testid="orbit-route-inspector-throughput">
                          {inspectedRouteSummary.route.throughput}
                        </dd>
                      </>
                    )}
                  </dl>
                  {!inspectedRouteVisible && routeFilter === "blocked" && (
                    <p className="muted small" style={{ margin: 0 }} data-testid="orbit-route-inspector-filtered-note">
                      This route no longer matches the active Blocked filter; filter remains unchanged.
                    </p>
                  )}
                </>
              )}
            </aside>
          )}
        </div>
      ) : nodes.length === 0 ? (
        <div className="empty" role="status" aria-live="polite" data-testid="orbit-empty">
          <strong>No fleet nodes available.</strong> Nodes appear here once Fleet Watch receives live telemetry.
        </div>
      ) : (
        <div className="orbit-layout">
          <div className="orbit-stage">
            <svg
              className="orbit-svg"
              viewBox={`0 0 ${layout.width} ${layout.height}`}
              role="group"
              aria-label={yaw === undefined ? "2D Fleet Visualizer" : "3D Fleet Visualizer"}
              preserveAspectRatio="xMidYMid meet"
              data-testid="orbit-svg"
            >
              <defs>
                <marker
                  id="orbit-arrow-active"
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="6"
                  markerHeight="6"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="var(--accent, #38d39f)" />
                </marker>
                <marker
                  id="orbit-arrow-idle"
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="5.5"
                  markerHeight="5.5"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="var(--muted, #8b97ad)" />
                </marker>
                <marker
                  id="orbit-arrow-blocked"
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="6"
                  markerHeight="6"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="var(--bad, #f2686b)" />
                </marker>
              </defs>

              <g transform={transform} data-testid="orbit-viewport-group">
                {/* Concentric orbital rings */}
                <g aria-hidden="true">
                  {layout.rings.map((radius) => yaw === undefined
                    ? <circle key={radius} className="orbit-ring" cx={layout.cx} cy={layout.cy} r={radius} />
                    : <polygon key={radius} className="orbit-ring" points={projectedRing(radius, yaw)} />)}
                </g>

                {/* Directional routes + animated trailing flow dots on active routes */}
                <g aria-hidden="true" data-testid="orbit-routes-layer">
                  {layout.placedRoutes.map((placedRoute) => {
                    const { route, pathD } = placedRoute;
                    const highlighted =
                      selectedNodeId !== null &&
                      (route.from === selectedNodeId || route.to === selectedNodeId);
                    const markerId =
                      route.state === "active"
                        ? "url(#orbit-arrow-active)"
                        : route.state === "blocked"
                          ? "url(#orbit-arrow-blocked)"
                          : "url(#orbit-arrow-idle)";

                    return (
                      <g key={route.id} data-route-id={route.id} data-route-state={route.state}>
                        <path
                          id={`orbit-route-path-${route.id}`}
                          d={pathD}
                          className={`orbit-route orbit-route-${route.state}${highlighted ? " highlighted" : ""}`}
                          markerEnd={markerId}
                          onClick={onRouteClick ? () => onRouteClick(route) : undefined}
                        />
                        {!reduced && route.state === "active" &&
                          FLOW_DOT_OFFSETS.map((dot, dotIdx) => (
                            <circle
                              key={`${route.id}-dot-${dotIdx}`}
                              className="orbit-flow-dot"
                              r={dot.r}
                              opacity={dot.opacity}
                              data-flow-route={route.id}
                            >
                              <animateMotion
                                dur="2.1s"
                                begin={dot.begin}
                                repeatCount="indefinite"
                                path={pathD}
                              />
                            </circle>
                          ))}
                      </g>
                    );
                  })}
                </g>

                {/* Interactive fleet nodes */}
                <g data-testid="orbit-nodes-layer">
                  {layout.placedNodes.map((placed) => {
                    const { node, x, y, r } = placed;
                    const isSelected = node.id === selectedNodeId;
                    return (
                      <g
                        key={node.id}
                        role="button"
                        tabIndex={0}
                        aria-pressed={isSelected}
                        aria-label={orbitNodeAriaLabel(node)}
                        data-orbit-node={node.id}
                        data-orbit-role={node.role}
                        data-orbit-status={node.status}
                        className={`orbit-node orbit-status-${node.status}${isSelected ? " selected" : ""}`}
                        transform={`translate(${x} ${y})`}
                        onClick={() => onSelectNode(node.id)}
                        onKeyDown={handleNodeKeyDown(node.id)}
                      >
                        {node.status === "active" && (
                          <circle className="orbit-node-halo" r={r + 5} />
                        )}
                        <NodeGlyph placed={placed} />
                        <circle className="orbit-node-core" r={Math.max(3.5, Math.round(r * 0.34))} />
                      </g>
                    );
                  })}
                </g>

                {/* Collision-avoided labels */}
                {labelMode !== "off" && (
                  <g aria-hidden="true" data-testid="orbit-labels-layer">
                    {layout.placedNodes.map(({ node }) => {
                      const lbl = labelByNodeId.get(node.id);
                      if (!lbl || !lbl.visible) return null;
                      const pillW = Math.max(42, lbl.text.length * 6.4 + 14);
                      const pillH = 18;
                      return (
                        <g
                          key={`label-${node.id}`}
                          data-orbit-label={node.id}
                          data-nudged={lbl.nudged ? "true" : "false"}
                          transform={`translate(${lbl.x} ${lbl.y})`}
                        >
                          <rect
                            className="orbit-label-bg"
                            x={-pillW / 2}
                            y={-pillH / 2}
                            width={pillW}
                            height={pillH}
                            rx={5}
                          />
                          <text
                            className="orbit-label-text"
                            textAnchor="middle"
                            dominantBaseline="central"
                          >
                            {lbl.text}
                          </text>
                        </g>
                      );
                    })}
                  </g>
                )}
              </g>
            </svg>

            {labelMode !== "off" && suppressedCount > 0 && (
              <p className="orbit-label-suppressed-note" data-testid="orbit-suppressed-note">
                {suppressedCount} crowded {suppressedCount === 1 ? "label" : "labels"} hidden to prevent overlap.
                Zoom in or click a node to inspect.
              </p>
            )}
          </div>

          {/* Click/Tap Node Inspector */}
          <aside className="orbit-inspector" aria-label="Orbit node inspector" data-testid="orbit-inspector">
            {!selectedNode ? (
              <div>
                <h3 className="orbit-inspector-title">Node Inspector</h3>
                <p className="muted small">
                  Select a node to inspect its role, live status, utilization, and recent route activity.
                </p>
              </div>
            ) : (
              <>
                <div className="orbit-inspector-head">
                  <div>
                    <h3 className="orbit-inspector-title" data-testid="inspector-node-label">
                      {selectedNode.label}
                    </h3>
                    {selectedNode.subtitle && (
                      <p className="muted small" style={{ margin: "2px 0 0" }}>
                        {selectedNode.subtitle}
                      </p>
                    )}
                  </div>
                  <button
                    type="button"
                    className="orbit-btn orbit-btn-compact"
                    aria-label="Clear node selection"
                    data-testid="inspector-clear"
                    onClick={() => onSelectNode(null)}
                  >
                    Clear
                  </button>
                </div>

                <div className={`orbit-status-${selectedNode.status}`}>
                  <span className="orbit-pill" data-testid="inspector-node-status">
                    <span className="orbit-pill-dot" aria-hidden="true" />
                    {STATUS_DISPLAY[selectedNode.status]}
                  </span>
                </div>

                <dl className="orbit-facts">
                  <dt>Role</dt>
                  <dd data-testid="inspector-node-role">
                    {ROLE_LABEL[selectedNode.role]} ({ROLE_RING_LABEL[selectedNode.role]})
                  </dd>
                  <dt>Utilization</dt>
                  <dd data-testid="inspector-node-utilization">
                    {formatUtilization(selectedNode.utilizationPct)}
                  </dd>
                  <dt>Last seen</dt>
                  <dd>{selectedNode.lastSeen ?? "Unknown"}</dd>
                  {selectedNode.detail && (
                    <>
                      <dt>Detail</dt>
                      <dd>{selectedNode.detail}</dd>
                    </>
                  )}
                </dl>

                <div>
                  <p className="orbit-guide-section-title">Recent Route Activity</p>
                  {connectedRoutes.length === 0 && nodeEvents.length === 0 ? (
                    <p className="muted small" style={{ margin: 0 }}>
                      No connected routes recorded for this node.
                    </p>
                  ) : (
                    <ul className="orbit-activity-list" data-testid="inspector-route-activity">
                      {connectedRoutes.map((route) => {
                        const outgoing = route.from === selectedNode.id;
                        const partnerId = outgoing ? route.to : route.from;
                        const partnerLabel = nodeById.get(partnerId)?.label ?? partnerId;
                        return (
                          <li key={route.id} className="orbit-activity-item" data-activity-route={route.id}>
                            <div className="orbit-activity-row">
                              <strong>
                                {outgoing ? `→ ${partnerLabel}` : `← ${partnerLabel}`}
                              </strong>
                              <span className="orbit-pill">{ROUTE_STATE_DISPLAY[route.state]}</span>
                            </div>
                            <span className="muted">
                              {route.label ?? (outgoing ? "Outbound route" : "Inbound route")}
                              {route.throughput ? ` · ${route.throughput}` : ""}
                              {route.updatedAt ? ` · ${route.updatedAt}` : ""}
                            </span>
                          </li>
                        );
                      })}
                      {nodeEvents.map((ev, i) => (
                        <li key={ev.id ?? `ev-${i}`} className="orbit-activity-item" data-activity-event={ev.type}>
                          <div className="orbit-activity-row">
                            <strong>{ev.summary ?? ev.type}</strong>
                            {ev.timestamp && <span className="muted">{ev.timestamp}</span>}
                          </div>
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              </>
            )}
          </aside>
        </div>
      )}

      {guideOpen && (
        <OrbitAndFleetGuideModal
          open
          activeTab={guideTab}
          onTabChange={onGuideTabChange}
          onClose={onCloseGuide}
        />
      )}
    </section>
  );
}

function eventIdentityKey(event: OrbitSseEvent): string {
  if (typeof event.id === "string" && event.id.length > 0) {
    return `id:${event.id}`;
  }
  return `sig:${JSON.stringify([
    event.type,
    event.nodeId ?? null,
    event.routeId ?? null,
    event.status ?? null,
    event.routeState ?? null,
    event.utilizationPct ?? null,
    event.summary ?? null,
    event.timestamp ?? null,
  ])}`;
}

function mergeRecentEvents(
  subscribed: readonly OrbitSseEvent[],
  history: readonly OrbitSseEvent[],
): OrbitSseEvent[] {
  const byKey = new Map<string, { event: OrbitSseEvent; timestampMs: number | null; order: number }>();
  let order = 0;

  for (const event of [...subscribed, ...history]) {
    const key = eventIdentityKey(event);
    const timestampMs = parseOrbitEventTimestamp(event.timestamp);
    const existing = byKey.get(key);
    if (!existing) {
      byKey.set(key, { event, timestampMs, order: order++ });
    } else if (
      (existing.timestampMs === null && timestampMs !== null) ||
      (existing.timestampMs !== null && timestampMs !== null && timestampMs > existing.timestampMs)
    ) {
      byKey.set(key, { event, timestampMs, order: existing.order });
    }
  }

  return Array.from(byKey.values())
    .sort((a, b) => {
      if (a.timestampMs !== null && b.timestampMs !== null && a.timestampMs !== b.timestampMs) {
        return b.timestampMs - a.timestampMs;
      }
      if (a.timestampMs !== null && b.timestampMs === null) return -1;
      if (a.timestampMs === null && b.timestampMs !== null) return 1;
      return a.order - b.order;
    })
    .slice(0, MAX_RECENT_EVENTS)
    .map((entry) => entry.event);
}

/**
 * Stateful Live Orbit Constellation Panel.
 * Handles toolbar state, ResizeObserver viewport measurement for collision avoidance,
 * and optional live SSE event subscriptions.
 */
export function OrbitConstellationPanel({
  nodes = EMPTY_NODES,
  routes = EMPTY_ROUTES,
  title,
  subtitle,
  initialLabelMode = "compact",
  yaw,
  initialViewMode = "2d",
  initialRouteFilter = "all",
  initialSelectedNodeId = null,
  initialInspectedRouteId = null,
  initialZoom = 1,
  initialGuideOpen = false,
  initialGuideTab = "controls",
  viewportWidth: initialViewportWidth = 640,
  recentEvents = EMPTY_EVENTS,
  onSelectNode,
  onRouteClick,
  onEvent,
  subscribeEvents,
}: OrbitConstellationPanelProps = {}) {
  const reduced = useReducedMapMotion();
  const [labelMode, setLabelMode] = useState<OrbitLabelMode>(initialLabelMode);
  const [viewMode, setViewMode] = useState<OrbitViewMode>(initialViewMode);
  const [routeFilter, setRouteFilter] = useState<OrbitRouteFilter>(initialRouteFilter);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(initialSelectedNodeId);
  const [inspectedRouteId, setInspectedRouteId] = useState<string | null>(initialInspectedRouteId);
  const [zoom, setZoom] = useState<number>(() => clampZoom(initialZoom));
  const [pan, setPan] = useState<{ x: number; y: number }>({ x: 0, y: 0 });
  const [viewportWidth, setViewportWidth] = useState<number>(initialViewportWidth);
  const [guideOpen, setGuideOpen] = useState<boolean>(initialGuideOpen);
  const [guideTab, setGuideTab] = useState<OrbitGuideTab>(initialGuideTab);
  const [liveNodes, setLiveNodes] = useState<OrbitNode[]>(() => [...nodes]);
  const [liveRoutes, setLiveRoutes] = useState<OrbitRoute[]>(() => [...routes]);
  const [subscribedEvents, setSubscribedEvents] = useState<readonly OrbitSseEvent[]>(EMPTY_EVENTS);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const timetablePanelRef = useRef<HTMLDivElement | null>(null);
  const routeInspectRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const routeActionRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const routeInspectorCloseRef = useRef<HTMLButtonElement | null>(null);
  const focusedRowControlRef = useRef<{ kind: "inspect" | "action"; routeId: string } | null>(null);
  const pendingReturnFocusRouteIdRef = useRef<string | null>(null);
  const prevVisibleRouteSignatureRef = useRef<string>("");

  // New snapshots from the parent replace the nodes and routes built up from events.
  const [syncedNodes, setSyncedNodes] = useState(nodes);
  if (syncedNodes !== nodes) {
    setSyncedNodes(nodes);
    setLiveNodes([...nodes]);
  }
  const [syncedRoutes, setSyncedRoutes] = useState(routes);
  if (syncedRoutes !== routes) {
    setSyncedRoutes(routes);
    setLiveRoutes([...routes]);
  }

  // eslint-disable-next-line no-restricted-syntax -- daemon event subscription, closed on cleanup.
  useEffect(() => {
    if (!subscribeEvents) return;
    const unsubscribe = subscribeEvents((ev) => {
      onEvent?.(ev);
      setSubscribedEvents((prev) => mergeRecentEvents([ev], prev));
      setLiveNodes((prevNodes) => applyOrbitEvent(prevNodes, [], ev).nodes);
      setLiveRoutes((prevRoutes) => applyOrbitEvent([], prevRoutes, ev).routes);
    });
    return () => {
      if (typeof unsubscribe === "function") unsubscribe();
    };
  }, [subscribeEvents, onEvent]);

  // eslint-disable-next-line no-restricted-syntax -- ResizeObserver on the map, disconnected on cleanup.
  useEffect(() => {
    const el = containerRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect?.width;
      if (typeof width === "number" && width > 0) setViewportWidth(Math.round(width));
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const nodeMap = useMemo(() => new Map(liveNodes.map((n) => [n.id, n])), [liveNodes]);

  const visibleRouteSignature = useMemo(() => {
    if (viewMode !== "routes") return "";
    return filterOrbitRoutes(filterOrbitRoutes(liveRoutes, "all"), routeFilter)
      .map((r) => r.id)
      .join("\0");
  }, [liveRoutes, routeFilter, viewMode]);

  // eslint-disable-next-line no-restricted-syntax -- document focus and pointer listeners for row focus.
  useEffect(() => {
    if (typeof document === "undefined") return;
    const onFocusIn = (ev: globalThis.FocusEvent) => {
      const focused = focusedRowControlRef.current;
      if (!focused) return;
      const expectedEl =
        focused.kind === "inspect"
          ? routeInspectRefs.current.get(focused.routeId)
          : routeActionRefs.current.get(focused.routeId);
      if (ev.target !== expectedEl) {
        focusedRowControlRef.current = null;
      }
    };
    const onPointerDown = (ev: Event) => {
      const focused = focusedRowControlRef.current;
      if (!focused) return;
      const expectedEl =
        focused.kind === "inspect"
          ? routeInspectRefs.current.get(focused.routeId)
          : routeActionRefs.current.get(focused.routeId);
      if (expectedEl && ev.target instanceof Node && !expectedEl.contains(ev.target)) {
        focusedRowControlRef.current = null;
      }
    };
    document.addEventListener("focusin", onFocusIn);
    document.addEventListener("pointerdown", onPointerDown);
    return () => {
      document.removeEventListener("focusin", onFocusIn);
      document.removeEventListener("pointerdown", onPointerDown);
    };
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- restore DOM focus after route rows change.
  useEffect(() => {
    if (typeof document === "undefined") return;

    const returnRouteId = pendingReturnFocusRouteIdRef.current;
    if (returnRouteId !== null && inspectedRouteId === null) {
      pendingReturnFocusRouteIdRef.current = null;
      const triggerEl = routeInspectRefs.current.get(returnRouteId);
      if (triggerEl && triggerEl.isConnected) {
        triggerEl.focus();
        focusedRowControlRef.current = { kind: "inspect", routeId: returnRouteId };
      } else if (timetablePanelRef.current?.isConnected) {
        timetablePanelRef.current.focus();
      }
    }

    const prevSig = prevVisibleRouteSignatureRef.current;
    prevVisibleRouteSignatureRef.current = visibleRouteSignature;
    if (
      viewMode === "routes" &&
      prevSig !== "" &&
      prevSig !== visibleRouteSignature &&
      focusedRowControlRef.current !== null
    ) {
      const activeEl = document.activeElement;
      const focusDropped =
        !activeEl || activeEl === document.body || activeEl === document.documentElement;
      if (focusDropped) {
        const { kind, routeId } = focusedRowControlRef.current;
        const targetEl =
          kind === "inspect"
            ? routeInspectRefs.current.get(routeId)
            : routeActionRefs.current.get(routeId);
        if (targetEl && targetEl.isConnected) {
          targetEl.focus();
        } else if (inspectedRouteId === routeId && routeInspectorCloseRef.current?.isConnected) {
          focusedRowControlRef.current = null;
          routeInspectorCloseRef.current.focus();
        } else {
          focusedRowControlRef.current = null;
        }
      }
    }
  }, [inspectedRouteId, visibleRouteSignature, viewMode]);

  const handleInspectRoute = (routeId: string | null) => {
    if (routeId === null && inspectedRouteId !== null) {
      pendingReturnFocusRouteIdRef.current = inspectedRouteId;
    } else {
      pendingReturnFocusRouteIdRef.current = null;
    }
    setInspectedRouteId(routeId);
  };

  const handleTimetableKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape" && inspectedRouteId !== null) {
      e.preventDefault();
      handleInspectRoute(null);
    }
  };

  const handleSelectNode = (nodeId: string | null) => {
    setSelectedNodeId(nodeId);
    onSelectNode?.(nodeId ? nodeMap.get(nodeId) ?? null : null);
  };

  return (
    <div ref={containerRef}>
      <OrbitConstellationView
        nodes={liveNodes}
        routes={liveRoutes}
        title={title}
        subtitle={subtitle}
        yaw={yaw} reduced={reduced}
        labelMode={labelMode}
        viewMode={viewMode}
        routeFilter={routeFilter}
        selectedNodeId={selectedNodeId}
        inspectedRouteId={inspectedRouteId}
        zoom={zoom}
        panX={pan.x}
        panY={pan.y}
        viewportWidth={viewportWidth}
        guideOpen={guideOpen}
        guideTab={guideTab}
        recentEvents={mergeRecentEvents(subscribedEvents, recentEvents)}
        onCycleLabelMode={() => setLabelMode((m) => nextLabelMode(m))}
        onViewModeChange={setViewMode}
        onRouteFilterChange={setRouteFilter}
        onZoomIn={() => setZoom((z) => clampZoom(z + ZOOM_STEP))}
        onZoomOut={() => setZoom((z) => clampZoom(z - ZOOM_STEP))}
        onResetView={() => {
          setZoom(1);
          setPan({ x: 0, y: 0 });
        }}
        onSelectNode={handleSelectNode}
        onRouteClick={onRouteClick}
        onInspectRoute={handleInspectRoute}
        onCloseInspectRoute={() => handleInspectRoute(null)}
        onRegisterTimetablePanelRef={(el) => {
          timetablePanelRef.current = el;
        }}
        onRegisterRouteInspectRef={(routeId, el) => {
          if (el) routeInspectRefs.current.set(routeId, el);
          else routeInspectRefs.current.delete(routeId);
        }}
        onRegisterRouteActionRef={(routeId, el) => {
          if (el) routeActionRefs.current.set(routeId, el);
          else routeActionRefs.current.delete(routeId);
        }}
        onRegisterRouteInspectorCloseRef={(el) => {
          routeInspectorCloseRef.current = el;
        }}
        onRouteControlFocus={(kind, routeId) => {
          focusedRowControlRef.current = { kind, routeId };
        }}
        onTimetableKeyDown={handleTimetableKeyDown}
        onOpenGuide={(tab = "controls") => {
          setGuideTab(tab);
          setGuideOpen(true);
        }}
        onCloseGuide={() => setGuideOpen(false)}
        onGuideTabChange={setGuideTab}
      />
    </div>
  );
}
