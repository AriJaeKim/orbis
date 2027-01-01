import { describe, expect, it } from "vitest";

import { createMemoryStorage } from "./layoutCanvas.testHarness";
import {
  addTileAt,
  computeResizeFromPointerDelta,
  deleteNamedLayout,
  filterModuleCatalog,
  GRID_COLUMNS,
  LAYOUT_MODULE_CATALOG,
  LAYOUT_PRESET_IDS,
  LAYOUT_STORAGE_KEY,
  LAYOUT_STORAGE_VERSION,
  loadLayoutCanvasState,
  loadSavedLayouts,
  MAX_COL_SPAN,
  MAX_ROW_SPAN,
  MAX_SAVED_LAYOUTS,
  MIN_COL_SPAN,
  MIN_ROW_SPAN,
  moveTileToIndex,
  removeTile,
  reorderTile,
  resetLayoutForPreset,
  resizeTile,
  SAVED_LAYOUTS_STORAGE_KEY,
  SAVED_LAYOUTS_VERSION,
  saveLayoutCanvasState,
  saveNamedLayout,
  toggleTileMinimized,
  validateLayoutCanvasState,
  type LayoutModuleId,
  type StorageLike,
} from "./layoutCanvasState";

describe("layoutCanvasState pure operations", () => {
  it("stores named layouts in a versioned collection capped at 20 entries", () => {
    const storage = createMemoryStorage();
    const state = resetLayoutForPreset("Default");
    for (let index = 0; index < MAX_SAVED_LAYOUTS; index += 1) {
      expect(saveNamedLayout(`Workspace ${index + 1}`, state, storage).status).toBe("saved");
    }
    expect(saveNamedLayout("Overflow", state, storage).status).toBe("limit");
    const replacement = resetLayoutForPreset("Engineer");
    expect(saveNamedLayout("  WORKSPACE 1  ", replacement, storage).status).toBe("saved");
    expect(loadSavedLayouts(storage)[0]).toEqual({ name: "WORKSPACE 1", state: replacement });
    expect(loadSavedLayouts(storage)).toHaveLength(MAX_SAVED_LAYOUTS);
    expect(JSON.parse(storage.store.get(SAVED_LAYOUTS_STORAGE_KEY) ?? "{}")).toMatchObject({
      version: SAVED_LAYOUTS_VERSION,
      layouts: expect.any(Array),
    });
  });

  it("deletes a named layout by case-insensitive name and persists the remaining collection", () => {
    const storage = createMemoryStorage();
    const state = resetLayoutForPreset("Default");
    saveNamedLayout("Operations", state, storage);
    saveNamedLayout("Review", state, storage);

    const remaining = [{ name: "Review", state }];
    expect(deleteNamedLayout(" OPERATIONS ", storage)).toEqual(remaining);
    expect(loadSavedLayouts(storage)).toEqual(remaining);
  });

  it("discards corrupt saved states before applying the collection limit", () => {
    const storage = createMemoryStorage();
    const state = resetLayoutForPreset("Engineer");
    const emptyState = { ...state, tiles: [] };
    const good = Array.from({ length: MAX_SAVED_LAYOUTS + 1 }, (_, index) => ({
      name: `Workspace ${index + 1}`,
      state: index === 0 ? emptyState : state,
    }));
    const bad = [
      { name: good[0].name, state: null },
      { name: "Wrong version", state: { ...state, version: 99 } },
      { name: "Wrong preset", state: { ...state, preset: "Unknown" } },
      { name: "Missing tiles", state: { ...state, tiles: undefined } },
      { name: "Corrupt tiles", state: { ...state, tiles: [null, ...state.tiles] } },
      { name: "Invalid span", state: { ...state, tiles: [{ ...state.tiles[0], colSpan: 99 }] } },
    ];
    storage.setItem(SAVED_LAYOUTS_STORAGE_KEY, JSON.stringify({
      version: SAVED_LAYOUTS_VERSION,
      layouts: [...bad, ...good],
    }));
    expect(loadSavedLayouts(storage)).toEqual(good.slice(0, MAX_SAVED_LAYOUTS));
  });

  it.each(["{bad JSON", "null", "[]", '{"version":99,"layouts":[]}', '{"version":1,"layouts":{}}'])(
    "returns an empty collection for invalid saved-layout payload %s",
    (payload) => {
      const storage = createMemoryStorage();
      storage.setItem(SAVED_LAYOUTS_STORAGE_KEY, payload);
      expect(loadSavedLayouts(storage)).toEqual([]);
    },
  );

  it("preserves stored snapshots if reading storage throws before a mutation", () => {
    const storage = createMemoryStorage();
    const state = resetLayoutForPreset("Default");
    saveNamedLayout("Operations", state, storage);
    const unavailable = {
      ...storage,
      getItem: () => { throw new DOMException("Storage unavailable", "SecurityError"); },
    };

    expect(saveNamedLayout("Review", state, unavailable).status).toBe("storage-error");
    expect(deleteNamedLayout("Operations", unavailable)).toBeNull();
    expect(loadSavedLayouts(storage)).toEqual([{ name: "Operations", state }]);
  });

  it("exposes all 13 Fleet Watch modules and all 4 built-in presets", () => {
    const expectedModules: LayoutModuleId[] = [
      "composer",
      "quotas",
      "orbit",
      "timeline",
      "gate-queue",
      "open-prs",
      "backlog",
      "hooks",
      "agent-brain",
      "layer3-meter",
      "hardware-gates",
      "maximize-token",
      "team-cloud",
    ];
    expect(LAYOUT_MODULE_CATALOG.map((m) => m.id)).toEqual(expectedModules);
    expect(LAYOUT_PRESET_IDS).toEqual(["Default", "Vibe", "Engineer", "Complex"]);
    expect(GRID_COLUMNS).toBe(12);

    for (const preset of LAYOUT_PRESET_IDS) {
      const state = resetLayoutForPreset(preset);
      expect(state.version).toBe(LAYOUT_STORAGE_VERSION);
      expect(state.preset).toBe(preset);
      expect(state.tiles.length).toBeGreaterThan(0);
      expect(state.tiles.map((t) => t.order)).toEqual(state.tiles.map((_, idx) => idx));
    }

    const complex = resetLayoutForPreset("Complex");
    expect(new Set(complex.tiles.map((t) => t.moduleId)).size).toBe(expectedModules.length);
  });

  it("reorders tiles cleanly via reorderTile and moveTileToIndex", () => {
    const initial = resetLayoutForPreset("Default").tiles;
    expect(initial.map((t) => t.id)).toEqual(["composer", "quotas", "timeline", "orbit"]);

    const reordered = reorderTile(initial, "orbit", "composer");
    expect(reordered.map((t) => t.id)).toEqual(["orbit", "composer", "quotas", "timeline"]);
    expect(reordered.map((t) => t.order)).toEqual([0, 1, 2, 3]);

    const movedRight = moveTileToIndex(reordered, "orbit", 2);
    expect(movedRight.map((t) => t.id)).toEqual(["composer", "quotas", "orbit", "timeline"]);

    const clampedEnd = moveTileToIndex(movedRight, "composer", 99);
    expect(clampedEnd.map((t) => t.id)).toEqual(["quotas", "orbit", "timeline", "composer"]);

    const unchanged = reorderTile(clampedEnd, "missing-id", "quotas");
    expect(unchanged.map((t) => t.id)).toEqual(["quotas", "orbit", "timeline", "composer"]);
  });

  it("clamps tile resize to global bounds and per-module minimums", () => {
    const tiles = resetLayoutForPreset("Default").tiles;

    // orbit has minColSpan: 4, minRowSpan: 2
    const shrunkOrbit = resizeTile(tiles, "orbit", 1, 0);
    const orbit = shrunkOrbit.find((t) => t.id === "orbit")!;
    expect(orbit.colSpan).toBe(4);
    expect(orbit.rowSpan).toBe(2);

    // quotas allows global minColSpan: 3, minRowSpan: 1
    const shrunkQuotas = resizeTile(tiles, "quotas", MIN_COL_SPAN - 2, MIN_ROW_SPAN - 1);
    const quotas = shrunkQuotas.find((t) => t.id === "quotas")!;
    expect(quotas.colSpan).toBe(3);
    expect(quotas.rowSpan).toBe(1);

    // Upper bounds clamp to 12 cols and 6 rows
    const maxed = resizeTile(tiles, "composer", 25, 19);
    const composer = maxed.find((t) => t.id === "composer")!;
    expect(composer.colSpan).toBe(MAX_COL_SPAN);
    expect(composer.rowSpan).toBe(MAX_ROW_SPAN);

    // Non-finite numbers preserve existing span
    const nanSafe = resizeTile(maxed, "composer", Number.NaN, Number.POSITIVE_INFINITY);
    const composerStill = nanSafe.find((t) => t.id === "composer")!;
    expect(composerStill.colSpan).toBe(MAX_COL_SPAN);
    expect(composerStill.rowSpan).toBe(MAX_ROW_SPAN);
  });

  it("snaps pointer drag deltas to 12-column and row tracks", () => {
    // 960px grid => 80px per column track; 120px per row track
    const colOnly = computeResizeFromPointerDelta({
      moduleId: "quotas",
      startColSpan: 4,
      startRowSpan: 2,
      deltaX: 160, // +2 cols
      deltaY: 240, // ignored for axis="col"
      gridWidthPx: 960,
      rowUnitPx: 120,
      axis: "col",
    });
    expect(colOnly).toEqual({ colSpan: 6, rowSpan: 2 });

    const bothAxes = computeResizeFromPointerDelta({
      moduleId: "quotas",
      startColSpan: 4,
      startRowSpan: 2,
      deltaX: 240, // +3 cols => 7
      deltaY: 240, // +2 rows => 4
      gridWidthPx: 960,
      rowUnitPx: 120,
      axis: "both",
    });
    expect(bothAxes).toEqual({ colSpan: 7, rowSpan: 4 });
  });

  it("inserts modules at exact index, generates unique IDs, removes, and toggles minimize", () => {
    let tiles = resetLayoutForPreset("Default").tiles;
    tiles = addTileAt(tiles, "gate-queue", 1);
    expect(tiles.map((t) => t.id)).toEqual(["composer", "gate-queue", "quotas", "timeline", "orbit"]);
    expect(tiles.map((t) => t.order)).toEqual([0, 1, 2, 3, 4]);

    // Insert duplicate module at start (index 0)
    tiles = addTileAt(tiles, "gate-queue", 0);
    expect(tiles[0].id).toBe("gate-queue-2");
    expect(tiles[0].moduleId).toBe("gate-queue");

    // Append at end when insertIndex is omitted
    tiles = addTileAt(tiles, "hooks");
    expect(tiles[tiles.length - 1].id).toBe("hooks");

    // Toggle minimize on/off cleanly
    tiles = toggleTileMinimized(tiles, "hooks");
    expect(tiles.find((t) => t.id === "hooks")?.minimized).toBe(true);
    tiles = toggleTileMinimized(tiles, "hooks");
    expect(tiles.find((t) => t.id === "hooks")?.minimized).toBeUndefined();

    // Remove tile re-normalizes order
    tiles = removeTile(tiles, "gate-queue-2");
    expect(tiles.find((t) => t.id === "gate-queue-2")).toBeUndefined();
    expect(tiles.map((t) => t.order)).toEqual(tiles.map((_, idx) => idx));
  });

  it("filters module catalog by query and category", () => {
    const safetyOnly = filterModuleCatalog("", "safety");
    expect(safetyOnly.map((m) => m.id)).toEqual(["hooks", "hardware-gates"]);

    const searchMeter = filterModuleCatalog("layer-3", "all");
    expect(searchMeter.map((m) => m.id)).toEqual(["layer3-meter"]);
  });

  it("persists to fw_desktop_layout_v1 and recovers gracefully from corrupt storage", () => {
    const storage = createMemoryStorage();
    const custom = resetLayoutForPreset("Engineer");
    custom.tiles = resizeTile(custom.tiles, "quotas", 6, 3);
    expect(saveLayoutCanvasState(custom, storage)).toBe(true);
    expect(storage.store.has(LAYOUT_STORAGE_KEY)).toBe(true);

    const loaded = loadLayoutCanvasState(storage, "Default");
    expect(loaded.preset).toBe("Engineer");
    expect(loaded.tiles.find((t) => t.id === "quotas")?.colSpan).toBe(6);
    expect(loaded.tiles.find((t) => t.id === "quotas")?.rowSpan).toBe(3);

    // Corrupt JSON -> fallback
    storage.setItem(LAYOUT_STORAGE_KEY, "{not valid json");
    expect(loadLayoutCanvasState(storage, "Vibe")).toEqual(resetLayoutForPreset("Vibe"));

    // Wrong version -> fallback
    storage.setItem(
      LAYOUT_STORAGE_KEY,
      JSON.stringify({ version: 99, preset: "Engineer", tiles: [] }),
    );
    expect(loadLayoutCanvasState(storage, "Default")).toEqual(resetLayoutForPreset("Default"));

    // All-corrupt tiles -> fallback to preset
    const allBad = validateLayoutCanvasState(
      {
        version: LAYOUT_STORAGE_VERSION,
        preset: "Engineer",
        tiles: [{ id: "", moduleId: "nonexistent", colSpan: 99, rowSpan: -5, order: 0 }],
      },
      "Default",
    );
    expect(allBad).toEqual(resetLayoutForPreset("Engineer"));

    // Out-of-bounds spans in otherwise valid storage get clamped
    const sanitized = validateLayoutCanvasState({
      version: LAYOUT_STORAGE_VERSION,
      preset: "Default",
      tiles: [
        { id: "orbit", moduleId: "orbit", colSpan: 1, rowSpan: 99, order: 5 },
        { id: "quotas", moduleId: "quotas", colSpan: 4, rowSpan: 2, order: 1, minimized: true },
      ],
    });
    expect(sanitized.tiles.map((t) => t.id)).toEqual(["quotas", "orbit"]);
    expect(sanitized.tiles[0].minimized).toBe(true);
    expect(sanitized.tiles[1].colSpan).toBe(4); // orbit minColSpan
    expect(sanitized.tiles[1].rowSpan).toBe(6); // MAX_ROW_SPAN

    // Throwing storage does not crash
    const brokenStorage: StorageLike = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("quota exceeded");
      },
    };
    expect(loadLayoutCanvasState(brokenStorage, "Default")).toEqual(resetLayoutForPreset("Default"));
    expect(saveLayoutCanvasState(custom, brokenStorage)).toBe(false);
  });
});

describe("Visualizer rename (display label only; ids and storage stay backwards-compatible)", () => {
  it("labels the orbit module 'Visualizer' while keeping its internal id", () => {
    const spec = LAYOUT_MODULE_CATALOG.find((m) => m.id === "orbit");
    expect(spec?.label).toBe("Visualizer");
    expect(spec?.shortLabel).toBe("Visualizer");
    expect(LAYOUT_MODULE_CATALOG.some((m) => /constellation/i.test(m.label))).toBe(false);
    expect(LAYOUT_STORAGE_KEY).toBe("fw_desktop_layout_v1");
    expect(LAYOUT_STORAGE_VERSION).toBe(1);
  });

  it("loads a legacy saved layout payload that references the 'orbit' module id", () => {
    const storage = createMemoryStorage();
    storage.setItem(
      LAYOUT_STORAGE_KEY,
      JSON.stringify({
        version: 1,
        preset: "Engineer",
        tiles: [
          { id: "orbit", moduleId: "orbit", colSpan: 6, rowSpan: 3, order: 0 },
          { id: "orbit-2", moduleId: "orbit", colSpan: 4, rowSpan: 2, order: 1, minimized: true },
        ],
      }),
    );
    const loaded = loadLayoutCanvasState(storage, "Default");
    expect(loaded.preset).toBe("Engineer");
    expect(loaded.tiles.map((t) => t.id)).toEqual(["orbit", "orbit-2"]);
    expect(loaded.tiles.every((t) => t.moduleId === "orbit")).toBe(true);
    expect(loaded.tiles[0]).toMatchObject({ colSpan: 6, rowSpan: 3 });
    expect(loaded.tiles[1]?.minimized).toBe(true);
  });
});
