import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  DesktopLayoutCanvas,
  GRID_COLUMNS,
  LAYOUT_MODULE_CATALOG,
  LAYOUT_PRESET_IDS,
  LAYOUT_STORAGE_KEY,
  LAYOUT_STORAGE_VERSION,
  SAVED_LAYOUTS_STORAGE_KEY,
  SAVED_LAYOUTS_VERSION,
  MAX_SAVED_LAYOUTS,
  loadSavedLayouts,
  MAX_COL_SPAN,
  MAX_ROW_SPAN,
  MIN_COL_SPAN,
  MIN_ROW_SPAN,
  addTileAt,
  computeResizeFromPointerDelta,
  deleteNamedLayout,
  filterModuleCatalog,
  getEffectiveGridColumns,
  loadLayoutCanvasState,
  moveTileToIndex,
  removeTile,
  reorderTile,
  resetLayoutForPreset,
  resizeTile,
  saveLayoutCanvasState,
  saveNamedLayout,
  toggleTileMinimized,
  validateLayoutCanvasState,
  type DesktopLayoutCanvasProps,
  type LayoutModuleId,
  type StorageLike,
  type LayoutCanvasState,
} from "./index";

type Cleanup = void | (() => void);
type Effect = () => Cleanup;
type StateSetter<T> = (update: T | ((previous: T) => T)) => void;

const hooks = vi.hoisted(() => ({
  state: [] as unknown[],
  refs: [] as { current: unknown }[],
  effects: [] as { deps?: readonly unknown[]; cleanup?: Cleanup }[],
  afterCommit: [] as (() => void)[],
  stateIndex: 0,
  refIndex: 0,
  effectIndex: 0,
  dirty: false,
  strictModeDoubleInvoke: false,
}));

// The desktop suite runs in Node with zero extra test dependencies. Render real
// markup while preserving stateful hooks so drag, resize, insert, minimize,
// remove, and reset flows can be exercised end-to-end.
vi.mock("react", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react")>()),
  useState<T>(initial?: T | (() => T)): [T, StateSetter<T>] {
    const slot = hooks.stateIndex++;
    if (!(slot in hooks.state)) {
      hooks.state[slot] = typeof initial === "function" ? (initial as () => T)() : initial;
    }
    const setState: StateSetter<T> = (update) => {
      const previous = hooks.state[slot] as T;
      let next: T;
      if (typeof update === "function") {
        const updater = update as (value: T) => T;
        if (hooks.strictModeDoubleInvoke) {
          updater(previous);
        }
        next = updater(previous);
      } else {
        next = update;
      }
      if (Object.is(previous, next)) return;
      hooks.state[slot] = next;
      hooks.dirty = true;
    };
    return [hooks.state[slot] as T, setState];
  },
  useRef<T>(initial: T): { current: T } {
    const slot = hooks.refIndex++;
    if (!(slot in hooks.refs)) {
      hooks.refs[slot] = { current: initial };
    }
    return hooks.refs[slot] as { current: T };
  },
  useEffect(effect: Effect, deps?: readonly unknown[]) {
    const slot = hooks.effectIndex++;
    const previous = hooks.effects[slot];
    if (
      deps &&
      previous?.deps?.length === deps.length &&
      deps.every((dep, index) => Object.is(dep, previous.deps?.[index]))
    ) {
      return;
    }
    hooks.afterCommit.push(() => {
      previous?.cleanup?.();
      hooks.effects[slot] = { deps, cleanup: effect() };
    });
  },
}));

function createMemoryStorage(): StorageLike & { store: Map<string, string>; writes: string[] } {
  const store = new Map<string, string>();
  const writes: string[] = [];
  return {
    store,
    writes,
    getItem: (key) => store.get(key) ?? null,
    setItem: (key, value) => {
      writes.push(key);
      store.set(key, value);
    },
  };
}

function restartCanvasHarness(): void {
  hooks.state.length = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.afterCommit.length = 0;
}

function makeTwelveTileLayout(preset: LayoutCanvasState["preset"], suffix: string): LayoutCanvasState {
  const modules = LAYOUT_MODULE_CATALOG;
  return {
    version: LAYOUT_STORAGE_VERSION,
    preset,
    tiles: Array.from({ length: 12 }, (_, index) => {
      const spec = modules[index % modules.length];
      return {
        id: `${spec.id}-${suffix}-${index}`,
        moduleId: spec.id,
        colSpan: spec.defaultColSpan,
        rowSpan: spec.defaultRowSpan,
        order: 11 - index,
        ...(index % 2 === 0 ? { minimized: true } : {}),
      };
    }),
  };
}

function expand(node: ReactNode): ReactElement<Record<string, unknown>>[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") {
    return expand((el.type as (p: unknown) => ReactNode)(el.props));
  }
  return [el, ...expand(el.props.children as ReactNode)];
}

function renderCanvas(
  props: DesktopLayoutCanvasProps,
  attachRefs?: (tree: ReactElement<Record<string, unknown>>[]) => void,
): { html: string; tree: ReactElement<Record<string, unknown>>[] } {
  for (let pass = 0; pass < 10; pass += 1) {
    hooks.stateIndex = 0;
    hooks.refIndex = 0;
    hooks.effectIndex = 0;
    hooks.dirty = false;
    const viewEl = DesktopLayoutCanvas(props);
    const html = renderToStaticMarkup(viewEl);
    const tree = expand(viewEl);
    attachRefs?.(tree);
    for (const effect of hooks.afterCommit.splice(0)) effect();
    if (!hooks.dirty) {
      return { html, tree };
    }
  }
  throw new Error("DesktopLayoutCanvas did not settle after flushing effects");
}

function findOne(
  tree: ReactElement<Record<string, unknown>>[],
  predicate: (el: ReactElement<Record<string, unknown>>) => boolean,
  description: string,
): ReactElement<Record<string, unknown>> {
  const match = tree.find(predicate);
  if (!match) throw new Error(`Expected element not found: ${description}`);
  return match;
}

function tileOrderFromTree(tree: ReactElement<Record<string, unknown>>[]): string[] {
  return tree
    .filter((el) => el.type === "article" && typeof el.props["data-tile-id"] === "string")
    .map((el) => el.props["data-tile-id"] as string);
}

function invokeHandler(
  el: ReactElement<Record<string, unknown>>,
  handlerName: string,
  event: Record<string, unknown> = {},
): void {
  const fn = el.props[handlerName] as ((ev: Record<string, unknown>) => void) | undefined;
  if (typeof fn !== "function") {
    throw new Error(`Handler ${handlerName} missing on <${String(el.type)}>`);
  }
  fn({
    preventDefault: () => undefined,
    stopPropagation: () => undefined,
    ...event,
  });
}

beforeEach(() => {
  hooks.state.length = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.afterCommit.length = 0;
  hooks.strictModeDoubleInvoke = false;
});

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

describe("DesktopLayoutCanvas interactive behaviors", () => {
  it.each([
    ["switching presets", "data-preset-btn", "Default"],
    ["resetting the preset", "data-testid", "reset-preset-btn"],
    ["editing a tile", "data-remove-tile", "saved-tile"],
  ])("can restore the same saved layout after %s without restarting", (_action, attribute, value) => {
    const storage = createMemoryStorage();
    const base = resetLayoutForPreset("Engineer");
    const state = { ...base, tiles: [{ ...base.tiles[0], id: "saved-tile" }] };
    saveNamedLayout("Operations", state, storage);
    const props = { storage, initialEditMode: true };
    const select = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["aria-label"] === "Saved dashboard layout", "saved layouts selector");
    const applyPreview = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["data-testid"] === "apply-saved-layout-preview", "apply saved layout preview");
    const selectLayout = { target: { value: "Operations" } };

    invokeHandler(select(renderCanvas(props).tree), "onChange", selectLayout);
    let rendered = renderCanvas(props);
    expect(select(rendered.tree).props.value).toBe("Operations");
    invokeHandler(applyPreview(rendered.tree), "onClick");
    rendered = renderCanvas(props);
    expect(select(rendered.tree).props.value).toBe("Operations");
    invokeHandler(findOne(rendered.tree, (el) => el.props[attribute] === value, value), "onClick");
    rendered = renderCanvas(props);
    expect(select(rendered.tree).props.value).toBe("");
    expect(tileOrderFromTree(rendered.tree)).not.toContain("saved-tile");

    invokeHandler(select(rendered.tree), "onChange", selectLayout);
    rendered = renderCanvas(props);
    invokeHandler(applyPreview(rendered.tree), "onClick");
    rendered = renderCanvas(props);
    expect(select(rendered.tree).props.value).toBe("Operations");
    expect(tileOrderFromTree(rendered.tree)).toEqual(["saved-tile"]);
    expect(loadLayoutCanvasState(storage)).toEqual(state);
  });

  it("warns on a failed Delete and removes the option on retry", () => {
    const storage = createMemoryStorage();
    const state = resetLayoutForPreset("Engineer");
    saveNamedLayout("Operations", state, storage);
    saveNamedLayout("Review", state, storage);
    const write = vi.spyOn(storage, "setItem");
    const select = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["aria-label"] === "Saved dashboard layout", "saved layouts selector");
    const applyPreview = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["data-testid"] === "apply-saved-layout-preview", "apply saved layout preview");
    const deleteButton = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["data-testid"] === "delete-named-layout", "delete named layout");
    let rendered = renderCanvas({ storage });
    expect(deleteButton(rendered.tree).props.disabled).toBe(true);
    invokeHandler(select(rendered.tree), "onChange", { target: { value: "Operations" } });
    rendered = renderCanvas({ storage });
    expect(deleteButton(rendered.tree).props.disabled).toBe(false);
    invokeHandler(applyPreview(rendered.tree), "onClick");
    rendered = renderCanvas({ storage });
    expect(deleteButton(rendered.tree).props.disabled).toBe(false);

    write.mockImplementationOnce(() => { throw new DOMException("Storage is full", "QuotaExceededError"); });
    invokeHandler(deleteButton(rendered.tree), "onClick");
    rendered = renderCanvas({ storage });
    expect(rendered.html).toContain('role="alert"');
    expect(rendered.html).toContain("Could not delete the named layout from local storage.");
    expect(select(rendered.tree).props.value).toBe("Operations");
    expect(loadSavedLayouts(storage)).toHaveLength(2);

    invokeHandler(deleteButton(rendered.tree), "onClick");
    rendered = renderCanvas({ storage });
    expect(rendered.html).toContain("Deleted Operations layout.");
    expect(rendered.html).not.toContain('<option value="Operations"');
    expect(rendered.html).not.toContain('role="alert"');
    expect(deleteButton(rendered.tree).props.disabled).toBe(true);
    expect(loadSavedLayouts(storage)).toEqual([{ name: "Review", state }]);
    expect(loadLayoutCanvasState(storage)).toEqual(state);
  });

  it.each(["quota", "unavailable"] as const)("announces %s storage separately from an invalid name", (failure) => {
    const storage = failure === "quota" ? createMemoryStorage() : null;
    if (storage) {
      vi.spyOn(storage, "setItem").mockImplementationOnce(() => {
        throw new DOMException("Storage is full", "QuotaExceededError");
      });
    }
    const saveButton = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["data-testid"] === "save-named-layout", "save named layout");
    invokeHandler(saveButton(renderCanvas({ storage }).tree), "onClick");
    let rendered = renderCanvas({ storage });
    expect(rendered.html).toContain("Enter a valid layout name.");
    expect(rendered.html).not.toContain('role="alert"');

    const input = findOne(rendered.tree, (el) => el.props["aria-label"] === "Saved layout name", "saved layout name");
    invokeHandler(input, "onChange", { target: { value: "Operations" } });
    invokeHandler(saveButton(renderCanvas({ storage }).tree), "onClick");
    rendered = renderCanvas({ storage });
    expect(rendered.html).toContain("Could not save the named layout to local storage.");
    expect(rendered.html).toContain('role="alert"');
    expect(rendered.html).toContain('value="Operations"');
    expect(rendered.html).not.toContain('<option value="Operations"');
  });

  it("keeps two named 12-tile layouts across preset switches and restart, restoring each by selection", () => {
    const storage = createMemoryStorage();
    const first = makeTwelveTileLayout("Engineer", "alpha");
    const second = makeTwelveTileLayout("Complex", "beta");
    expect(saveLayoutCanvasState(first, storage)).toBe(true);
    restartCanvasHarness();
    let rendered = renderCanvas({ storage });

    const nameInput = findOne(rendered.tree, (el) => el.props["aria-label"] === "Saved layout name", "saved layout name");
    invokeHandler(nameInput, "onChange", { target: { value: "Operations" } });
    rendered = renderCanvas({ storage });
    invokeHandler(findOne(rendered.tree, (el) => el.props["data-testid"] === "save-named-layout", "save named layout"), "onClick");

    expect(saveLayoutCanvasState(second, storage)).toBe(true);
    restartCanvasHarness();
    rendered = renderCanvas({ storage });
    invokeHandler(findOne(rendered.tree, (el) => el.props["aria-label"] === "Saved layout name", "saved layout name"), "onChange", { target: { value: "Release Review" } });
    rendered = renderCanvas({ storage });
    invokeHandler(findOne(rendered.tree, (el) => el.props["data-testid"] === "save-named-layout", "save named layout"), "onClick");

    for (let index = 0; index < 5; index += 1) {
      rendered = renderCanvas({ storage });
      invokeHandler(findOne(rendered.tree, (el) => el.props["data-preset-btn"] === LAYOUT_PRESET_IDS[index % LAYOUT_PRESET_IDS.length], "built-in preset"), "onClick");
      rendered = renderCanvas({ storage });
    }
    expect(loadSavedLayouts(storage).map((item) => item.name)).toEqual(["Operations", "Release Review"]);

    restartCanvasHarness();
    rendered = renderCanvas({ storage });
    for (const [name, expected] of [["Operations", first], ["Release Review", second]] as const) {
      const select = findOne(rendered.tree, (el) => el.props["aria-label"] === "Saved dashboard layout", "saved layouts selector");
      invokeHandler(select, "onChange", { target: { value: name } });
      rendered = renderCanvas({ storage });
      const applyBtn = findOne(rendered.tree, (el) => el.props["data-testid"] === "apply-saved-layout-preview", "apply saved layout preview");
      invokeHandler(applyBtn, "onClick");
      rendered = renderCanvas({ storage });
      const restored = loadLayoutCanvasState(storage);
      expect(restored.tiles).toEqual([...expected.tiles].sort((a, b) => a.order - b.order).map((tile, order) => ({ ...tile, order })));
      expect(tileOrderFromTree(rendered.tree)).toEqual(restored.tiles.map((tile) => tile.id));
    }
    expect(loadSavedLayouts(storage)).toHaveLength(2);
    expect(storage.writes.every((key) => key === LAYOUT_STORAGE_KEY || key === SAVED_LAYOUTS_STORAGE_KEY)).toBe(true);
    expect(storage.writes.filter((key) => /duty|dispatch|provider/i.test(key))).toHaveLength(0);
    expect(JSON.parse(storage.store.get(SAVED_LAYOUTS_STORAGE_KEY) ?? "{}").version).toBe(SAVED_LAYOUTS_VERSION);
  });

  it("blind-previews 5 saved layouts via keyboard/pointer with 0 active tile remounts, 0 storage writes, and 0 parent callbacks before Apply", () => {
    const storage = createMemoryStorage();
    const candidates: Array<{ name: string; state: LayoutCanvasState }> = [
      { name: "Focus", state: resetLayoutForPreset("Vibe") },
      { name: "Ops Desk", state: resetLayoutForPreset("Engineer") },
      { name: "Command", state: resetLayoutForPreset("Complex") },
      {
        name: "Compact Quotas",
        state: {
          version: LAYOUT_STORAGE_VERSION,
          preset: "Engineer",
          tiles: [
            { id: "quotas-compact", moduleId: "quotas", colSpan: 6, rowSpan: 2, order: 0 },
            { id: "hooks-compact", moduleId: "hooks", colSpan: 6, rowSpan: 1, order: 1, minimized: true },
          ],
        },
      },
      { name: "Twelve Up", state: makeTwelveTileLayout("Complex", "preview") },
    ];
    for (const entry of candidates) {
      expect(saveNamedLayout(entry.name, entry.state, storage).status).toBe("saved");
    }

    const onLayoutChange = vi.fn();
    const renderedTileRefsByPass: Array<Map<string, unknown>> = [];
    let currentPassRefs = new Map<string, unknown>();
    const renderModule = vi.fn((tile) => {
      currentPassRefs.set(tile.id, tile);
      return null;
    });
    const props: DesktopLayoutCanvasProps = { storage, onLayoutChange, renderModule };

    const gridSlotInRoot = (tree: ReturnType<typeof renderCanvas>["tree"]): number => {
      const root = findOne(tree, (el) => el.type === "section", "canvas root");
      const children = root.props.children as ReactNode[];
      return children.findIndex(
        (child) => isValidElement(child) && (child.props as Record<string, unknown>)["data-testid"] === "layout-grid",
      );
    };

    const renderWithTracking = () => {
      currentPassRefs = new Map<string, unknown>();
      const out = renderCanvas(props);
      renderedTileRefsByPass.push(currentPassRefs);
      return out;
    };

    let rendered = renderWithTracking();
    const initialOrder = tileOrderFromTree(rendered.tree);
    const initialGridSlot = gridSlotInRoot(rendered.tree);
    const initialTileRefs = renderedTileRefsByPass[0];
    const writesBeforePreviews = storage.writes.length;
    let activeTileRemounts = 0;

    // Preview all 5 saved layouts alternating pointer and keyboard interactions
    for (let index = 0; index < candidates.length; index += 1) {
      const candidate = candidates[index];
      const select = findOne(
        rendered.tree,
        (el) => el.props["aria-label"] === "Saved dashboard layout",
        "saved layouts selector",
      );
      if (index % 2 === 1) {
        invokeHandler(select, "onKeyDown", { key: "ArrowDown" });
      }
      invokeHandler(select, "onChange", { target: { value: candidate.name } });
      rendered = renderWithTracking();

      // Preview panel renders lightweight tile names & geometry for the selected saved layout
      const previewPanel = findOne(
        rendered.tree,
        (el) => el.props["data-testid"] === "saved-layout-preview",
        `saved layout preview for ${candidate.name}`,
      );
      expect(previewPanel.props["data-preview-layout"]).toBe(candidate.name);
      const previewTiles = rendered.tree.filter(
        (el) => typeof el.props["data-preview-tile-id"] === "string",
      );
      const normalizedExpected = [...candidate.state.tiles].sort((a, b) => a.order - b.order);
      expect(previewTiles.map((el) => el.props["data-preview-tile-id"])).toEqual(
        normalizedExpected.map((tile) => tile.id),
      );
      expect(previewTiles[0]?.props["data-preview-col-span"]).toBe(normalizedExpected[0].colSpan);
      expect(previewTiles[0]?.props["data-preview-row-span"]).toBe(normalizedExpected[0].rowSpan);

      // Active live dashboard grid stays at the same reconciler slot with identical tile keys & object refs (0 remounts)
      const passTileRefs = renderedTileRefsByPass[renderedTileRefsByPass.length - 1];
      const currentOrder = tileOrderFromTree(rendered.tree);
      if (
        gridSlotInRoot(rendered.tree) !== initialGridSlot ||
        currentOrder.length !== initialOrder.length ||
        currentOrder.some((id, idx) => id !== initialOrder[idx] || passTileRefs.get(id) !== initialTileRefs.get(id))
      ) {
        activeTileRemounts += 1;
      }

      // Preview must never mount previewed tiles via renderModule
      expect([...passTileRefs.keys()]).toEqual(initialOrder);
      expect(storage.writes.length).toBe(writesBeforePreviews);
      expect(onLayoutChange).toHaveBeenCalledTimes(0);
    }

    expect(activeTileRemounts).toBe(0);
    expect(storage.writes.length).toBe(writesBeforePreviews);
    expect(onLayoutChange).toHaveBeenCalledTimes(0);

    // Explicit Apply commits and persists the exact selected arrangement once, then closes preview
    const lastCandidate = candidates[candidates.length - 1];
    const applyBtn = findOne(
      rendered.tree,
      (el) => el.props["data-testid"] === "apply-saved-layout-preview",
      "apply saved layout preview",
    );
    invokeHandler(applyBtn, "onClick");
    rendered = renderWithTracking();

    expect(rendered.html).not.toContain('data-testid="saved-layout-preview"');
    const expectedNormalizedTiles = [...lastCandidate.state.tiles]
      .sort((a, b) => a.order - b.order)
      .map((tile, order) => ({ ...tile, order }));
    expect(tileOrderFromTree(rendered.tree)).toEqual(expectedNormalizedTiles.map((tile) => tile.id));
    expect(storage.writes.length).toBe(writesBeforePreviews + 1);
    expect(storage.writes[storage.writes.length - 1]).toBe(LAYOUT_STORAGE_KEY);
    expect(loadLayoutCanvasState(storage)).toEqual({
      ...lastCandidate.state,
      tiles: expectedNormalizedTiles,
    });
    expect(onLayoutChange).toHaveBeenCalledTimes(1);
    expect(onLayoutChange).toHaveBeenCalledWith({
      ...lastCandidate.state,
      tiles: expectedNormalizedTiles,
    });
  });

  it("canceling saved layout preview via Cancel button or Escape restores picker focus and preserves active layout and draft state", () => {
    const listeners = new Map<string, (event: { key: string; preventDefault?: () => void }) => void>();
    vi.stubGlobal("document", {
      addEventListener: (type: string, handler: (event: { key: string; preventDefault?: () => void }) => void) => {
        listeners.set(type, handler);
      },
      removeEventListener: (type: string) => listeners.delete(type),
    });
    try {
      const storage = createMemoryStorage();
      const altState = resetLayoutForPreset("Engineer");
      saveNamedLayout("Engineering", altState, storage);
      saveNamedLayout("Complex Ops", resetLayoutForPreset("Complex"), storage);

      const onLayoutChange = vi.fn();
      const selectControl = { focus: vi.fn() };
      const props: DesktopLayoutCanvasProps = { storage, onLayoutChange, initialEditMode: true };
      const render = () =>
        renderCanvas(props, (tree) => {
          const select = tree.find((el) => el.props["aria-label"] === "Saved dashboard layout");
          if (!select) return;
          const ref = (select as ReactElement & { ref?: { current: typeof selectControl } }).ref;
          if (ref) ref.current = selectControl;
        });

      let rendered = render();
      const initialOrder = tileOrderFromTree(rendered.tree);
      const writesBefore = storage.writes.length;

      // Enter draft text in the layout name input before previewing
      const nameInput = findOne(
        rendered.tree,
        (el) => el.props["aria-label"] === "Saved layout name",
        "saved layout name",
      );
      invokeHandler(nameInput, "onChange", { target: { value: "My Unsaved Draft" } });
      rendered = render();

      // 1. Open preview, then click Cancel
      const select = findOne(
        rendered.tree,
        (el) => el.props["aria-label"] === "Saved dashboard layout",
        "saved layouts selector",
      );
      invokeHandler(select, "onChange", { target: { value: "Engineering" } });
      rendered = render();
      expect(rendered.html).toContain('data-testid="saved-layout-preview"');

      const cancelBtn = findOne(
        rendered.tree,
        (el) => el.props["data-testid"] === "cancel-saved-layout-preview",
        "cancel saved layout preview",
      );
      invokeHandler(cancelBtn, "onClick");
      rendered = render();

      expect(rendered.html).not.toContain('data-testid="saved-layout-preview"');
      expect(selectControl.focus).toHaveBeenCalledTimes(1);
      expect(tileOrderFromTree(rendered.tree)).toEqual(initialOrder);
      expect(
        findOne(rendered.tree, (el) => el.props["aria-label"] === "Saved layout name", "saved layout name").props.value,
      ).toBe("My Unsaved Draft");
      expect(
        findOne(rendered.tree, (el) => el.props["aria-label"] === "Saved dashboard layout", "saved layouts selector")
          .props.value,
      ).toBe("");
      expect(storage.writes.length).toBe(writesBefore);
      expect(onLayoutChange).not.toHaveBeenCalled();

      // 2. Open preview again, then press Escape
      const selectAgain = findOne(
        rendered.tree,
        (el) => el.props["aria-label"] === "Saved dashboard layout",
        "saved layouts selector",
      );
      invokeHandler(selectAgain, "onChange", { target: { value: "Complex Ops" } });
      rendered = render();
      expect(rendered.html).toContain('data-testid="saved-layout-preview"');

      listeners.get("keydown")?.({ key: "Escape", preventDefault: () => undefined });
      rendered = render();

      expect(rendered.html).not.toContain('data-testid="saved-layout-preview"');
      expect(selectControl.focus).toHaveBeenCalledTimes(2);
      expect(tileOrderFromTree(rendered.tree)).toEqual(initialOrder);
      expect(
        findOne(rendered.tree, (el) => el.props["aria-label"] === "Saved layout name", "saved layout name").props.value,
      ).toBe("My Unsaved Draft");
      expect(storage.writes.length).toBe(writesBefore);
      expect(onLayoutChange).not.toHaveBeenCalled();
    } finally {
      for (const eff of hooks.effects) eff?.cleanup?.();
      vi.unstubAllGlobals();
    }
  });

  it.each(["deleted", "renamed"] as const)(
    "aborts Apply cleanly, refreshes saved layouts, and restores picker focus if another tab %s the previewed layout",
    (externalAction) => {
      const storage = createMemoryStorage();
      const opsState = resetLayoutForPreset("Engineer");
      const reviewState = resetLayoutForPreset("Complex");
      saveNamedLayout("Operations", opsState, storage);
      saveNamedLayout("Review", reviewState, storage);

      const onLayoutChange = vi.fn();
      const selectControl = { focus: vi.fn() };
      const props: DesktopLayoutCanvasProps = { storage, onLayoutChange };
      const render = () =>
        renderCanvas(props, (tree) => {
          const select = tree.find((el) => el.props["aria-label"] === "Saved dashboard layout");
          if (!select) return;
          const ref = (select as ReactElement & { ref?: { current: typeof selectControl } }).ref;
          if (ref) ref.current = selectControl;
        });

      let rendered = render();
      const initialOrder = tileOrderFromTree(rendered.tree);

      // Open preview for "Operations"
      const select = findOne(
        rendered.tree,
        (el) => el.props["aria-label"] === "Saved dashboard layout",
        "saved layouts selector",
      );
      invokeHandler(select, "onChange", { target: { value: "Operations" } });
      rendered = render();
      expect(rendered.html).toContain('data-testid="saved-layout-preview"');

      // Another tab/window deletes or renames "Operations" in storage before Apply
      deleteNamedLayout("Operations", storage);
      if (externalAction === "renamed") {
        saveNamedLayout("Operations v2", opsState, storage);
      }
      const layoutWritesBeforeApply = storage.writes.filter((key) => key === LAYOUT_STORAGE_KEY).length;

      // Clicking Apply must re-verify storage, abort commit, refresh list, and restore focus
      const applyBtn = findOne(
        rendered.tree,
        (el) => el.props["data-testid"] === "apply-saved-layout-preview",
        "apply saved layout preview",
      );
      invokeHandler(applyBtn, "onClick");
      rendered = render();

      expect(rendered.html).not.toContain('data-testid="saved-layout-preview"');
      expect(selectControl.focus).toHaveBeenCalledTimes(1);
      expect(tileOrderFromTree(rendered.tree)).toEqual(initialOrder);
      expect(storage.writes.filter((key) => key === LAYOUT_STORAGE_KEY)).toHaveLength(layoutWritesBeforeApply);
      expect(onLayoutChange).not.toHaveBeenCalled();
      expect(rendered.html).not.toContain('<option value="Operations"');
      expect(rendered.html).toContain('<option value="Review"');
      if (externalAction === "renamed") {
        expect(rendered.html).toContain('<option value="Operations v2"');
      }
      expect(rendered.html).toContain("Saved layout Operations is no longer available.");
    },
  );

  it("clones applied state so re-applying an already-active layout after clearing/re-selecting persists once with a fresh reference", () => {
    const storage = createMemoryStorage();
    const opsState = resetLayoutForPreset("Engineer");
    saveNamedLayout("Operations", opsState, storage);

    const onLayoutChange = vi.fn();
    const props: DesktopLayoutCanvasProps = { storage, onLayoutChange };
    const select = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["aria-label"] === "Saved dashboard layout", "saved layouts selector");
    const applyPreview = (tree: ReturnType<typeof renderCanvas>["tree"]) =>
      findOne(tree, (el) => el.props["data-testid"] === "apply-saved-layout-preview", "apply saved layout preview");

    let rendered = renderCanvas(props);
    const layoutWritesInitial = storage.writes.filter((key) => key === LAYOUT_STORAGE_KEY).length;

    // First apply of "Operations"
    invokeHandler(select(rendered.tree), "onChange", { target: { value: "Operations" } });
    rendered = renderCanvas(props);
    invokeHandler(applyPreview(rendered.tree), "onClick");
    rendered = renderCanvas(props);

    expect(storage.writes.filter((key) => key === LAYOUT_STORAGE_KEY)).toHaveLength(layoutWritesInitial + 1);
    expect(onLayoutChange).toHaveBeenCalledTimes(1);
    const firstAppliedState = onLayoutChange.mock.calls[0][0] as LayoutCanvasState;
    expect(firstAppliedState).toEqual(opsState);

    // Clear selection, then re-select "Operations" to open preview again
    invokeHandler(select(rendered.tree), "onChange", { target: { value: "" } });
    rendered = renderCanvas(props);
    expect(select(rendered.tree).props.value).toBe("");

    invokeHandler(select(rendered.tree), "onChange", { target: { value: "Operations" } });
    rendered = renderCanvas(props);
    expect(rendered.html).toContain('data-testid="saved-layout-preview"');
    expect(storage.writes.filter((key) => key === LAYOUT_STORAGE_KEY)).toHaveLength(layoutWritesInitial + 1);
    expect(onLayoutChange).toHaveBeenCalledTimes(1);

    // Re-applying must create a fresh state reference and perform exactly one persistence write
    invokeHandler(applyPreview(rendered.tree), "onClick");
    rendered = renderCanvas(props);

    expect(rendered.html).not.toContain('data-testid="saved-layout-preview"');
    expect(select(rendered.tree).props.value).toBe("Operations");
    expect(storage.writes.filter((key) => key === LAYOUT_STORAGE_KEY)).toHaveLength(layoutWritesInitial + 2);
    expect(onLayoutChange).toHaveBeenCalledTimes(2);
    const secondAppliedState = onLayoutChange.mock.calls[1][0] as LayoutCanvasState;
    expect(secondAppliedState).toEqual(firstAppliedState);
    expect(secondAppliedState).not.toBe(firstAppliedState);
    expect(secondAppliedState.tiles).not.toBe(firstAppliedState.tiles);
    expect(secondAppliedState.tiles[0]).not.toBe(firstAppliedState.tiles[0]);
  });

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
