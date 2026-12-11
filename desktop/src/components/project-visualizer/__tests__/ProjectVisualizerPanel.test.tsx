// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ProjectVisualizerPanel } from "../ProjectVisualizerPanel";
import * as model from "../projectVisualizerModel";
import { hitTestProjectNode, layoutProjectNodes, projectOrbitPoint, sortProjectNodesByDepth, type ProjectOrbitNode } from "../projectVisualizerModel";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("project visualizer model", () => {
  it("projects orbit points with perspective and sorts back to front", () => {
    const point = projectOrbitPoint(100, 0, 0, 0, 0, 100, 100);
    expect(point.x).toBeGreaterThan(100); expect(point.scale).toBeLessThan(1);
    expect(sortProjectNodesByDepth([{ z: 2 }, { z: -1 }, { z: 0 }]).map(node => node.z)).toEqual([2, 0, -1]);
  });
  it("lays out one core and the bounded inner-thread and outer-queue rings", () => {
    const nodes = layoutProjectNodes({ orchestrator: "N", threads: Array.from({ length: 12 }, (_, i) => ({ title: `Thread ${i}`, status: "working" })), queue: [{ title: "Ship", status: "in_progress" }, { title: "Review", status: "needs_review" }] }, { width: 420, height: 268, yaw: .35, pitch: .56 });
    expect(nodes.filter(node => node.kind === "core")).toHaveLength(1);
    expect(nodes.filter(node => node.kind === "thread")).toHaveLength(10);
    expect(nodes.filter(node => node.kind === "queue")).toHaveLength(2);
    const frontNode = nodes[nodes.length - 1];
    expect(hitTestProjectNode(nodes, frontNode.x, frontNode.y)).not.toBeNull();
  });
});

describe("ProjectVisualizerPanel", () => {
  it("renders the Orbis HUD, accessible canvas and counts caption", () => {
    render(<ProjectVisualizerPanel project={{ name: "Fleet Watch", orchestrator: "Neon (N)", threads: [{ title: "CORE", status: "working" }], queue: [{ title: "Visualize" }] }} />);
    expect(screen.getByText("ORBIS · NEON · 1T · 1Q")).toBeTruthy();
    expect(screen.getByRole("img", { name: "Project orbital visualizer" })).toBeTruthy();
    expect(screen.getByText("Neon (N) at core · 1 thread(s) inner ring · 1 queue node(s) outer ring")).toBeTruthy();
  });
  it("is safe with no project selected", () => {
    render(<ProjectVisualizerPanel />);
    expect(screen.getByText("ORBIS · NO PROJECT")).toBeTruthy();
    expect(screen.getByText(/No project selected/)).toBeTruthy();
    expect(screen.getByRole("img", { name: "Project orbital visualizer" })).toBeTruthy();
  });
  it("detects reduced-motion preference", () => {
    vi.stubGlobal("matchMedia", vi.fn().mockReturnValue({ matches: true, addEventListener: vi.fn(), removeEventListener: vi.fn() }));
    render(<ProjectVisualizerPanel project={{ orchestrator: "Neon" }} />);
    expect(screen.getByText("Drag to orbit · Tap node")).toBeTruthy();
  });

  function setupCanvasEnvironment(rect = { left: 0, top: 0, width: 420, height: 268 }) {
    if (!globalThis.PointerEvent) vi.stubGlobal("PointerEvent", MouseEvent);
    const rafQueue: Array<(time: number) => void> = [];
    vi.stubGlobal("requestAnimationFrame", vi.fn((cb: (time: number) => void) => {
      rafQueue.push(cb);
      return rafQueue.length;
    }));
    vi.stubGlobal("cancelAnimationFrame", vi.fn());
    const ctxStub = {
      save: vi.fn(), restore: vi.fn(), scale: vi.fn(), clearRect: vi.fn(),
      beginPath: vi.fn(), moveTo: vi.fn(), lineTo: vi.fn(), quadraticCurveTo: vi.fn(),
      arc: vi.fn(), setLineDash: vi.fn(), stroke: vi.fn(), fill: vi.fn(), fillText: vi.fn(),
      createRadialGradient: vi.fn(() => ({ addColorStop: vi.fn() })),
    };
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(ctxStub as unknown as CanvasRenderingContext2D);
    let currentRect = { ...rect, right: rect.left + rect.width, bottom: rect.top + rect.height, x: rect.left, y: rect.top, toJSON: () => ({}) };
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(() => currentRect as DOMRect);
    return {
      flushFrame(timestamp: number) {
        const cb = rafQueue.shift();
        if (!cb) throw new Error("No animation frame queued");
        act(() => { cb(timestamp); });
      },
      setRect(next: { left: number; top: number; width: number; height: number }) {
        currentRect = { ...next, right: next.left + next.width, bottom: next.top + next.height, x: next.left, y: next.top, toJSON: () => ({}) };
      },
    };
  }

  it("hits 3/3 painted node centers across three deterministic timestamps without recomputing layout", () => {
    const env = setupCanvasEnvironment();
    const layoutSpy = vi.spyOn(model, "layoutProjectNodes");
    const project = {
      name: "Fleet Watch",
      orchestrator: "Neon (N)",
      threads: [{ id: "t1", title: "Alpha Thread", status: "working" }],
      queue: [{ id: "q1", title: "Ship It", status: "in_progress" }],
    };
    render(<ProjectVisualizerPanel project={project} />);
    const canvas = screen.getByRole("img", { name: "Project orbital visualizer" });

    for (const timestamp of [1000, 4200, 8700]) {
      env.flushFrame(timestamp);
      const paintedNodes = layoutSpy.mock.results[layoutSpy.mock.results.length - 1]?.value as ProjectOrbitNode[];
      const target = paintedNodes.find(node => node.id === "th:t1")!;
      expect(target).toBeDefined();
      const layoutCallsBeforeHit = layoutSpy.mock.calls.length;
      fireEvent.pointerMove(canvas, { clientX: target.x, clientY: target.y });
      expect(screen.getByRole("status").textContent).toContain("Alpha Thread");
      expect(layoutSpy.mock.calls.length).toBe(layoutCallsBeforeHit);
    }
  });

  it("selects the front-most node when painted nodes overlap", () => {
    const env = setupCanvasEnvironment();
    const overlappingNodes: ProjectOrbitNode[] = [
      { id: "core", kind: "core", label: "Neon", fullTitle: "Neon (N)", status: "Core", color: "#34d399", active: true, radius: 14.5, x: 210, y: 139, z: 0, scale: 1, hitRadius: 20 },
      { id: "th:back", kind: "thread", label: "Back", fullTitle: "Back Thread", status: "IDLE", color: "#94a3b8", active: false, radius: 6.4, x: 140, y: 120, z: 45, scale: 0.9, hitRadius: 14 },
      { id: "th:front", kind: "thread", label: "Front", fullTitle: "Front Thread", status: "WORKING", color: "#34d399", active: true, radius: 7.8, x: 140, y: 120, z: -25, scale: 1.1, hitRadius: 14 },
    ];
    vi.spyOn(model, "layoutProjectNodes").mockReturnValue(overlappingNodes);
    render(<ProjectVisualizerPanel project={{ orchestrator: "Neon (N)", threads: [{ id: "back", title: "Back Thread" }, { id: "front", title: "Front Thread" }] }} />);
    env.flushFrame(1000);

    const canvas = screen.getByRole("img", { name: "Project orbital visualizer" });
    fireEvent.pointerMove(canvas, { clientX: 140, clientY: 120 });
    expect(screen.getByRole("status").textContent).toContain("Front Thread");
  });

  it("maps pointer coordinates accurately into the cached frame after canvas resize", () => {
    const env = setupCanvasEnvironment({ left: 0, top: 0, width: 420, height: 268 });
    const layoutSpy = vi.spyOn(model, "layoutProjectNodes");
    render(<ProjectVisualizerPanel project={{ orchestrator: "Neon (N)", threads: [{ id: "t1", title: "Resized Target", status: "working" }] }} />);
    env.flushFrame(2500);

    const paintedNodes = layoutSpy.mock.results[layoutSpy.mock.results.length - 1]?.value as ProjectOrbitNode[];
    const target = paintedNodes.find(node => node.id === "th:t1")!;
    env.setRect({ left: 10, top: 20, width: 840, height: 536 });

    const canvas = screen.getByRole("img", { name: "Project orbital visualizer" });
    fireEvent.pointerMove(canvas, {
      clientX: 10 + (target.x / 420) * 840,
      clientY: 20 + (target.y / 268) * 536,
    });
    expect(screen.getByRole("status").textContent).toContain("Resized Target");
  });

  it("clears the cached painted frame when the project changes", () => {
    const env = setupCanvasEnvironment();
    const projectA = { name: "Project A", orchestrator: "Neon A", threads: [{ id: "a1", title: "Node A", status: "working" }] };
    const projectB = { name: "Project B", orchestrator: "Neon B", threads: [{ id: "b1", title: "Node B", status: "working" }] };
    const { rerender } = render(<ProjectVisualizerPanel project={projectA} />);
    env.flushFrame(1000);

    const canvas = screen.getByRole("img", { name: "Project orbital visualizer" });
    fireEvent.pointerMove(canvas, { clientX: 210, clientY: 139 });
    expect(screen.getByRole("status").textContent).toContain("Neon A");

    rerender(<ProjectVisualizerPanel project={projectB} />);
    fireEvent.pointerMove(canvas, { clientX: 210, clientY: 139 });
    expect(screen.queryByRole("status")).toBeNull();
  });
});
