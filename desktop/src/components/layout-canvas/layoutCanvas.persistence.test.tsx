import { describe, expect, it, vi } from "vitest";

import {
  createMemoryStorage,
  findOne,
  hooks,
  invokeHandler,
  renderCanvas,
  tileOrderFromTree,
} from "./layoutCanvas.testHarness";
import { LAYOUT_STORAGE_KEY, loadLayoutCanvasState } from "./layoutCanvasState";

describe("DesktopLayoutCanvas interactive behaviors", () => {
  it("does not reorder on pointercancel or off-target pointerup release", () => {
    const storage = createMemoryStorage();
    const listeners = new Map<string, Set<(ev: Record<string, unknown>) => void>>();
    const mockWindow = {
      innerWidth: 1280,
      addEventListener: (type: string, fn: (ev: Record<string, unknown>) => void) => {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type)!.add(fn);
      },
      removeEventListener: (type: string, fn: (ev: Record<string, unknown>) => void) => {
        listeners.get(type)?.delete(fn);
      },
    };
    const mockDocument = {
      elementFromPoint: vi.fn(() => null),
    };
    const origWindow = globalThis.window;
    const origDocument = globalThis.document;
    Object.defineProperty(globalThis, "window", { value: mockWindow, configurable: true });
    Object.defineProperty(globalThis, "document", { value: mockDocument, configurable: true });

    try {
      let rendered = renderCanvas({ storage, initialEditMode: true });
      const initialOrder = tileOrderFromTree(rendered.tree);
      expect(initialOrder).toEqual(["composer", "quotas", "timeline", "orbit"]);

      // 1. pointercancel after hovering a target tile must clear state without reordering
      const timelineGrip = findOne(
        rendered.tree,
        (el) => el.props["data-drag-handle"] === "timeline",
        "timeline drag grip",
      );
      const quotasTile = findOne(
        rendered.tree,
        (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
        "quotas tile",
      );
      invokeHandler(timelineGrip, "onPointerDown", { button: 0, pointerId: 7 });
      invokeHandler(quotasTile, "onPointerEnter", { pointerId: 7 });
      for (const fn of listeners.get("pointercancel") ?? []) {
        fn({ pointerId: 7, clientX: 200, clientY: 200 });
      }
      rendered = renderCanvas({ storage, initialEditMode: true });
      expect(tileOrderFromTree(rendered.tree)).toEqual(initialOrder);
      expect(rendered.html).not.toContain('data-drop-target="true"');

      // 2. pointerup off-target (elementFromPoint returns null) must NOT reorder
      invokeHandler(timelineGrip, "onPointerDown", { button: 0, pointerId: 9 });
      invokeHandler(quotasTile, "onPointerEnter", { pointerId: 9 });
      invokeHandler(quotasTile, "onPointerLeave", { pointerId: 9 });
      for (const fn of listeners.get("pointerup") ?? []) {
        fn({ pointerId: 9, clientX: 5, clientY: 5 });
      }
      rendered = renderCanvas({ storage, initialEditMode: true });
      expect(tileOrderFromTree(rendered.tree)).toEqual(initialOrder);
    } finally {
      for (const eff of hooks.effects) eff?.cleanup?.();
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
      Object.defineProperty(globalThis, "document", { value: origDocument, configurable: true });
    }
  });

  it("persists and invokes onLayoutChange exactly once per edit under StrictMode double-invoked updaters", () => {
    hooks.strictModeDoubleInvoke = true;
    const baseStorage = createMemoryStorage();
    const setItemSpy = vi.spyOn(baseStorage, "setItem");
    const onLayoutChange = vi.fn();

    let rendered = renderCanvas({
      storage: baseStorage,
      initialEditMode: true,
      onLayoutChange,
    });
    // Initial mount should not write to storage or trigger onLayoutChange
    expect(setItemSpy).toHaveBeenCalledTimes(0);
    expect(onLayoutChange).toHaveBeenCalledTimes(0);

    // Perform a single edit (click Full quick-size chip on quotas)
    const fullChip = findOne(
      rendered.tree,
      (el) => el.props["data-quick-size"] === "quotas:Full",
      "quotas Full chip",
    );
    invokeHandler(fullChip, "onClick");
    rendered = renderCanvas({
      storage: baseStorage,
      initialEditMode: true,
      onLayoutChange,
    });

    expect(setItemSpy).toHaveBeenCalledTimes(1);
    expect(onLayoutChange).toHaveBeenCalledTimes(1);
    expect(loadLayoutCanvasState(baseStorage).tiles.find((t) => t.id === "quotas")?.colSpan).toBe(
      12,
    );
  });

  it("warns when a storage write fails and saves the session edit when storage recovers", () => {
    const originalStorage = createMemoryStorage();
    const storage = {
      getItem: originalStorage.getItem,
      setItem: vi.fn(() => { throw new Error("Quota exceeded"); }),
    };
    const onLayoutChange = vi.fn();
    const props = { storage, initialEditMode: true, onLayoutChange };
    let rendered = renderCanvas(props);
    expect(rendered.html).not.toContain('role="alert"');
    const full = findOne(rendered.tree, (el) => el.props["data-quick-size"] === "quotas:Full", "Full width");
    invokeHandler(full, "onClick");
    rendered = renderCanvas(props);

    const warning = findOne(rendered.tree, (el) => el.props.role === "alert", "session-only warning");
    expect(warning.props.children).toMatch(/session/i);
    expect(originalStorage.store.has(LAYOUT_STORAGE_KEY)).toBe(false);
    expect(onLayoutChange).toHaveBeenCalledTimes(1);
    expect(onLayoutChange.mock.calls[0][0].tiles).toContainEqual(
      expect.objectContaining({ id: "quotas", colSpan: 12 }),
    );

    rendered = renderCanvas({ ...props, storage: originalStorage });
    expect(rendered.html).not.toContain('role="alert"');
    expect(loadLayoutCanvasState(originalStorage).tiles).toContainEqual(
      expect.objectContaining({ id: "quotas", colSpan: 12 }),
    );
    expect(onLayoutChange).toHaveBeenCalledTimes(1);
  });

  it("preserves the desktop Composer width through tablet height edits", () => {
    const listeners = new Map<string, (event: object) => void>();
    const viewport = {
      innerWidth: 1200,
      addEventListener: (type: string, handler: (event: object) => void) => {
        listeners.set(type, handler);
      },
      removeEventListener: (type: string) => listeners.delete(type),
    };
    vi.stubGlobal("window", viewport);
    try {
      const storage = createMemoryStorage();
      const props = { storage, initialEditMode: true };
      let rendered = renderCanvas(props);
      const composer = () => findOne(rendered.tree, (el) => el.props["data-tile-id"] === "composer", "Composer");
      const handle = (axis: "col" | "both") => findOne(
        rendered.tree,
        (el) => el.props["data-resize-handle"] === axis && el.props["data-resize-tile"] === "composer",
        `Composer ${axis} handle`,
      );
      const originalHeight = Number(composer().props["data-row-span"]);
      expect(composer().props["data-col-span"]).toBe(8);
      expect(handle("both").props["aria-valuenow"]).toBe(8);

      viewport.innerWidth = 800;
      listeners.get("resize")?.({});
      rendered = renderCanvas(props);
      const corner = handle("both");
      invokeHandler(corner, "onPointerDown", { button: 0, clientX: 100, clientY: 100, pointerId: 1 });
      invokeHandler(corner, "onPointerMove", { clientX: 100, clientY: 220, pointerId: 1 });
      listeners.get("pointermove")?.({ clientX: 100, clientY: 220, pointerId: 1 });
      invokeHandler(corner, "onPointerUp", { pointerId: 1 });
      rendered = renderCanvas(props);
      expect(composer().props["data-row-span"]).toBe(originalHeight + 1);
      expect(loadLayoutCanvasState(storage).tiles).toContainEqual(
        expect.objectContaining({ id: "composer", colSpan: 8, rowSpan: originalHeight + 1 }),
      );
      for (const axis of ["col", "both"] as const) {
        expect(handle(axis).props["aria-valuenow"]).toBe(6);
        expect(handle(axis).props["aria-valuemax"]).toBe(6);
      }
      const half = findOne(rendered.tree, (el) => el.props["data-quick-size"] === "composer:1/2", "Half width");
      expect(half.props["aria-pressed"]).toBe(true);
      invokeHandler(handle("both"), "onKeyDown", { key: "ArrowUp" });
      rendered = renderCanvas(props);

      viewport.innerWidth = 1200;
      listeners.get("resize")?.({});
      rendered = renderCanvas(props);
      expect(composer().props["data-col-span"]).toBe(8);
      expect(composer().props["data-row-span"]).toBe(originalHeight);
      expect(handle("both").props["aria-valuenow"]).toBe(8);
      expect(handle("both").props["aria-valuemax"]).toBe(12);

      viewport.innerWidth = 800;
      listeners.get("resize")?.({});
      rendered = renderCanvas(props);
      invokeHandler(handle("col"), "onKeyDown", { key: "ArrowLeft" });
      rendered = renderCanvas(props);
      expect(composer().props["data-col-span"]).toBe(5);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
