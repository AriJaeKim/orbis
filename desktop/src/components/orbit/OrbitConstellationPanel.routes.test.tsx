// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { OrbitConstellationPanel, filterOrbitRoutes } from "./OrbitConstellationPanel";
import { resolveOrbitRouteInspection, type OrbitNode, type OrbitRoute, type OrbitSseEvent } from "./types";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function build200RouteFixture(): {
  nodes: OrbitNode[];
  routes: OrbitRoute[];
  blockedIds: string[];
} {
  const nodes: OrbitNode[] = Array.from({ length: 20 }, (_, i) => ({
    id: `node-${i}`,
    label: `Fleet Node ${i}`,
    role: i === 0 ? "hub" : i < 5 ? "provider" : "machine",
    status: "active",
    utilizationPct: (i * 7) % 100,
    lastSeen: `${i + 1}s ago`,
  }));

  const routes: OrbitRoute[] = [];
  const blockedIds: string[] = [];

  for (let i = 0; i < 200; i++) {
    // Intentionally create parallel routes between the same (from, to) pairs.
    const fromIdx = i % 5;
    const toIdx = 5 + (i % 10);
    const isBlocked = i < 15;
    const state = isBlocked ? "blocked" : i % 2 === 0 ? "active" : "idle";
    const id = `route-${String(i).padStart(3, "0")}`;
    if (isBlocked) blockedIds.push(id);

    routes.push({
      id,
      from: nodes[fromIdx].id,
      to: nodes[toIdx].id,
      state,
      label: `Channel ${i}`,
      updatedAt: isBlocked && i === 14 ? null : `${i + 1}s ago`,
    });
  }

  return { nodes, routes, blockedIds };
}

describe("OrbitConstellationPanel Routes timetable", () => {
  it("filters a 200-route fixture with parallel routes and returns all 15 blocked routes exactly once", () => {
    const { nodes, routes, blockedIds } = build200RouteFixture();

    expect(filterOrbitRoutes(routes, "all")).toHaveLength(200);
    const blockedUnit = filterOrbitRoutes(routes, "blocked");
    expect(blockedUnit).toHaveLength(15);
    expect(blockedUnit.map((r) => r.id)).toEqual(blockedIds);

    render(<OrbitConstellationPanel nodes={nodes} routes={routes} />);

    fireEvent.click(screen.getByTestId("orbit-mode-routes"));
    const table = screen.getByTestId("orbit-routes-table");
    const allRows = within(table).getAllByRole("row").slice(1); // skip header
    expect(allRows).toHaveLength(200);
    expect(screen.getByTestId("orbit-routes-count").textContent).toBe("Showing 200 of 200 routes");

    // Verify source, destination, state, and last observation (Unknown when null) are rendered.
    const lastBlockedRow = allRows.find((row) => row.getAttribute("data-route-id") === "route-014");
    expect(lastBlockedRow).toBeDefined();
    expect(lastBlockedRow?.textContent).toContain("Fleet Node 4");
    expect(lastBlockedRow?.textContent).toContain("Fleet Node 9");
    expect(lastBlockedRow?.textContent).toContain("Blocked");
    expect(lastBlockedRow?.textContent).toContain("Unknown");

    // Toggle Blocked filter
    fireEvent.click(screen.getByTestId("orbit-routes-filter-blocked"));
    expect(screen.getByTestId("orbit-routes-count").textContent).toBe("Showing 15 of 200 routes");

    const blockedRows = within(screen.getByTestId("orbit-routes-table")).getAllByRole("row").slice(1);
    expect(blockedRows).toHaveLength(15);

    const renderedIds = blockedRows.map((row) => row.getAttribute("data-route-id"));
    expect(new Set(renderedIds).size).toBe(15);
    expect(renderedIds).toEqual(blockedIds);
  });

  it("lets a keyboard-only operator open a blocked route's existing action in <= 3 interactions", () => {
    const { nodes, routes } = build200RouteFixture();
    const onRouteClick = vi.fn();

    render(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={routes}
        onRouteClick={onRouteClick}
      />,
    );

    let interactions = 0;

    // 1. Activate Routes view button
    const routesBtn = screen.getByTestId("orbit-mode-routes");
    expect(routesBtn.tagName).toBe("BUTTON");
    routesBtn.focus();
    expect(document.activeElement).toBe(routesBtn);
    fireEvent.click(routesBtn);
    interactions += 1;

    // 2. Activate Blocked filter toggle
    const blockedToggle = screen.getByTestId("orbit-routes-filter-blocked");
    expect(blockedToggle.tagName).toBe("BUTTON");
    blockedToggle.focus();
    expect(document.activeElement).toBe(blockedToggle);
    fireEvent.click(blockedToggle);
    interactions += 1;

    // 3. Activate the blocked route's existing action from the same row
    const actionBtn = screen.getByTestId("orbit-route-action-route-000");
    expect(actionBtn.tagName).toBe("BUTTON");
    actionBtn.focus();
    expect(document.activeElement).toBe(actionBtn);
    fireEvent.click(actionBtn);
    interactions += 1;

    expect(interactions).toBeLessThanOrEqual(3);
    expect(onRouteClick).toHaveBeenCalledTimes(1);
    expect(onRouteClick).toHaveBeenCalledWith(expect.objectContaining({ id: "route-000", state: "blocked" }));
  });

  it("keeps row focus stable across telemetry snapshot updates with zero additional host requests", () => {
    const { nodes, routes } = build200RouteFixture();
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    let sseListener: ((event: OrbitSseEvent) => void) | undefined;
    const subscribeEvents = vi.fn((listener: (event: OrbitSseEvent) => void) => {
      sseListener = listener;
      return () => {
        sseListener = undefined;
      };
    });
    const onRouteClick = vi.fn();

    const { rerender } = render(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={routes}
        subscribeEvents={subscribeEvents}
        onRouteClick={onRouteClick}
      />,
    );

    // Switch to Routes and filter to Blocked; should trigger zero host requests.
    fireEvent.click(screen.getByTestId("orbit-mode-routes"));
    fireEvent.click(screen.getByTestId("orbit-routes-filter-blocked"));

    const targetActionBtn = screen.getByTestId("orbit-route-action-route-003");
    targetActionBtn.focus();
    expect(document.activeElement).toBe(targetActionBtn);

    // Live SSE telemetry update modifies another route and the focused route's observation timestamp.
    act(() => {
      sseListener?.({
        type: "route_state",
        routeId: "route-003",
        routeState: "blocked",
        timestamp: "just now",
      });
      sseListener?.({
        type: "route_pulse",
        routeId: "route-020",
        timestamp: "just now",
      });
    });

    expect(document.activeElement).toBe(targetActionBtn);
    expect(
      screen.getByTestId("orbit-routes-table").querySelector('tr[data-route-id="route-003"]')?.textContent,
    ).toContain("just now");

    // Full snapshot prop refresh (new array reference) also preserves focus on the keyed row.
    const refreshedRoutes = routes.map((r) =>
      r.id === "route-003" ? { ...r, updatedAt: "0s ago" } : r,
    );
    rerender(
      <OrbitConstellationPanel
        nodes={[...nodes]}
        routes={refreshedRoutes}
        subscribeEvents={subscribeEvents}
        onRouteClick={onRouteClick}
      />,
    );

    expect(document.activeElement).toBe(targetActionBtn);
    expect(
      screen.getByTestId("orbit-routes-table").querySelector('tr[data-route-id="route-003"]')?.textContent,
    ).toContain("0s ago");

    expect(fetchSpy).not.toHaveBeenCalled();
    expect(subscribeEvents).toHaveBeenCalledTimes(1);
  });
});

function build50RouteFixture(): {
  nodes: OrbitNode[];
  routes: OrbitRoute[];
  blockedIds: string[];
  events: OrbitSseEvent[];
} {
  const nodes: OrbitNode[] = Array.from({ length: 10 }, (_, i) => ({
    id: `n-${i}`,
    label: `Orbit Node ${i}`,
    role: i === 0 ? "hub" : i < 4 ? "provider" : "machine",
    status: "active",
    utilizationPct: 25 + i * 5,
    lastSeen: `${i + 1}s ago`,
  }));

  const routes: OrbitRoute[] = [];
  const blockedIds: string[] = [];
  for (let i = 0; i < 50; i++) {
    const id = `route-${String(i).padStart(3, "0")}`;
    const isBlocked = i % 6 === 1; // 8 blocked routes: 001, 007, 013, 019, 025, 031, 037, 043
    if (isBlocked) blockedIds.push(id);
    routes.push({
      id,
      from: nodes[i % 4].id,
      to: nodes[4 + (i % 6)].id,
      state: isBlocked ? "blocked" : i % 2 === 0 ? "active" : "idle",
      label: `Lane ${i}`,
      throughput: isBlocked ? null : `${i + 2} req/m`,
      updatedAt: `${i + 5}s ago`,
    });
  }

  const events: OrbitSseEvent[] = [
    {
      id: "ev-other",
      type: "route_state",
      routeId: "route-001",
      routeState: "blocked",
      summary: "Other blocked route notice",
      timestamp: "2026-12-08T01:00:00Z",
    },
    {
      id: "ev-007-old",
      type: "route_state",
      routeId: "route-007",
      routeState: "blocked",
      summary: "Initial stall on route-007",
      timestamp: "2026-12-08T01:01:00Z",
    },
    {
      id: "ev-007-latest",
      type: "route_state",
      routeId: "route-007",
      routeState: "blocked",
      summary: "Queue cap held on route-007",
      timestamp: "2026-12-08T01:02:00Z",
    },
  ];

  return { nodes, routes, blockedIds, events };
}

describe("OrbitConstellationPanel timetable route inspection", () => {
  it("inspects one blocked route on a 50-route fixture via keyboard, preserves state across reorders, handles disappearance, and returns focus on close", () => {
    const { nodes, routes, blockedIds, events } = build50RouteFixture();
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const onRouteClick = vi.fn();
    let sseListener: ((event: OrbitSseEvent) => void) | undefined;
    const subscribeEvents = vi.fn((listener: (event: OrbitSseEvent) => void) => {
      sseListener = listener;
      return () => {
        sseListener = undefined;
      };
    });

    const targetId = "route-025"; // middle of the 8 blocked routes
    const targetRoute = routes.find((r) => r.id === targetId)!;
    const targetEvents: OrbitSseEvent[] = [
      ...events,
      {
        id: "ev-025-1",
        type: "route_state",
        routeId: targetId,
        routeState: "blocked",
        summary: "Rate limit pause on route-025",
        timestamp: "2026-12-08T01:03:00Z",
      },
    ];

    const { rerender } = render(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={routes}
        recentEvents={targetEvents}
        subscribeEvents={subscribeEvents}
        onRouteClick={onRouteClick}
      />,
    );

    // Switch to Routes view and activate Blocked filter.
    fireEvent.click(screen.getByTestId("orbit-mode-routes"));
    const blockedBtn = screen.getByTestId("orbit-routes-filter-blocked");
    fireEvent.click(blockedBtn);
    expect(blockedBtn.getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("orbit-routes-count").textContent).toBe(
      `Showing ${blockedIds.length} of 50 routes`,
    );

    // 1. Keyboard activation of the read-only Inspect disclosure beside Open.
    const inspectBtn = screen.getByTestId(`orbit-route-inspect-${targetId}`);
    expect(inspectBtn.tagName).toBe("BUTTON");
    expect(inspectBtn.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByTestId(`orbit-route-action-${targetId}`).textContent).toBe("Open");

    inspectBtn.focus();
    expect(document.activeElement).toBe(inspectBtn);
    fireEvent.keyDown(inspectBtn, { key: "Enter" });

    // 2. Route detail disclosure opens inline without triggering Open or changing filter/view.
    expect(onRouteClick).not.toHaveBeenCalled();
    expect(inspectBtn.getAttribute("aria-expanded")).toBe("true");
    expect(inspectBtn.getAttribute("aria-controls")).toBe("orbit-route-inspector");

    const inspector = screen.getByTestId("orbit-route-inspector");
    expect(inspector.getAttribute("data-inspected-route-id")).toBe(targetId);
    expect(screen.getByTestId("orbit-route-inspector-endpoints").textContent).toBe(
      `Orbit Node ${Number(targetRoute.from.slice(2))} → Orbit Node ${Number(targetRoute.to.slice(2))}`,
    );
    expect(screen.getByTestId("orbit-route-inspector-state").textContent).toContain("Blocked");
    expect(screen.getByTestId("orbit-route-inspector-observation").textContent).toBe(
      targetRoute.updatedAt,
    );
    expect(screen.getByTestId("orbit-route-inspector-event").textContent).toContain(
      "Rate limit pause on route-025",
    );
    expect(screen.getByTestId("orbit-routes-filter-blocked").getAttribute("aria-pressed")).toBe("true");

    // 3. Reorder preservation: move route-025 to the front and push a live SSE event + updated snapshot.
    const reorderedRoutes = [
      { ...targetRoute, updatedAt: "just now" },
      ...routes.filter((r) => r.id !== targetId),
    ];

    rerender(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={reorderedRoutes}
        recentEvents={targetEvents}
        subscribeEvents={subscribeEvents}
        onRouteClick={onRouteClick}
      />,
    );

    act(() => {
      sseListener?.({
        id: "ev-025-2",
        type: "route_state",
        routeId: targetId,
        routeState: "blocked",
        summary: "Backoff 45s active on route-025",
        timestamp: "2026-12-08T01:04:00Z",
      });
    });

    // Pinned routeId, updated detail, blocked filter, and row trigger focus all stay intact.
    const reorderedTableRows = within(screen.getByTestId("orbit-routes-table"))
      .getAllByRole("row")
      .slice(1);
    expect(reorderedTableRows[0].getAttribute("data-route-id")).toBe(targetId);
    expect(screen.getByTestId("orbit-route-inspector").getAttribute("data-inspected-route-id")).toBe(
      targetId,
    );
    expect(screen.getByTestId("orbit-route-inspector-observation").textContent).toBe("2026-12-08T01:04:00Z");
    expect(screen.getByTestId("orbit-route-inspector-event").textContent).toContain(
      "Backoff 45s active on route-025",
    );
    expect(screen.getByTestId("orbit-routes-filter-blocked").getAttribute("aria-pressed")).toBe("true");
    expect(document.activeElement).toBe(screen.getByTestId(`orbit-route-inspect-${targetId}`));

    // 4. Close returns focus cleanly to the same (reordered) row trigger with zero navigation/filter changes.
    const closeBtn = screen.getByTestId("orbit-route-inspector-close");
    closeBtn.focus();
    expect(document.activeElement).toBe(closeBtn);
    fireEvent.keyDown(closeBtn, { key: "Enter" });

    expect(screen.queryByTestId("orbit-route-inspector")).toBeNull();
    const returnedTrigger = screen.getByTestId(`orbit-route-inspect-${targetId}`);
    expect(returnedTrigger.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(returnedTrigger);
    expect(screen.getByTestId("orbit-routes-filter-blocked").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("orbit-routes-timetable")).toBeTruthy();
    expect(onRouteClick).not.toHaveBeenCalled();

    // 5. Re-open and test disappeared route -> explicit unavailable state (never crash or switch route).
    fireEvent.keyDown(returnedTrigger, { key: "Enter" });
    expect(screen.getByTestId("orbit-route-inspector").getAttribute("data-inspected-route-id")).toBe(
      targetId,
    );

    const routesWithoutTarget = reorderedRoutes.filter((r) => r.id !== targetId);
    rerender(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={routesWithoutTarget}
        recentEvents={targetEvents}
        subscribeEvents={subscribeEvents}
        onRouteClick={onRouteClick}
      />,
    );

    const unavailable = screen.getByTestId("orbit-route-inspector-unavailable");
    expect(unavailable.textContent).toContain(targetId);
    expect(screen.getByTestId("orbit-route-inspector").getAttribute("data-inspected-route-id")).toBe(
      targetId,
    );
    expect(screen.getByTestId("orbit-routes-count").textContent).toBe(
      `Showing ${blockedIds.length - 1} of 49 routes`,
    );
    expect(screen.getByTestId("orbit-routes-filter-blocked").getAttribute("aria-pressed")).toBe("true");
    // Focus stays inside the disclosure Close control rather than dropping to document.body.
    expect(document.activeElement).toBe(screen.getByTestId("orbit-route-inspector-close"));

    // 6. If the route reappears in a later snapshot and the operator closes via Escape, focus returns to that row.
    rerender(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={reorderedRoutes}
        recentEvents={targetEvents}
        subscribeEvents={subscribeEvents}
        onRouteClick={onRouteClick}
      />,
    );
    expect(screen.queryByTestId("orbit-route-inspector-unavailable")).toBeNull();
    expect(screen.getByTestId("orbit-route-inspector-endpoints").textContent).toContain("Orbit Node");

    fireEvent.keyDown(screen.getByTestId("orbit-routes-timetable"), { key: "Escape" });
    expect(screen.queryByTestId("orbit-route-inspector")).toBeNull();
    expect(document.activeElement).toBe(screen.getByTestId(`orbit-route-inspect-${targetId}`));
    expect(screen.getByTestId("orbit-routes-filter-blocked").getAttribute("aria-pressed")).toBe("true");
    expect(onRouteClick).not.toHaveBeenCalled();
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("closes cleanly when the inspected route remains absent without crashing or changing filters", () => {
    const { nodes, routes } = build50RouteFixture();
    const targetId = "route-007";
    const { rerender } = render(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={routes}
        initialViewMode="routes"
        initialRouteFilter="blocked"
        initialInspectedRouteId={targetId}
      />,
    );

    expect(screen.getByTestId("orbit-route-inspector-endpoints")).toBeTruthy();

    rerender(
      <OrbitConstellationPanel
        nodes={nodes}
        routes={routes.filter((r) => r.id !== targetId)}
        initialViewMode="routes"
        initialRouteFilter="blocked"
      />,
    );

    expect(screen.getByTestId("orbit-route-inspector-unavailable").textContent).toContain(targetId);
    fireEvent.click(screen.getByTestId("orbit-route-inspector-close"));
    expect(screen.queryByTestId("orbit-route-inspector")).toBeNull();
    expect(screen.getByTestId("orbit-routes-filter-blocked").getAttribute("aria-pressed")).toBe("true");
    expect(document.activeElement).toBe(screen.getByTestId("orbit-routes-timetable"));
  });

  it("resolveOrbitRouteInspection picks the latest matching event summary and keeps unknown timestamps honest", () => {
    const { nodes, routes, events } = build50RouteFixture();
    const nodeMap = new Map(nodes.map((n) => [n.id, n]));

    const resolved = resolveOrbitRouteInspection("route-007", routes, nodeMap, events);
    expect(resolved.available).toBe(true);
    expect(resolved.latestEventSummary).toBe("Queue cap held on route-007");

    const noSummaryRoute = resolveOrbitRouteInspection(
      "route-002",
      [{ id: "route-002", from: "n-0", to: "n-5", state: "active", updatedAt: null }],
      nodeMap,
      events,
    );
    expect(noSummaryRoute.available).toBe(true);
    expect(noSummaryRoute.observationTime).toBe("Unknown");
    expect(noSummaryRoute.latestEventSummary).toBeNull();

    const missing = resolveOrbitRouteInspection("route-missing", routes, nodeMap, events);
    expect(missing.available).toBe(false);
    expect(missing.route).toBeNull();
  });
});
