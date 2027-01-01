import { isValidElement, type ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";

import {
  createMemoryStorage,
  findOne,
  invokeHandler,
  makeTwelveTileLayout,
  renderCanvas,
  restartCanvasHarness,
  tileOrderFromTree,
} from "./layoutCanvas.testHarness";
import type { DesktopLayoutCanvasProps } from "./DesktopLayoutCanvas";
import {
  LAYOUT_PRESET_IDS,
  LAYOUT_STORAGE_KEY,
  LAYOUT_STORAGE_VERSION,
  loadLayoutCanvasState,
  loadSavedLayouts,
  resetLayoutForPreset,
  SAVED_LAYOUTS_STORAGE_KEY,
  SAVED_LAYOUTS_VERSION,
  saveLayoutCanvasState,
  saveNamedLayout,
  type LayoutCanvasState,
} from "./layoutCanvasState";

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
});
