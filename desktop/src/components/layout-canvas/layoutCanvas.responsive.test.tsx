import { describe, expect, it, vi } from "vitest";

import { createMemoryStorage, findOne, hooks, invokeHandler, renderCanvas } from "./layoutCanvas.testHarness";
import { computeResizeFromPointerDelta, getEffectiveGridColumns } from "./layoutCanvasState";

describe("DesktopLayoutCanvas interactive behaviors", () => {
  it("computes effective responsive grid columns and hides resize handles at <= 640px", () => {
    expect(getEffectiveGridColumns(1280)).toBe(12);
    expect(getEffectiveGridColumns(961)).toBe(12);
    expect(getEffectiveGridColumns(960)).toBe(6);
    expect(getEffectiveGridColumns(641)).toBe(6);
    expect(getEffectiveGridColumns(640)).toBe(1);
    expect(getEffectiveGridColumns(390)).toBe(1);

    // At 6-column tablet breakpoint (720px width => 120px per column track):
    // +120px X => +1 col (4 -> 5), clamped to max 6 cols on 6-col grid
    const tabletStep = computeResizeFromPointerDelta({
      moduleId: "quotas",
      startColSpan: 4,
      startRowSpan: 2,
      deltaX: 120,
      deltaY: 0,
      gridWidthPx: 720,
      rowUnitPx: 120,
      axis: "col",
      gridColumns: 6,
    });
    expect(tabletStep).toEqual({ colSpan: 5, rowSpan: 2 });

    const tabletClamped = computeResizeFromPointerDelta({
      moduleId: "quotas",
      startColSpan: 4,
      startRowSpan: 2,
      deltaX: 600,
      deltaY: 0,
      gridWidthPx: 720,
      rowUnitPx: 120,
      axis: "col",
      gridColumns: 6,
    });
    expect(tabletClamped).toEqual({ colSpan: 6, rowSpan: 2 });

    // At 1-column mobile breakpoint, pointer resize is a no-op
    const mobileNoop = computeResizeFromPointerDelta({
      moduleId: "quotas",
      startColSpan: 4,
      startRowSpan: 2,
      deltaX: 300,
      deltaY: 240,
      gridWidthPx: 480,
      rowUnitPx: 120,
      axis: "both",
      gridColumns: 1,
    });
    expect(mobileNoop).toEqual({ colSpan: 4, rowSpan: 2 });

    // Render canvas at 640px viewport => resize handles are hidden even in edit mode
    const origWindow = globalThis.window;
    Object.defineProperty(globalThis, "window", {
      value: {
        innerWidth: 640,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
      },
      configurable: true,
    });
    try {
      const storage = createMemoryStorage();
      const rendered = renderCanvas({ storage, initialEditMode: true });
      expect(rendered.html).not.toContain('data-resize-handle="col"');
      expect(rendered.html).not.toContain('data-resize-handle="both"');
    } finally {
      for (const eff of hooks.effects) eff?.cleanup?.();
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });

  it("enforces effectiveColumns on Wider/arrow keys/quick-size chips at tablet and hides resize controls at mobile", () => {
    const origWindow = globalThis.window;

    // 1. Tablet viewport (800px => effectiveColumns === 6)
    Object.defineProperty(globalThis, "window", {
      value: {
        innerWidth: 800,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
      },
      configurable: true,
    });
    try {
      const storage = createMemoryStorage();
      let rendered = renderCanvas({ storage, initialEditMode: true });

      // Quick-size chips > 6 ("2/3" = 8, "Full" = 12) are disabled on tablet
      const halfChip = findOne(
        rendered.tree,
        (el) => el.props["data-quick-size"] === "quotas:1/2",
        "quotas 1/2 chip on tablet",
      );
      const twoThirdsChip = findOne(
        rendered.tree,
        (el) => el.props["data-quick-size"] === "quotas:2/3",
        "quotas 2/3 chip on tablet",
      );
      const fullChip = findOne(
        rendered.tree,
        (el) => el.props["data-quick-size"] === "quotas:Full",
        "quotas Full chip on tablet",
      );
      expect(halfChip.props.disabled).toBe(false);
      expect(twoThirdsChip.props.disabled).toBe(true);
      expect(fullChip.props.disabled).toBe(true);

      // Resize handle aria-valuemax reflects effectiveColumns (6)
      const colHandle = findOne(
        rendered.tree,
        (el) =>
          el.props["data-resize-handle"] === "col" && el.props["data-resize-tile"] === "quotas",
        "quotas col resize handle on tablet",
      );
      expect(colHandle.props["aria-valuemax"]).toBe(6);

      // Wider button steps quotas from 4 -> 5 -> 6, then disables and clamps at 6
      for (let step = 0; step < 3; step += 1) {
        const widerBtn = findOne(
          rendered.tree,
          (el) => el.props["data-action"] === "wider:quotas",
          "Make Quotas Wider",
        );
        invokeHandler(widerBtn, "onClick");
        rendered = renderCanvas({ storage, initialEditMode: true });
      }
      let quotasTile = findOne(
        rendered.tree,
        (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
        "quotas tile after Wider on tablet",
      );
      expect(quotasTile.props["data-col-span"]).toBe(6);

      const widerAtMax = findOne(
        rendered.tree,
        (el) => el.props["data-action"] === "wider:quotas",
        "Make Quotas Wider at max",
      );
      expect(widerAtMax.props.disabled).toBe(true);

      // ArrowRight on resize handle also clamps at 6
      const colHandleAtMax = findOne(
        rendered.tree,
        (el) =>
          el.props["data-resize-handle"] === "col" && el.props["data-resize-tile"] === "quotas",
        "quotas col resize handle at max",
      );
      invokeHandler(colHandleAtMax, "onKeyDown", { key: "ArrowRight" });
      rendered = renderCanvas({ storage, initialEditMode: true });
      quotasTile = findOne(
        rendered.tree,
        (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
        "quotas tile after ArrowRight at max",
      );
      expect(quotasTile.props["data-col-span"]).toBe(6);
    } finally {
      for (const eff of hooks.effects) eff?.cleanup?.();
      hooks.state.length = 0;
      hooks.refs.length = 0;
      hooks.effects.length = 0;
      hooks.afterCommit.length = 0;
    }

    // 2. Mobile viewport (640px => effectiveColumns === 1)
    Object.defineProperty(globalThis, "window", {
      value: {
        innerWidth: 640,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
      },
      configurable: true,
    });
    try {
      const storage = createMemoryStorage();
      const rendered = renderCanvas({ storage, initialEditMode: true });
      expect(rendered.html).not.toContain('data-quick-size="quotas:1/2"');
      expect(rendered.html).not.toContain('data-action="wider:quotas"');
      expect(rendered.html).not.toContain('data-action="narrower:quotas"');
      expect(rendered.html).not.toContain('data-action="taller:quotas"');
      expect(rendered.html).not.toContain('data-action="shorter:quotas"');
      expect(rendered.html).not.toContain('data-resize-handle="col"');
      expect(rendered.html).not.toContain('data-resize-handle="both"');
      // Reorder controls remain available on mobile
      expect(rendered.html).toContain('data-action="move-left:quotas"');
      expect(rendered.html).toContain('data-action="move-right:quotas"');
    } finally {
      for (const eff of hooks.effects) eff?.cleanup?.();
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });

  it("cancels active pointer resize without mutating layout when effectiveColumns changes mid-drag", () => {
    const origWindow = globalThis.window;
    const listeners = new Map<string, Set<(ev: unknown) => void>>();
    const mockWindow = {
      innerWidth: 1200,
      addEventListener: (type: string, fn: (ev: unknown) => void) => {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type)!.add(fn);
      },
      removeEventListener: (type: string, fn: (ev: unknown) => void) => {
        listeners.get(type)?.delete(fn);
      },
    };
    Object.defineProperty(globalThis, "window", {
      value: mockWindow,
      configurable: true,
    });

    try {
      const storage = createMemoryStorage();
      const onLayoutChange = vi.fn();
      let rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });

      const initialQuotas = findOne(
        rendered.tree,
        (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
        "quotas tile before pointer resize",
      );
      const startColSpan = initialQuotas.props["data-col-span"];
      const startRowSpan = initialQuotas.props["data-row-span"];

      // Start pointer resize on quotas at desktop breakpoint (12 cols)
      const colHandle = findOne(
        rendered.tree,
        (el) =>
          el.props["data-resize-handle"] === "col" && el.props["data-resize-tile"] === "quotas",
        "quotas col resize handle",
      );
      invokeHandler(colHandle, "onPointerDown", {
        pointerId: 7,
        clientX: 100,
        clientY: 100,
        currentTarget: { setPointerCapture: () => undefined },
      });
      rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });
      expect(rendered.html).toContain("is-resizing");

      // Viewport crosses breakpoint mid-drag (desktop 1200px -> tablet 800px)
      mockWindow.innerWidth = 800;
      for (const fn of listeners.get("resize") ?? []) fn({});
      rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });

      // Active resize state is cleared
      expect(rendered.html).not.toContain("is-resizing");

      // Subsequent pointermove with the old pointerId must not mutate layout
      for (const fn of listeners.get("pointermove") ?? []) {
        fn({ pointerId: 7, clientX: 500, clientY: 100 });
      }
      rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });

      const quotasAfter = findOne(
        rendered.tree,
        (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
        "quotas tile after mid-drag breakpoint change",
      );
      expect(quotasAfter.props["data-col-span"]).toBe(startColSpan);
      expect(quotasAfter.props["data-row-span"]).toBe(startRowSpan);
      expect(onLayoutChange).not.toHaveBeenCalled();
    } finally {
      for (const eff of hooks.effects) eff?.cleanup?.();
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });

  it("cancels active pointer resize in handle onPointerMove when viewport crosses breakpoint before resize event fires", () => {
    const origWindow = globalThis.window;
    const listeners = new Map<string, Set<(ev: unknown) => void>>();
    const mockWindow = {
      innerWidth: 1200,
      addEventListener: (type: string, fn: (ev: unknown) => void) => {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type)!.add(fn);
      },
      removeEventListener: (type: string, fn: (ev: unknown) => void) => {
        listeners.get(type)?.delete(fn);
      },
    };
    Object.defineProperty(globalThis, "window", {
      value: mockWindow,
      configurable: true,
    });

    try {
      const storage = createMemoryStorage();
      const onLayoutChange = vi.fn();
      let rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });

      const initialQuotas = findOne(
        rendered.tree,
        (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
        "quotas tile before pointer resize",
      );
      const startColSpan = initialQuotas.props["data-col-span"];
      const startRowSpan = initialQuotas.props["data-row-span"];

      // Start pointer resize on quotas at desktop breakpoint (12 cols)
      const colHandle = findOne(
        rendered.tree,
        (el) =>
          el.props["data-resize-handle"] === "col" && el.props["data-resize-tile"] === "quotas",
        "quotas col resize handle",
      );
      invokeHandler(colHandle, "onPointerDown", {
        pointerId: 9,
        clientX: 100,
        clientY: 100,
        currentTarget: { setPointerCapture: () => undefined },
      });
      rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });
      expect(rendered.html).toContain("is-resizing");

      // Change window.innerWidth mid-drag BEFORE dispatching window resize event
      mockWindow.innerWidth = 800;

      // Fire handle's own onPointerMove before resize fires
      const activeColHandle = findOne(
        rendered.tree,
        (el) =>
          el.props["data-resize-handle"] === "col" && el.props["data-resize-tile"] === "quotas",
        "quotas col resize handle mid-drag",
      );
      invokeHandler(activeColHandle, "onPointerMove", {
        pointerId: 9,
        clientX: 500,
        clientY: 100,
      });
      rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });

      // Active resize state is cleared with zero layout mutation
      expect(rendered.html).not.toContain("is-resizing");
      const quotasAfter = findOne(
        rendered.tree,
        (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
        "quotas tile after handle onPointerMove across breakpoint",
      );
      expect(quotasAfter.props["data-col-span"]).toBe(startColSpan);
      expect(quotasAfter.props["data-row-span"]).toBe(startRowSpan);
      expect(onLayoutChange).not.toHaveBeenCalled();
    } finally {
      for (const eff of hooks.effects) eff?.cleanup?.();
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });
});
