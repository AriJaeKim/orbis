import type { ReactElement } from "react";
import { describe, expect, it, vi } from "vitest";

import {
  createMemoryStorage,
  findOne,
  invokeHandler,
  renderCanvas,
  tileOrderFromTree,
} from "./layoutCanvas.testHarness";
import { loadLayoutCanvasState, resetLayoutForPreset } from "./layoutCanvasState";

describe("DesktopLayoutCanvas interactive behaviors", () => {
  it("toggles Edit Layout between locked and unlocked modes", () => {
    const storage = createMemoryStorage();
    let rendered = renderCanvas({ storage });

    expect(rendered.html).toContain('data-edit-mode="false"');
    expect(rendered.html).toContain("Locked");
    expect(rendered.html).not.toContain("+ Insert Here");
    expect(rendered.html).not.toContain('data-resize-handle="both"');

    const toggleBtn = findOne(
      rendered.tree,
      (el) => el.props["data-testid"] === "toggle-edit-layout",
      "Edit Layout toggle",
    );
    invokeHandler(toggleBtn, "onClick");

    rendered = renderCanvas({ storage });
    expect(rendered.html).toContain('data-edit-mode="true"');
    expect(rendered.html).toContain("Unlocked");
    expect(rendered.html).toContain("+ Insert Here");
    expect(rendered.html).toContain('data-resize-handle="both"');
    expect(rendered.html).toContain('data-resize-handle="col"');

    // Toggle back to locked
    const toggleAgain = findOne(
      rendered.tree,
      (el) => el.props["data-testid"] === "toggle-edit-layout",
      "Edit Layout toggle",
    );
    invokeHandler(toggleAgain, "onClick");

    rendered = renderCanvas({ storage });
    expect(rendered.html).toContain('data-edit-mode="false"');
    expect(rendered.html).not.toContain("+ Insert Here");
  });

  it("rearranges tiles via HTML5 drag-and-drop, pointer drag, and keyboard controls with persistence", () => {
    const storage = createMemoryStorage();
    let rendered = renderCanvas({ storage, initialEditMode: true });
    expect(tileOrderFromTree(rendered.tree)).toEqual(["composer", "quotas", "timeline", "orbit"]);

    // 1. HTML5 Drag & Drop: drag "orbit" onto "composer" with drop-target highlight
    const orbitTile = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "orbit",
      "orbit tile",
    );
    const composerTile = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "composer",
      "composer tile",
    );
    const transferStore = new Map<string, string>();
    const dataTransfer = {
      effectAllowed: "",
      dropEffect: "",
      setData: (k: string, v: string) => transferStore.set(k, v),
      getData: (k: string) => transferStore.get(k) ?? "",
    };

    invokeHandler(orbitTile, "onDragStart", { dataTransfer });
    rendered = renderCanvas({ storage, initialEditMode: true });
    const composerTileAfterStart = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "composer",
      "composer tile after drag start",
    );
    invokeHandler(composerTileAfterStart, "onDragOver", { dataTransfer });
    rendered = renderCanvas({ storage, initialEditMode: true });
    expect(rendered.html).toContain('data-tile-id="composer"');
    expect(rendered.html).toContain('data-drop-target="true"');

    const composerTileForDrop = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "composer",
      "composer tile for drop",
    );
    invokeHandler(composerTileForDrop, "onDrop", { dataTransfer });
    rendered = renderCanvas({ storage, initialEditMode: true });
    expect(tileOrderFromTree(rendered.tree)).toEqual(["orbit", "composer", "quotas", "timeline"]);

    // Verify unused reference check stays happy
    expect(composerTile.props["data-tile-id"]).toBe("composer");

    // 2. Pointer drag rearrange: drag "timeline" handle onto "quotas"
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
    invokeHandler(timelineGrip, "onPointerDown", { button: 0 });
    invokeHandler(quotasTile, "onPointerEnter");
    invokeHandler(quotasTile, "onPointerUp");
    rendered = renderCanvas({ storage, initialEditMode: true });
    expect(tileOrderFromTree(rendered.tree)).toEqual(["orbit", "composer", "timeline", "quotas"]);

    // 3. Keyboard-accessible Move Left button on "composer"
    const moveComposerLeft = findOne(
      rendered.tree,
      (el) => el.props["data-action"] === "move-left:composer",
      "Move Composer Left",
    );
    invokeHandler(moveComposerLeft, "onClick");
    rendered = renderCanvas({ storage, initialEditMode: true });
    expect(tileOrderFromTree(rendered.tree)).toEqual(["composer", "orbit", "timeline", "quotas"]);

    // Persisted order matches live DOM
    const persisted = loadLayoutCanvasState(storage);
    expect(persisted.tiles.map((t) => t.id)).toEqual(["composer", "orbit", "timeline", "quotas"]);
  });

  it("resizes tiles via pointer drag handles, quick-size chips, and keyboard controls and persists", () => {
    const storage = createMemoryStorage();
    let rendered = renderCanvas({ storage, initialEditMode: true });

    // Bottom-right corner pointer drag on "quotas" (starts at 4x2 -> drag +160px X (+2 cols) and +120px Y (+1 row) => 6x3)
    const cornerHandle = findOne(
      rendered.tree,
      (el) =>
        el.props["data-resize-handle"] === "both" && el.props["data-resize-tile"] === "quotas",
      "quotas corner resize handle",
    );
    invokeHandler(cornerHandle, "onPointerDown", {
      button: 0,
      clientX: 100,
      clientY: 100,
      pointerId: 1,
      currentTarget: {},
    });
    invokeHandler(cornerHandle, "onPointerMove", { clientX: 260, clientY: 220 });
    invokeHandler(cornerHandle, "onPointerUp", { clientX: 260, clientY: 220 });

    rendered = renderCanvas({ storage, initialEditMode: true });
    let quotasTile = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
      "quotas tile after corner drag",
    );
    expect(quotasTile.props["data-col-span"]).toBe(6);
    expect(quotasTile.props["data-row-span"]).toBe(3);

    // Quick-size chip "Full" sets colSpan to 12
    const fullChip = findOne(
      rendered.tree,
      (el) => el.props["data-quick-size"] === "quotas:Full",
      "quotas Full chip",
    );
    invokeHandler(fullChip, "onClick");
    rendered = renderCanvas({ storage, initialEditMode: true });
    quotasTile = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
      "quotas tile after Full chip",
    );
    expect(quotasTile.props["data-col-span"]).toBe(12);
    expect(quotasTile.props["data-row-span"]).toBe(3);

    // Keyboard Shorter button decreases rowSpan to 2
    const shorterBtn = findOne(
      rendered.tree,
      (el) => el.props["data-action"] === "shorter:quotas",
      "Make Quotas Shorter",
    );
    invokeHandler(shorterBtn, "onClick");
    rendered = renderCanvas({ storage, initialEditMode: true });
    quotasTile = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "quotas",
      "quotas tile after Shorter",
    );
    expect(quotasTile.props["data-col-span"]).toBe(12);
    expect(quotasTile.props["data-row-span"]).toBe(2);

    // Verify persistence
    const saved = loadLayoutCanvasState(storage);
    const savedQuotas = saved.tiles.find((t) => t.id === "quotas")!;
    expect(savedQuotas.colSpan).toBe(12);
    expect(savedQuotas.rowSpan).toBe(2);
  });

  it("inserts a chosen module at an exact + Insert Here slot using the picker popover", () => {
    const storage = createMemoryStorage();
    let rendered = renderCanvas({ storage, initialEditMode: true });
    expect(tileOrderFromTree(rendered.tree)).toEqual(["composer", "quotas", "timeline", "orbit"]);

    // Click "+ Insert Here" at slot 1 (between composer and quotas)
    const slotOneBtn = findOne(
      rendered.tree,
      (el) => el.type === "button" && el.props["data-insert-slot"] === 1,
      "+ Insert Here slot 1",
    );
    invokeHandler(slotOneBtn, "onClick");

    rendered = renderCanvas({ storage, initialEditMode: true });
    expect(rendered.html).toContain('data-testid="add-element-popover"');
    expect(rendered.html).toContain("Position #2");

    // Search for "gate" inside the picker
    const searchInput = findOne(
      rendered.tree,
      (el) => el.type === "input" && el.props["aria-label"] === "Search modules",
      "module search input",
    );
    invokeHandler(searchInput, "onChange", { target: { value: "gate" } });
    rendered = renderCanvas({ storage, initialEditMode: true });

    const gateQueuePick = findOne(
      rendered.tree,
      (el) => el.props["data-pick-module"] === "gate-queue",
      "gate-queue picker item",
    );
    const listItem = findOne(
      rendered.tree,
      (el) => el.props.role === "listitem" && el.props.children === gateQueuePick,
      "list item wrapping the Gate Queue button",
    );
    expect(listItem.type).not.toBe("button");
    expect(gateQueuePick.type).toBe("button");
    expect(gateQueuePick.props.role).toBeUndefined();
    invokeHandler(gateQueuePick, "onClick");

    rendered = renderCanvas({ storage, initialEditMode: true });
    expect(rendered.html).not.toContain('data-testid="add-element-popover"');
    expect(tileOrderFromTree(rendered.tree)).toEqual([
      "composer",
      "gate-queue",
      "quotas",
      "timeline",
      "orbit",
    ]);

    const persisted = loadLayoutCanvasState(storage);
    expect(persisted.tiles.map((t) => t.id)).toEqual([
      "composer",
      "gate-queue",
      "quotas",
      "timeline",
      "orbit",
    ]);
  });

  it("focuses picker search on open and restores the invoking control on Escape or selection", () => {
    const listeners = new Map<string, (event: { key: string }) => void>();
    vi.stubGlobal("document", {
      addEventListener: (type: string, handler: (event: { key: string }) => void) => {
        listeners.set(type, handler);
      },
      removeEventListener: (type: string) => listeners.delete(type),
    });
    try {
      const props = { storage: createMemoryStorage(), initialEditMode: true };
      const search = { focus: vi.fn() };
      const toolbar = { focus: vi.fn(), isConnected: true };
      const insertSlot = { focus: vi.fn(), isConnected: true };
      const render = () => renderCanvas(props, (tree) => {
        const input = tree.find((el) => el.type === "input" && el.props["aria-label"] === "Search modules");
        if (!input) return;
        const ref = (input as ReactElement & { ref?: { current: typeof search } }).ref;
        if (ref) ref.current = search;
      });

      let rendered = render();
      const add = findOne(rendered.tree, (el) => el.props["data-testid"] === "add-element-btn", "Add Element");
      invokeHandler(add, "onClick", { currentTarget: toolbar });
      rendered = render();
      expect(search.focus).toHaveBeenCalledTimes(1);
      expect(rendered.html).toContain('role="dialog"');

      listeners.get("keydown")?.({ key: "Escape" });
      rendered = render();
      expect(rendered.html).not.toContain('role="dialog"');
      expect(toolbar.focus).toHaveBeenCalledTimes(1);

      const slot = findOne(rendered.tree, (el) => el.props["data-insert-slot"] === 1, "second insert slot");
      invokeHandler(slot, "onClick", { currentTarget: insertSlot });
      rendered = render();
      expect(search.focus).toHaveBeenCalledTimes(2);

      const pick = findOne(rendered.tree, (el) => el.props["data-pick-module"] === "gate-queue", "Gate Queue");
      invokeHandler(pick, "onClick", { detail: 0 });
      rendered = render();
      expect(rendered.html).not.toContain('role="dialog"');
      expect(insertSlot.focus).toHaveBeenCalledTimes(1);
      expect(toolbar.focus).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("minimizes via header click and opens via minimized bar click with zero +/- icon buttons", () => {
    const storage = createMemoryStorage();
    let rendered = renderCanvas({ storage });

    // No +/- minimize buttons anywhere on tile headers
    expect(rendered.html).not.toContain("fw-min-btn");
    expect(rendered.html).not.toContain(">\u2212<");

    // Click header of "composer" to minimize
    const composerHeader = findOne(
      rendered.tree,
      (el) => el.props["data-testid"] === "tile-header-composer",
      "composer tile header trigger",
    );
    expect(composerHeader.props["aria-expanded"]).toBe(true);
    invokeHandler(composerHeader, "onClick");

    rendered = renderCanvas({ storage });
    const minimizedTile = findOne(
      rendered.tree,
      (el) => el.type === "article" && el.props["data-tile-id"] === "composer",
      "minimized composer tile",
    );
    expect(minimizedTile.props["data-minimized"]).toBe("true");
    expect(rendered.html).toContain("Minimized");
    expect(rendered.html).not.toContain('data-module-body="composer"');
    expect(loadLayoutCanvasState(storage).tiles.find((t) => t.id === "composer")?.minimized).toBe(
      true,
    );

    // Click minimized bar to re-open
    const minimizedHeader = findOne(
      rendered.tree,
      (el) => el.props["data-testid"] === "tile-header-composer",
      "minimized composer header trigger",
    );
    expect(minimizedHeader.props["aria-expanded"]).toBe(false);
    invokeHandler(minimizedHeader, "onClick");

    rendered = renderCanvas({ storage });
    expect(rendered.html).toContain('data-module-body="composer"');
    expect(
      loadLayoutCanvasState(storage).tiles.find((t) => t.id === "composer")?.minimized,
    ).toBeUndefined();
  });

  it("removes tiles and restores default layout via Reset Preset", () => {
    const storage = createMemoryStorage();
    const onLayoutChange = vi.fn();
    let rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });

    // Remove "timeline"
    const removeTimeline = findOne(
      rendered.tree,
      (el) => el.props["data-remove-tile"] === "timeline",
      "Remove timeline button",
    );
    invokeHandler(removeTimeline, "onClick");

    rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });
    expect(tileOrderFromTree(rendered.tree)).toEqual(["composer", "quotas", "orbit"]);
    expect(loadLayoutCanvasState(storage).tiles.map((t) => t.id)).toEqual([
      "composer",
      "quotas",
      "orbit",
    ]);

    // Click Reset Preset -> restores all 4 Default tiles
    const resetBtn = findOne(
      rendered.tree,
      (el) => el.props["data-testid"] === "reset-preset-btn",
      "Reset Preset button",
    );
    invokeHandler(resetBtn, "onClick");

    rendered = renderCanvas({ storage, initialEditMode: true, onLayoutChange });
    expect(tileOrderFromTree(rendered.tree)).toEqual(["composer", "quotas", "timeline", "orbit"]);
    expect(loadLayoutCanvasState(storage)).toEqual(resetLayoutForPreset("Default"));
    expect(onLayoutChange).toHaveBeenCalled();
  });

  it("supports switching presets and custom module rendering", () => {
    const storage = createMemoryStorage();
    const renderModule = (tile: { id: string }, spec: { shortLabel: string }) => (
      <div data-custom-render={tile.id}>Custom {spec.shortLabel}</div>
    );
    let rendered = renderCanvas({ storage, renderModule });
    expect(rendered.html).toContain('data-custom-render="composer"');
    expect(rendered.html).toContain("Custom Composer");

    const engineerBtn = findOne(
      rendered.tree,
      (el) => el.props["data-preset-btn"] === "Engineer",
      "Engineer preset button",
    );
    invokeHandler(engineerBtn, "onClick");

    rendered = renderCanvas({ storage, renderModule });
    expect(rendered.html).toContain('data-preset="Engineer"');
    expect(tileOrderFromTree(rendered.tree)).toContain("gate-queue");
    expect(tileOrderFromTree(rendered.tree)).toContain("open-prs");
    expect(tileOrderFromTree(rendered.tree)).toContain("backlog");
  });
});
