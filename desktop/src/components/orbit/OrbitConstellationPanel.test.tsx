import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

import {
  FLEET_ROLES_LEGEND,
  FLEET_STATES_LEGEND,
  ORBIT_CONTROLS_GUIDE,
  OrbitAndFleetGuideModal,
  OrbitAndFleetGuideModalView,
} from "./OrbitAndFleetGuideModal";
import {
  MAX_ZOOM,
  MIN_ZOOM,
  ZOOM_STEP,
  boxesOverlap,
  clampZoom,
  labelPriority,
  layoutOrbitConstellation,
  resolveOrbitLabels,
} from "./orbitLayout";
import { OrbitConstellationPanel, OrbitConstellationView } from "./OrbitConstellationPanel";
import {
  applyOrbitEvent,
  formatUtilization,
  nextLabelMode,
  type OrbitGuideTab,
  type OrbitLabelMode,
  type OrbitNode,
  type OrbitRoute,
  type OrbitSseEvent,
} from "./types";

const SAMPLE_NODES: OrbitNode[] = [
  {
    id: "hub-core",
    label: "Fleet Watch Hub",
    shortLabel: "FW Hub",
    role: "hub",
    status: "active",
    utilizationPct: 42,
    subtitle: "Primary coordinator",
    lastSeen: "2s ago",
  },
  {
    id: "prov-claude",
    label: "Claude Max",
    shortLabel: "Claude",
    role: "provider",
    status: "active",
    utilizationPct: 68,
    lastSeen: "3s ago",
  },
  {
    id: "prov-codex",
    label: "Codex Pro",
    shortLabel: "Codex",
    role: "provider",
    status: "capped",
    utilizationPct: 96,
    lastSeen: "5s ago",
  },
  {
    id: "mach-win",
    label: "Workstation Win11",
    shortLabel: "Win11",
    role: "machine",
    status: "active",
    utilizationPct: 51,
    lastSeen: "1s ago",
  },
  {
    id: "harn-t3",
    label: "T3 Code Harness",
    shortLabel: "T3 Code",
    role: "harness",
    status: "standby",
    utilizationPct: 18,
    lastSeen: "12s ago",
  },
  {
    id: "safe-gate",
    label: "Quota Safety Gate",
    shortLabel: "Safety Gate",
    role: "safety",
    status: "unknown",
    utilizationPct: null,
    detail: "Awaiting first telemetry heartbeat",
    lastSeen: null,
  },
];

const SAMPLE_ROUTES: OrbitRoute[] = [
  {
    id: "r-hub-claude",
    from: "hub-core",
    to: "prov-claude",
    state: "active",
    label: "Primary inference route",
    throughput: "14 req/m",
    updatedAt: "1s ago",
  },
  {
    id: "r-hub-codex",
    from: "hub-core",
    to: "prov-codex",
    state: "blocked",
    label: "Held at weekly cap",
    throughput: null,
    updatedAt: "9s ago",
  },
  {
    id: "r-win-t3",
    from: "mach-win",
    to: "harn-t3",
    state: "idle",
    label: "Standby worker link",
    updatedAt: "4m ago",
  },
];

const SAMPLE_EVENTS: OrbitSseEvent[] = [
  {
    id: "ev-1",
    type: "route_pulse",
    routeId: "r-hub-claude",
    nodeId: "prov-claude",
    summary: "Dispatched batch to Claude Max",
    timestamp: "14:55:02",
  },
];

/** Expand a hook-free React element tree so click/keyboard handlers can be invoked directly in Node. */
function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") return expand((el.type as (p: unknown) => ReactNode)(el.props));
  return [el, ...expand(el.props.children as ReactNode)];
}

function byTestId(tree: ReactElement[], testId: string): ReactElement<Record<string, unknown>> {
  const found = tree.find((el) => el.props["data-testid"] === testId);
  if (!found) throw new Error(`Element with data-testid="${testId}" not found`);
  return found;
}

function byProp(tree: ReactElement[], prop: string, value: string): ReactElement<Record<string, unknown>> {
  const found = tree.find((el) => el.props[prop] === value);
  if (!found) throw new Error(`Element with ${prop}="${value}" not found`);
  return found;
}

function countOccurrences(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

describe("OrbitConstellationPanel rendering (nodes, routes, arrowheads, flow dots)", () => {
  it("renders all five node roles and directional routes with arrowheads and trailing flow dots on active routes", () => {
    const html = renderToStaticMarkup(
      <OrbitConstellationPanel nodes={SAMPLE_NODES} routes={SAMPLE_ROUTES} recentEvents={SAMPLE_EVENTS} />,
    );

    // All 5 roles present
    expect(html).toContain('data-orbit-role="hub"');
    expect(html).toContain('data-orbit-role="provider"');
    expect(html).toContain('data-orbit-role="machine"');
    expect(html).toContain('data-orbit-role="harness"');
    expect(html).toContain('data-orbit-role="safety"');

    // Directional arrowhead markers defined and attached to routes
    expect(html).toContain('id="orbit-arrow-active"');
    expect(html).toContain('id="orbit-arrow-idle"');
    expect(html).toContain('id="orbit-arrow-blocked"');
    expect(html).toContain('marker-end="url(#orbit-arrow-active)"');
    expect(html).toContain('marker-end="url(#orbit-arrow-idle)"');
    expect(html).toContain('marker-end="url(#orbit-arrow-blocked)"');

    // Active route has animated trailing flow dots; idle & blocked routes do not
    expect(countOccurrences(html, 'data-flow-route="r-hub-claude"')).toBe(3);
    expect(html).toContain("<animateMotion");
    expect(html).not.toContain('data-flow-route="r-win-t3"');
    expect(html).not.toContain('data-flow-route="r-hub-codex"');

    // Idle route carries recessed class
    expect(html).toContain("orbit-route orbit-route-idle");
    expect(html).toContain("orbit-route orbit-route-active");
    expect(html).toContain("orbit-route orbit-route-blocked");
  });

  it("uses the Visualizer display label instead of Constellation", () => {
    const html = renderToStaticMarkup(<OrbitConstellationPanel nodes={SAMPLE_NODES} routes={SAMPLE_ROUTES} />);
    expect(html).toContain("Live Visualizer");
    expect(html).toContain('aria-label="2D Fleet Visualizer"');
    expect(html).toContain('data-testid="orbit-constellation-panel"');
    expect(html).not.toMatch(/Constellation/);
  });

  it("renders an honest empty state when no nodes are supplied", () => {
    const html = renderToStaticMarkup(<OrbitConstellationPanel nodes={[]} routes={[]} />);
    expect(html).toContain("No fleet nodes available.");
    expect(html).not.toContain('data-testid="orbit-svg"');
  });
});

describe("Labels: Compact -> Full -> Off cycling & screen-space collision avoidance", () => {
  it("cycles label modes Compact -> Full -> Off -> Compact", () => {
    expect(nextLabelMode("compact")).toBe("full");
    expect(nextLabelMode("full")).toBe("off");
    expect(nextLabelMode("off")).toBe("compact");

    let mode: OrbitLabelMode = "compact";
    const onCycleLabelMode = vi.fn(() => {
      mode = nextLabelMode(mode);
    });

    const renderView = (currentMode: OrbitLabelMode) =>
      expand(
        <OrbitConstellationView
          nodes={SAMPLE_NODES}
          routes={SAMPLE_ROUTES}
          labelMode={currentMode}
          selectedNodeId={null}
          zoom={1}
          panX={0}
          panY={0}
          viewportWidth={640}
          guideOpen={false}
          guideTab="controls"
          recentEvents={SAMPLE_EVENTS}
          onCycleLabelMode={onCycleLabelMode}
          onZoomIn={vi.fn()}
          onZoomOut={vi.fn()}
          onResetView={vi.fn()}
          onSelectNode={vi.fn()}
          onOpenGuide={vi.fn()}
          onCloseGuide={vi.fn()}
          onGuideTabChange={vi.fn()}
        />,
      );

    // Compact -> Full
    let tree = renderView(mode);
    (byTestId(tree, "orbit-labels-btn").props.onClick as () => void)();
    expect(mode).toBe("full");

    // Full -> Off
    tree = renderView(mode);
    (byTestId(tree, "orbit-labels-btn").props.onClick as () => void)();
    expect(mode).toBe("off");

    // Off hides the labels layer completely
    const offHtml = renderToStaticMarkup(
      <OrbitConstellationPanel nodes={SAMPLE_NODES} routes={SAMPLE_ROUTES} initialLabelMode="off" />,
    );
    expect(offHtml).toContain("Labels: Off");
    expect(offHtml).not.toContain('data-testid="orbit-labels-layer"');

    // Off -> Compact
    tree = renderView(mode);
    (byTestId(tree, "orbit-labels-btn").props.onClick as () => void)();
    expect(mode).toBe("compact");
  });

  it("guarantees ZERO overlapping visible labels on 360px and 430px mobile viewports even with dense nodes", () => {
    const denseNodes: OrbitNode[] = [
      ...SAMPLE_NODES,
      { id: "harn-a", label: "Harness Alpha Worker", role: "harness", status: "standby", utilizationPct: 12 },
      { id: "harn-b", label: "Harness Beta Worker", role: "harness", status: "standby", utilizationPct: 24 },
      { id: "harn-c", label: "Harness Gamma Worker", role: "harness", status: "offline", utilizationPct: null },
      { id: "mach-mac", label: "MacBook Pro Runner", role: "machine", status: "standby", utilizationPct: 33 },
      { id: "mach-vps", label: "Linux VPS Runner", role: "machine", status: "active", utilizationPct: 77 },
      { id: "safe-lic", label: "License Verifier Guard", role: "safety", status: "active", utilizationPct: 10 },
    ];
    const layout = layoutOrbitConstellation(denseNodes, SAMPLE_ROUTES);
    const activeIds = new Set(["hub-core", "prov-claude", "mach-vps"]);

    for (const viewportWidth of [360, 430]) {
      for (const labelMode of ["compact", "full"] as const) {
        const resolved = resolveOrbitLabels({
          placedNodes: layout.placedNodes,
          labelMode,
          selectedId: "harn-b",
          activeNodeIds: activeIds,
          viewportWidth,
          zoom: 1,
        });

        const visible = resolved.filter((r) => r.visible);
        expect(visible.length).toBeGreaterThan(0);

        // Selected node (highest priority) must remain visible
        const selectedLabel = resolved.find((r) => r.nodeId === "harn-b");
        expect(selectedLabel?.visible).toBe(true);

        // Pairwise zero-overlap check on screen-space bounding boxes
        for (let i = 0; i < visible.length; i++) {
          for (let j = i + 1; j < visible.length; j++) {
            expect(boxesOverlap(visible[i].screenBox, visible[j].screenBox, 0)).toBe(false);
          }
        }
      }
    }
  });

  it("sorts label priority strictly: selected > active > hub/provider > machine/safety/harness", () => {
    const active = new Set(["prov-claude"]);
    const pSelected = labelPriority(SAMPLE_NODES[4], "harn-t3", active);
    const pActiveHub = labelPriority(SAMPLE_NODES[0], "harn-t3", active);
    const pActiveProv = labelPriority(SAMPLE_NODES[1], "harn-t3", active);
    const pCappedProv = labelPriority(SAMPLE_NODES[2], "harn-t3", active);
    const pUnknownSafety = labelPriority(SAMPLE_NODES[5], "harn-t3", active);

    expect(pSelected).toBeGreaterThan(pActiveHub);
    expect(pActiveHub).toBeGreaterThan(pActiveProv);
    expect(pActiveProv).toBeGreaterThan(pCappedProv);
    expect(pCappedProv).toBeGreaterThan(pUnknownSafety);
  });
});

describe("Zoom & Reset controls", () => {
  it("clamps zoom bounds and triggers Zoom In, Zoom Out, and Reset handlers cleanly", () => {
    expect(clampZoom(0.1)).toBe(MIN_ZOOM);
    expect(clampZoom(9.9)).toBe(MAX_ZOOM);
    expect(clampZoom(Number.NaN)).toBe(1);

    let zoom = 1;
    let panX = 24;
    let panY = -18;

    const onZoomIn = vi.fn(() => {
      zoom = clampZoom(zoom + ZOOM_STEP);
    });
    const onZoomOut = vi.fn(() => {
      zoom = clampZoom(zoom - ZOOM_STEP);
    });
    const onResetView = vi.fn(() => {
      zoom = 1;
      panX = 0;
      panY = 0;
    });

    const tree = expand(
      <OrbitConstellationView
        nodes={SAMPLE_NODES}
        routes={SAMPLE_ROUTES}
        labelMode="compact"
        selectedNodeId={null}
        zoom={zoom}
        panX={panX}
        panY={panY}
        viewportWidth={640}
        guideOpen={false}
        guideTab="controls"
        recentEvents={SAMPLE_EVENTS}
        onCycleLabelMode={vi.fn()}
        onZoomIn={onZoomIn}
        onZoomOut={onZoomOut}
        onResetView={onResetView}
        onSelectNode={vi.fn()}
        onOpenGuide={vi.fn()}
        onCloseGuide={vi.fn()}
        onGuideTabChange={vi.fn()}
      />,
    );

    (byTestId(tree, "orbit-zoom-in").props.onClick as () => void)();
    expect(zoom).toBe(1.2);

    (byTestId(tree, "orbit-zoom-out").props.onClick as () => void)();
    expect(zoom).toBe(1);

    (byTestId(tree, "orbit-zoom-reset").props.onClick as () => void)();
    expect(zoom).toBe(1);
    expect(panX).toBe(0);
    expect(panY).toBe(0);

    const zoomedHtml = renderToStaticMarkup(
      <OrbitConstellationPanel nodes={SAMPLE_NODES} routes={SAMPLE_ROUTES} initialZoom={1.4} />,
    );
    expect(zoomedHtml).toContain("140%");
    expect(zoomedHtml).toContain("scale(1.4)");
  });
});

describe("Click/Tap Node Inspector & honest unknown telemetry", () => {
  it("lets Tab reach every node and activates a node by click, Enter, or Space", () => {
    const onSelectNode = vi.fn();
    const tree = expand(
      <OrbitConstellationView
        nodes={SAMPLE_NODES}
        routes={SAMPLE_ROUTES}
        labelMode="compact"
        selectedNodeId={null}
        zoom={1}
        panX={0}
        panY={0}
        viewportWidth={640}
        guideOpen={false}
        guideTab="controls"
        recentEvents={SAMPLE_EVENTS}
        onCycleLabelMode={vi.fn()}
        onZoomIn={vi.fn()}
        onZoomOut={vi.fn()}
        onResetView={vi.fn()}
        onSelectNode={onSelectNode}
        onOpenGuide={vi.fn()}
        onCloseGuide={vi.fn()}
        onGuideTabChange={vi.fn()}
      />,
    );

    const claudeNode = byProp(tree, "data-orbit-node", "prov-claude");
    (claudeNode.props.onClick as () => void)();
    expect(onSelectNode).toHaveBeenCalledWith("prov-claude");

    for (const node of SAMPLE_NODES) {
      expect(byProp(tree, "data-orbit-node", node.id).props.tabIndex).toBe(0);
    }
    const safetyNode = byProp(tree, "data-orbit-node", "safe-gate");
    const onKeyDown = safetyNode.props.onKeyDown as (e: { key: string; preventDefault: () => void }) => void;
    const preventDefault = vi.fn();
    onKeyDown({ key: "Tab", preventDefault });
    expect(preventDefault).not.toHaveBeenCalled();
    onKeyDown({ key: "Enter", preventDefault });
    onKeyDown({ key: " ", preventDefault });
    expect(preventDefault).toHaveBeenCalledTimes(2);
    expect(onSelectNode.mock.calls).toEqual([["prov-claude"], ["safe-gate"], ["safe-gate"]]);

    const inspectedHtml = renderToStaticMarkup(
      <OrbitConstellationPanel
        nodes={SAMPLE_NODES}
        routes={SAMPLE_ROUTES}
        recentEvents={SAMPLE_EVENTS}
        initialSelectedNodeId="prov-claude"
      />,
    );

    expect(inspectedHtml).toContain("Claude Max");
    expect(inspectedHtml).toContain("Provider (Providers (Ring 1))");
    expect(inspectedHtml).toContain("Active / Routing");
    expect(inspectedHtml).toContain("68%");
    expect(inspectedHtml).toContain("Primary inference route");
    expect(inspectedHtml).toContain("14 req/m");
    expect(inspectedHtml).toContain("Dispatched batch to Claude Max");
  });

  it("displays unknown status and null utilization honestly as Unknown — NEVER as 0%", () => {
    expect(formatUtilization(null)).toBe("Unknown");
    expect(formatUtilization(undefined)).toBe("Unknown");
    expect(formatUtilization(Number.NaN)).toBe("Unknown");
    expect(formatUtilization(0)).toBe("0%");
    expect(formatUtilization(42.4)).toBe("42%");

    const html = renderToStaticMarkup(
      <OrbitConstellationPanel
        nodes={SAMPLE_NODES}
        routes={SAMPLE_ROUTES}
        initialLabelMode="full"
        initialSelectedNodeId="safe-gate"
      />,
    );

    expect(html).toContain("Quota Safety Gate");
    expect(html).toContain('data-testid="inspector-node-utilization">Unknown</dd>');
    expect(html).toContain('aria-label="Quota Safety Gate, Safety, status Unknown, utilization Unknown"');
    expect(html).not.toMatch(/(?:^|[>\s·])0%(?:[<"\s]|$)/);
  });
});

describe("? Guide modal (Orbit Controls <-> Fleet Nodes Legend)", () => {
  it("opens from the ? Guide toolbar button and switches between Orbit Controls and Fleet Nodes Legend tabs", () => {
    const onOpenGuide = vi.fn();
    const onCloseGuide = vi.fn();
    let activeTab: OrbitGuideTab = "controls";
    const onGuideTabChange = vi.fn((tab: OrbitGuideTab) => {
      activeTab = tab;
    });

    const panelTree = expand(
      <OrbitConstellationView
        nodes={SAMPLE_NODES}
        routes={SAMPLE_ROUTES}
        labelMode="compact"
        selectedNodeId={null}
        zoom={1}
        panX={0}
        panY={0}
        viewportWidth={640}
        guideOpen={false}
        guideTab="controls"
        recentEvents={[]}
        onCycleLabelMode={vi.fn()}
        onZoomIn={vi.fn()}
        onZoomOut={vi.fn()}
        onResetView={vi.fn()}
        onSelectNode={vi.fn()}
        onOpenGuide={onOpenGuide}
        onCloseGuide={onCloseGuide}
        onGuideTabChange={onGuideTabChange}
      />,
    );

    const focus = vi.fn();
    const openGuide = byTestId(panelTree, "orbit-guide-btn").props.onClick as
      (e: { currentTarget: { focus: () => void } }) => void;
    openGuide({ currentTarget: { focus } });
    expect(focus).toHaveBeenCalledOnce();
    expect(onOpenGuide).toHaveBeenCalledWith("controls");

    // Controls tab rendered
    const controlsHtml = renderToStaticMarkup(
      <OrbitAndFleetGuideModal open={true} initialTab="controls" onClose={onCloseGuide} />,
    );
    expect(controlsHtml).toContain('role="dialog"');
    expect(controlsHtml).toContain("Orbit Controls");
    expect(controlsHtml).toContain("Fleet Nodes Legend");
    expect(controlsHtml).toContain('data-testid="orbit-panel-controls"');
    for (const item of ORBIT_CONTROLS_GUIDE) {
      expect(controlsHtml).toContain(item.control.replace(/&/g, "&amp;"));
    }

    // Switch tab -> Fleet Nodes Legend
    const modalTree = expand(
      <OrbitAndFleetGuideModalView
        open={true}
        activeTab={activeTab}
        onTabChange={onGuideTabChange}
        onClose={onCloseGuide}
      />,
    );
    (byTestId(modalTree, "orbit-tab-legend").props.onClick as () => void)();
    expect(activeTab).toBe("legend");

    // Legend tab rendered with all roles, rings, and live states (including Unknown ≠ 0%)
    const legendHtml = renderToStaticMarkup(
      <OrbitAndFleetGuideModal open={true} initialTab="legend" onClose={onCloseGuide} />,
    );
    expect(legendHtml).toContain('data-testid="orbit-panel-legend"');
    for (const role of FLEET_ROLES_LEGEND) {
      expect(legendHtml).toContain(role.title);
      expect(legendHtml).toContain(role.ring);
    }
    for (const state of FLEET_STATES_LEGEND) {
      expect(legendHtml).toContain(state.label);
    }
    expect(legendHtml).toContain("Unknown ≠ 0%");

    // Close modal via Close button
    (byTestId(modalTree, "orbit-guide-close").props.onClick as () => void)();
    expect(onCloseGuide).toHaveBeenCalledTimes(1);

    // Escape dispatches the native dialog's cancel event.
    const cancel = byTestId(modalTree, "orbit-guide-backdrop").props.onCancel as
      (e: { preventDefault: () => void }) => void;
    const preventDefault = vi.fn();
    cancel({ preventDefault });
    expect(preventDefault).toHaveBeenCalledOnce();
    expect(onCloseGuide).toHaveBeenCalledTimes(2);
  });
});

describe("Live SSE event application", () => {
  it("applies node_status and route_state events immutably while keeping unknown utilization honest", () => {
    const step1 = applyOrbitEvent(SAMPLE_NODES, SAMPLE_ROUTES, {
      type: "node_status",
      nodeId: "safe-gate",
      status: "active",
      utilizationPct: null,
      timestamp: "just now",
    });
    const updatedGate = step1.nodes.find((n) => n.id === "safe-gate")!;
    expect(updatedGate.status).toBe("active");
    expect(updatedGate.utilizationPct).toBeNull();
    expect(formatUtilization(updatedGate.utilizationPct)).toBe("Unknown");

    const step2 = applyOrbitEvent(step1.nodes, step1.routes, {
      type: "route_state",
      routeId: "r-win-t3",
      routeState: "active",
      timestamp: "14:56:00",
    });
    const updatedRoute = step2.routes.find((r) => r.id === "r-win-t3")!;
    expect(updatedRoute.state).toBe("active");
    expect(updatedRoute.updatedAt).toBe("14:56:00");
  });
});
