import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  AgentWorkSwimlanes,
  AgentWorkSwimlanesView,
  DEFAULT_RESET_MARKERS,
  MAX_SWIMLANE_ZOOM,
  MIN_SWIMLANE_ZOOM,
  SWIMLANE_ZOOM_PRESETS,
  createSwimlaneViewportController,
  type SwimlanePointerEventLike,
  type SwimlaneWheelEventLike,
} from "../AgentWorkSwimlanes";
import type { SwimlaneLane } from "../types";

const SAMPLE_LANES: SwimlaneLane[] = [
  {
    id: "claude",
    name: "Claude",
    subtitle: "62% 5h",
    ledTone: "ok",
    tasks: [
      { id: "c-1", label: "Auth Gate", status: "done", startPct: 2, widthPct: 24 },
      {
        id: "c-2",
        label: "API Route Refactor",
        status: "active",
        startPct: 28,
        widthPct: 22,
        progressPct: 68,
      },
      { id: "c-3", label: "Release Notes", status: "queued", startPct: 72, widthPct: 21 },
    ],
  },
  {
    id: "core-gate",
    name: "CORE Gate",
    subtitle: "Verify Harness · 0 err",
    ledTone: "accent",
    tasks: [
      { id: "g-1", label: "Build PASS", status: "done", startPct: 10, widthPct: 18 },
      { id: "g-2", label: "PR Regression", status: "active", startPct: 30, widthPct: 19 },
    ],
  },
];

function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") {
    return expand((el.type as (props: unknown) => ReactNode)(el.props));
  }
  return [el, ...expand(el.props.children as ReactNode)];
}

describe("AgentWorkSwimlanes", () => {
  it("renders completed, active, and queued bars alongside NOW playhead and 5h/7d quota reset markers", () => {
    const html = renderToStaticMarkup(
      <AgentWorkSwimlanes
        lanes={SAMPLE_LANES}
        nowPct={33.3}
        resetMarkers={DEFAULT_RESET_MARKERS}
      />,
    );

    expect(html).toContain("Agent-First Work Swimlanes");
    expect(html).toContain('data-swimlane-id="claude"');
    expect(html).toContain('data-swimlane-id="core-gate"');
    expect(html).toContain("swimlane-bar is-done");
    expect(html).toContain("swimlane-bar is-active");
    expect(html).toContain("swimlane-bar is-queued");
    expect(html).toContain("API Route Refactor · 68%");
    expect(html).toContain('data-testid="swimlane-now-line"');
    expect(html).toContain("left:33.3%");
    expect(html).toContain('data-reset-marker="reset-5h"');
    expect(html).toContain("5h Reset");
    expect(html).toContain('data-reset-marker="reset-7d"');
    expect(html).toContain("7d Reset");
  });

  it("packs only visible bars and clips partially visible bars at the viewport edges", () => {
    const lane: SwimlaneLane = {
      id: "worker", name: "Worker", subtitle: "Agent",
      tasks: [
        { id: "outside-left", label: "Outside left", status: "done", startPct: -5, widthPct: 5 },
        { id: "outside-right", label: "Outside right", status: "queued", startPct: 100, widthPct: 20 },
        { id: "panned-out-1", label: "Panned out 1", status: "done", startPct: 10, widthPct: 10 },
        { id: "panned-out-2", label: "Panned out 2", status: "done", startPct: 15, widthPct: 10 },
        { id: "zero-width", label: "Zero width", status: "active", startPct: 40, widthPct: 0 },
        { id: "visible", label: "Visible", status: "active", startPct: 20, widthPct: 15 },
      ],
    };
    const html = renderToStaticMarkup(
      <AgentWorkSwimlanesView
        lanes={[lane]} minimized={false} onToggleMinimize={() => {}} zoom={2} panPct={-50}
      />,
    );

    expect(html.match(/data-swimlane-task=/g)).toHaveLength(1);
    expect(html).toContain('class="swimlane-track" style="height:36px"');
    expect(html).toContain('data-swimlane-task="visible" style="left:25%;width:10%;top:4px;');
  });

  it("renders an empty state when no lanes are provided", () => {
    const html = renderToStaticMarkup(<AgentWorkSwimlanes lanes={[]} />);
    expect(html).toContain('data-testid="swimlane-empty"');
    expect(html).toContain("No active agent or runner swimlanes reported yet.");
  });

  it("supports clicking a swimlane task when onSelectTask is provided and supports minimized toggle", () => {
    const onSelectTask = vi.fn();
    const onToggleMinimize = vi.fn();

    const tree = expand(
      <AgentWorkSwimlanesView
        lanes={SAMPLE_LANES}
        minimized={false}
        onToggleMinimize={onToggleMinimize}
        onSelectTask={onSelectTask}
      />,
    );

    const activeBtn = tree.find(
      (el) => (el.props as Record<string, unknown>)["data-swimlane-task"] === "c-2",
    );
    expect(activeBtn).toBeDefined();
    (activeBtn!.props.onClick as () => void)();
    expect(onSelectTask).toHaveBeenCalledWith("claude", SAMPLE_LANES[0].tasks[1]);

    const minBtn = tree.find(
      (el) => (el.props as Record<string, unknown>)["data-min-target"] === "timeline-swimlanes",
    );
    expect(minBtn).toBeDefined();
    (minBtn!.props.onClick as () => void)();
    expect(onToggleMinimize).toHaveBeenCalledTimes(1);

    const collapsedHtml = renderToStaticMarkup(
      <AgentWorkSwimlanes lanes={SAMPLE_LANES} minimized={true} />,
    );
    expect(collapsedHtml).toContain('aria-expanded="false"');
    expect(collapsedHtml).toContain("is-minimized");
    expect(collapsedHtml).not.toContain('data-swimlane-id="claude"');
  });

  it("handles +, -, and Now/Reset toolbar controls with live zoom readout and clamping", () => {
    const controller = createSwimlaneViewportController({
      getNowPct: () => 33.3,
    });

    const renderView = () => {
      const state = controller.getState();
      return expand(
        <AgentWorkSwimlanesView
          lanes={SAMPLE_LANES}
          nowPct={33.3}
          minimized={false}
          onToggleMinimize={() => {}}
          zoom={state.zoom}
          panPct={state.panPct}
          isDragging={controller.isDragging()}
          onSelectPreset={(id) => controller.selectPreset(id)}
          onZoomIn={() => controller.zoomIn()}
          onZoomOut={() => controller.zoomOut()}
          onResetZoom={() => controller.reset()}
        />,
      );
    };

    const byProp = (tree: ReactElement[], prop: string, val: string) =>
      tree.find((el) => (el.props as Record<string, unknown>)[prop] === val);

    // Initial state: 100%
    let tree = renderView();
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("100%");

    // Step in (+): 100% -> 125% -> 150%
    (byProp(tree, "data-swimlane-zoom-in", "true")!.props.onClick as () => void)();
    tree = renderView();
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("125%");

    (byProp(tree, "data-swimlane-zoom-in", "true")!.props.onClick as () => void)();
    tree = renderView();
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("150%");

    // Step out (-): 150% -> 125% -> 100% -> 75% -> 50% (clamped & disabled)
    for (let i = 0; i < 6; i += 1) {
      (byProp(tree, "data-swimlane-zoom-out", "true")!.props.onClick as () => void)();
      tree = renderView();
    }
    expect(controller.getState().zoom).toBe(MIN_SWIMLANE_ZOOM);
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("50%");
    expect(byProp(tree, "data-swimlane-zoom-out", "true")?.props.disabled).toBe(true);

    // Now / Reset snaps back to 100% with panPct = 0
    (byProp(tree, "data-swimlane-zoom-reset", "true")!.props.onClick as () => void)();
    tree = renderView();
    expect(controller.getState()).toEqual({ zoom: 1, panPct: 0 });
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("100%");
  });

  it("applies zoom presets (1h, 6h, 8h, 12h) and aligns axis, guides, and lane tracks identically", () => {
    const controller = createSwimlaneViewportController({
      getNowPct: () => 33.3,
    });

    const renderView = () => {
      const state = controller.getState();
      return expand(
        <AgentWorkSwimlanesView
          lanes={SAMPLE_LANES}
          nowPct={33.3}
          minimized={false}
          onToggleMinimize={() => {}}
          zoom={state.zoom}
          panPct={state.panPct}
          onSelectPreset={(id) => controller.selectPreset(id)}
          onResetZoom={() => controller.reset()}
        />,
      );
    };

    const byProp = (tree: ReactElement[], prop: string, val: string) =>
      tree.find((el) => (el.props as Record<string, unknown>)[prop] === val);

    // Click 1h preset -> 600% zoom centered around NOW (33.3% -> panPct = 50 - 33.3 * 6 = -149.8%)
    let tree = renderView();
    (byProp(tree, "data-swimlane-preset", "1h")!.props.onClick as () => void)();
    tree = renderView();
    expect(controller.getState().zoom).toBe(MAX_SWIMLANE_ZOOM);
    expect(controller.getState().panPct).toBeCloseTo(-149.8, 1);
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("600%");
    expect(byProp(tree, "data-swimlane-preset", "1h")?.props["aria-pressed"]).toBe(true);
    expect(byProp(tree, "data-swimlane-zoom-in", "true")?.props.disabled).toBe(true);

    // Verify axis, overlay guides, and every lane track canvas share identical width & left
    const canvases = tree.filter((el) => {
      const cls = String((el.props as Record<string, unknown>).className ?? "");
      return (
        cls.includes("swimlane-axis-canvas") ||
        cls.includes("swimlane-guides-canvas") ||
        cls.includes("swimlane-track-canvas")
      );
    });
    expect(canvases.length).toBe(2 + SAMPLE_LANES.length);
    for (const canvas of canvases) {
      expect(canvas.props.style).toEqual({
        width: "600%",
        left: `${controller.getState().panPct}%`,
      });
    }

    // Click 8h preset -> 75% zoom, centered (panPct = 12.5%)
    (byProp(tree, "data-swimlane-preset", "8h")!.props.onClick as () => void)();
    tree = renderView();
    expect(controller.getState()).toEqual({ zoom: 0.75, panPct: 12.5 });
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("75%");
    expect(byProp(tree, "data-swimlane-preset", "8h")?.props["aria-pressed"]).toBe(true);
  });

  it("labels each zoom preset with the span its zoom actually shows", () => {
    const TRACK_HOURS = 6;
    for (const preset of SWIMLANE_ZOOM_PRESETS) {
      expect(preset.label).toBe(`${TRACK_HOURS / preset.zoom}h`);
      expect(preset.title.startsWith(`${preset.label.slice(0, -1)}-hour`)).toBe(true);
    }
  });

  it("scales around the midpoint on 2-pointer pinch-zoom and pans with 1-pointer drag when zoomed in", () => {
    const trackRect = { left: 100, width: 400 };
    const controller = createSwimlaneViewportController({
      getNowPct: () => 33.3,
      getTrackRect: () => trackRect,
    });

    const renderViewport = () => {
      const state = controller.getState();
      const tree = expand(
        <AgentWorkSwimlanesView
          lanes={SAMPLE_LANES}
          minimized={false}
          onToggleMinimize={() => {}}
          zoom={state.zoom}
          panPct={state.panPct}
          isDragging={controller.isDragging()}
          onViewportPointerDown={(e) => controller.handlePointerDown(e)}
          onViewportPointerMove={(e) => controller.handlePointerMove(e)}
          onViewportPointerUp={(e) => controller.handlePointerUp(e)}
          onViewportPointerCancel={(e) => controller.handlePointerUp(e)}
        />,
      );
      return tree.find(
        (el) => (el.props as Record<string, unknown>)["data-testid"] === "swimlane-viewport",
      )!;
    };

    const vp = renderViewport();
    const onDown = vp.props.onPointerDown as (e: SwimlanePointerEventLike) => void;
    const onMove = vp.props.onPointerMove as (e: SwimlanePointerEventLike) => void;
    const onUp = vp.props.onPointerUp as (e: SwimlanePointerEventLike) => void;

    // 2-pointer pinch centered at x=300 (50% of [100..500]): distance doubles from 100px -> 200px => 2.0x zoom
    onDown({ pointerId: 1, clientX: 250, clientY: 20, pointerType: "touch" });
    onDown({ pointerId: 2, clientX: 350, clientY: 20, pointerType: "touch" });
    onMove({ pointerId: 1, clientX: 200, clientY: 20, pointerType: "touch" });
    onMove({ pointerId: 2, clientX: 400, clientY: 20, pointerType: "touch" });

    expect(controller.getState().zoom).toBeCloseTo(2.0, 2);
    // Midpoint at 50% anchored: panPct = 50 - 50 * 2 = -50%
    expect(controller.getState().panPct).toBeCloseTo(-50, 1);

    // Pinching even wider clamps cleanly at MAX_SWIMLANE_ZOOM (6.0x)
    onMove({ pointerId: 1, clientX: -200, clientY: 20, pointerType: "touch" });
    onMove({ pointerId: 2, clientX: 800, clientY: 20, pointerType: "touch" });
    expect(controller.getState().zoom).toBe(MAX_SWIMLANE_ZOOM);

    onUp({ pointerId: 1, clientX: -200, clientY: 20, pointerType: "touch" });
    onUp({ pointerId: 2, clientX: 800, clientY: 20, pointerType: "touch" });

    // 1-pointer horizontal drag-pan when zoomed in (> 1x)
    const panBefore = controller.getState().panPct;
    onDown({ pointerId: 3, clientX: 250, clientY: 20, pointerType: "mouse", button: 0 });
    onMove({ pointerId: 3, clientX: 330, clientY: 20, pointerType: "mouse", buttons: 1 });
    expect(controller.isDragging()).toBe(true);
    expect(controller.getState().panPct).toBeCloseTo(panBefore + 20, 1);
    onUp({ pointerId: 3, clientX: 330, clientY: 20, pointerType: "mouse" });
    expect(controller.isDragging()).toBe(false);
    expect(controller.consumeSuppressClick()).toBe(true);
  });

  it.each(["mouse release outside", "lost pointer capture", "pointer cancel"])(
    "ends a mouse pan on %s and ignores movement until a new press",
    (endEvent) => {
      const controller = createSwimlaneViewportController({
        initialState: { zoom: 2, panPct: -50 },
        getTrackRect: () => ({ left: 0, width: 400 }),
      });
      const capture = vi.fn();
      const currentTarget = { setPointerCapture: capture };
      const pointer = { pointerId: 1, pointerType: "mouse", button: 0, buttons: 1, clientY: 20, currentTarget };
      const viewport = expand(
        <AgentWorkSwimlanesView
          lanes={SAMPLE_LANES}
          minimized={false}
          onToggleMinimize={() => {}}
          zoom={2}
          onViewportPointerDown={controller.handlePointerDown}
          onViewportPointerMove={controller.handlePointerMove}
          onViewportPointerUp={controller.handlePointerUp}
          onViewportPointerCancel={controller.handlePointerUp}
        />,
      ).find((el) => el.props["data-testid"] === "swimlane-viewport")!;
      const down = viewport.props.onPointerDown as (e: SwimlanePointerEventLike) => void;
      const move = viewport.props.onPointerMove as (e: SwimlanePointerEventLike) => void;

      down({ ...pointer, clientX: 100 });
      move({ ...pointer, clientX: 103 });
      expect(capture).not.toHaveBeenCalled();
      expect(controller.consumeSuppressClick()).toBe(false);

      move({ ...pointer, clientX: 104 });
      move({ ...pointer, clientX: 120 });
      expect(capture).toHaveBeenCalledExactlyOnceWith(1);
      expect(controller.isDragging()).toBe(true);
      expect(controller.getState().panPct).toBe(-45);

      if (endEvent === "mouse release outside") {
        move({ ...pointer, clientX: 150, buttons: 0 });
      } else if (endEvent === "lost pointer capture") {
        const lostCapture = viewport.props.onLostPointerCapture as (
          e: SwimlanePointerEventLike & { target: object },
        ) => void;
        lostCapture({ ...pointer, clientX: 120, target: {} });
        expect(controller.isDragging()).toBe(true);
        lostCapture({ ...pointer, clientX: 120, target: currentTarget });
      } else {
        const cancel = viewport.props.onPointerCancel as (e: SwimlanePointerEventLike) => void;
        cancel({ ...pointer, clientX: 120 });
      }

      expect(controller.isDragging()).toBe(false);
      move({ ...pointer, clientX: 140 });
      expect(controller.getState().panPct).toBe(-45);
      expect(controller.consumeSuppressClick()).toBe(true);

      down({ ...pointer, clientX: 140 });
      move({ ...pointer, clientX: 160 });
      expect(controller.isDragging()).toBe(true);
      expect(controller.getState().panPct).toBe(-40);
    },
  );

  it("supports Ctrl/Meta+wheel zoom with clamping and ignores unmodified wheel events", () => {
    const trackRect = { left: 0, width: 500 };
    const controller = createSwimlaneViewportController({
      getTrackRect: () => trackRect,
    });

    const tree = expand(
      <AgentWorkSwimlanesView
        lanes={SAMPLE_LANES}
        minimized={false}
        onToggleMinimize={() => {}}
        zoom={controller.getState().zoom}
        panPct={controller.getState().panPct}
        onViewportWheel={(e) => controller.handleWheel(e)}
      />,
    );
    const vp = tree.find(
      (el) => (el.props as Record<string, unknown>)["data-testid"] === "swimlane-viewport",
    )!;
    const onWheel = vp.props.onWheel as (e: SwimlaneWheelEventLike) => void;

    // Plain wheel (no ctrlKey/metaKey) does NOT zoom or call preventDefault
    const plainPrevent = vi.fn();
    onWheel({
      deltaY: -120,
      clientX: 250,
      ctrlKey: false,
      metaKey: false,
      preventDefault: plainPrevent,
    });
    expect(controller.getState().zoom).toBe(1);
    expect(plainPrevent).not.toHaveBeenCalled();

    // Ctrl + wheel up zooms in and prevents default browser zoom
    const ctrlPrevent = vi.fn();
    onWheel({
      deltaY: -200,
      clientX: 250,
      ctrlKey: true,
      metaKey: false,
      preventDefault: ctrlPrevent,
    });
    expect(ctrlPrevent).toHaveBeenCalledTimes(1);
    expect(controller.getState().zoom).toBeGreaterThan(1);

    // Repeated Ctrl + wheel up clamps at MAX_SWIMLANE_ZOOM (6.0x)
    for (let i = 0; i < 15; i += 1) {
      onWheel({ deltaY: -400, clientX: 250, ctrlKey: true, metaKey: false });
    }
    expect(controller.getState().zoom).toBe(MAX_SWIMLANE_ZOOM);

    // Repeated Meta + wheel down clamps at MIN_SWIMLANE_ZOOM (0.5x)
    for (let i = 0; i < 20; i += 1) {
      onWheel({ deltaY: 400, clientX: 250, ctrlKey: false, metaKey: true });
    }
    expect(controller.getState().zoom).toBe(MIN_SWIMLANE_ZOOM);
    expect(controller.getState().panPct).toBe(25);
  });

  it("pauses live follow on manual pan across 20 telemetry refreshes, resumes Live at 3x, and keeps Reset independent", () => {
    let currentNowPct = 33.3;
    const controller = createSwimlaneViewportController({
      initialState: { zoom: 3, panPct: -49.9 },
      getNowPct: () => currentNowPct,
      getTrackRect: () => ({ left: 0, width: 400 }),
    });

    const renderView = () => {
      const state = controller.getState();
      return expand(
        <AgentWorkSwimlanesView
          lanes={SAMPLE_LANES}
          nowPct={currentNowPct}
          minimized={false}
          onToggleMinimize={() => {}}
          zoom={state.zoom}
          panPct={state.panPct}
          isDragging={controller.isDragging()}
          followLive={controller.isFollowingLive()}
          onResumeLive={() => controller.resumeLive()}
          onResetZoom={() => controller.reset()}
          onViewportPointerDown={controller.handlePointerDown}
          onViewportPointerMove={controller.handlePointerMove}
          onViewportPointerUp={controller.handlePointerUp}
        />,
      );
    };

    const byProp = (tree: ReactElement[], prop: string, val: string) =>
      tree.find((el) => (el.props as Record<string, unknown>)[prop] === val);

    // Initially following live at 3x
    let tree = renderView();
    expect(controller.isFollowingLive()).toBe(true);
    expect(byProp(tree, "data-testid", "swimlane-viewport")?.props["data-follow-live"]).toBe("true");
    expect(byProp(tree, "data-swimlane-live", "true")?.props["aria-pressed"]).toBe(true);

    // Manual pan pauses live follow and anchors the historical viewport
    const pointer = { pointerId: 1, pointerType: "mouse", button: 0, buttons: 1, clientY: 20 };
    controller.handlePointerDown({ ...pointer, clientX: 100 });
    controller.handlePointerMove({ ...pointer, clientX: 259.6 });
    controller.handlePointerUp({ ...pointer, clientX: 259.6, buttons: 0 });
    expect(controller.isFollowingLive()).toBe(false);
    const anchored = { ...controller.getState() };
    expect(anchored.zoom).toBe(3);
    expect(anchored.panPct).toBeCloseTo(-10, 1);

    // 20 telemetry refreshes advance NOW without moving the paused historical viewport
    for (let i = 1; i <= 20; i += 1) {
      currentNowPct = 33.3 + i * 0.5;
      controller.syncNow(currentNowPct);
    }
    expect(currentNowPct).toBeCloseTo(43.3, 4);
    expect(controller.getState()).toEqual(anchored);
    expect(controller.isFollowingLive()).toBe(false);

    tree = renderView();
    expect(byProp(tree, "data-testid", "swimlane-viewport")?.props["data-follow-live"]).toBe("false");
    expect(byProp(tree, "data-swimlane-live", "true")?.props["aria-pressed"]).toBe(false);

    // One activation of Live returns NOW to view at 3x and tracks subsequent updates
    (byProp(tree, "data-swimlane-live", "true")!.props.onClick as () => void)();
    expect(controller.isFollowingLive()).toBe(true);
    expect(controller.getState().zoom).toBe(3);
    expect(controller.getState().panPct).toBeCloseTo(50 - 43.3 * 3, 4);

    currentNowPct = 46.0;
    controller.syncNow(currentNowPct);
    expect(controller.getState().zoom).toBe(3);
    expect(controller.getState().panPct).toBeCloseTo(50 - 46.0 * 3, 4);

    tree = renderView();
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("300%");
    expect(byProp(tree, "data-swimlane-live", "true")?.props["aria-pressed"]).toBe(true);

    // Reset independently returns to 1x (100%) and keeps live follow enabled
    (byProp(tree, "data-swimlane-zoom-reset", "true")!.props.onClick as () => void)();
    expect(controller.getState()).toEqual({ zoom: 1, panPct: 0 });
    expect(controller.isFollowingLive()).toBe(true);
    tree = renderView();
    expect(byProp(tree, "data-testid", "swimlane-zoom-readout")?.props.children).toBe("100%");
  });
});
