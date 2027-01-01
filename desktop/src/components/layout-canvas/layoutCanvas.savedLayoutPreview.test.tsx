import type { ReactElement } from "react";
import { describe, expect, it, vi } from "vitest";

import {
  createMemoryStorage,
  findOne,
  hooks,
  invokeHandler,
  renderCanvas,
  tileOrderFromTree,
} from "./layoutCanvas.testHarness";
import type { DesktopLayoutCanvasProps } from "./DesktopLayoutCanvas";
import {
  deleteNamedLayout,
  LAYOUT_STORAGE_KEY,
  resetLayoutForPreset,
  saveNamedLayout,
  type LayoutCanvasState,
} from "./layoutCanvasState";

describe("DesktopLayoutCanvas interactive behaviors", () => {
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
});
