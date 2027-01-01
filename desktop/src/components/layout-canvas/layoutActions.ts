// Preset, tile and child-element commands. Each one commits through the layout model.

import {
  addTileAt,
  detachElementToGrid,
  getModuleSpec,
  MAX_COL_SPAN,
  MAX_ROW_SPAN,
  MIN_COL_SPAN,
  MIN_ROW_SPAN,
  moveElementToContainer,
  moveTileToIndex,
  normalizeChildElements,
  removeTile,
  reorderTile,
  resetDetachedElements,
  resetLayoutForPreset,
  resizeTile,
  returnElementToOrigin,
  toggleTileMinimized,
  type LayoutChildElement,
  type LayoutModuleId,
  type LayoutPresetId,
  type LayoutTile,
} from "./layoutCanvasState";
import type { LayoutModel } from "./useLayoutModel";
import type { ModulePickerState } from "./useModulePicker";

export function createLayoutActions(
  { commitState, stateRef }: LayoutModel,
  { closePicker, insertSlotIndex }: ModulePickerState,
  effectiveColumns: number,
) {
  const handleSelectPreset = (preset: LayoutPresetId) => {
    commitState(
      (prev) => resetLayoutForPreset(preset, prev.elements),
      `Switched to ${preset} preset layout.`,
    );
    closePicker();
  };

  const handleResetPreset = () => {
    const preset = stateRef.current.preset;
    commitState(
      (prev) => resetLayoutForPreset(prev.preset, prev.elements),
      `Reset ${preset} preset layout to defaults.`,
    );
    closePicker();
  };

  const handleDetachElement = (element: LayoutChildElement) => {
    commitState(
      (prev) => ({
        ...prev,
        elements: detachElementToGrid(prev.elements ?? [], element.id),
      }),
      `Moved ${element.label} onto the main grid.`,
    );
  };

  const handleMoveElementToTile = (elementId: string, targetTileId: string) => {
    const el = (stateRef.current.elements ?? []).find((item) => item.id === elementId);
    const targetTile = stateRef.current.tiles.find((tile) => tile.id === targetTileId);
    if (!el || !targetTile || el.parentTileId === targetTileId) return;
    const spec = getModuleSpec(targetTile.moduleId);
    commitState(
      (prev) => ({
        ...prev,
        elements: moveElementToContainer(prev.elements ?? [], prev.tiles, elementId, targetTileId),
      }),
      `Moved ${el.label} into ${spec.label}.`,
    );
  };

  const handleReturnElement = (element: LayoutChildElement) => {
    commitState(
      (prev) => ({
        ...prev,
        elements: returnElementToOrigin(prev.elements ?? [], prev.tiles, element.id),
      }),
      `Returned ${element.label} to its original container.`,
    );
  };

  const handleResetAllElements = () => {
    commitState(
      (prev) => ({
        ...prev,
        elements: resetDetachedElements(prev.elements ?? [], prev.tiles),
      }),
      "Returned all elements to their original containers.",
    );
  };

  const handleInsertModule = (moduleId: LayoutModuleId) => {
    const spec = getModuleSpec(moduleId);
    const targetSlot = insertSlotIndex ?? stateRef.current.tiles.length;
    commitState(
      (prev) => ({
        ...prev,
        tiles: addTileAt(prev.tiles, moduleId, targetSlot),
      }),
      `Added ${spec.label} at position ${targetSlot + 1}.`,
    );
    closePicker();
  };

  const handleRemoveTile = (tile: LayoutTile) => {
    const spec = getModuleSpec(tile.moduleId);
    commitState(
      (prev) => {
        const nextTiles = removeTile(prev.tiles, tile.id);
        const nextElements = prev.elements
          ? normalizeChildElements(prev.elements, nextTiles)
          : undefined;
        return {
          ...prev,
          tiles: nextTiles,
          ...(nextElements && nextElements.length > 0 ? { elements: nextElements } : {}),
        };
      },
      `Removed ${spec.label}.`,
    );
  };

  const handleToggleMinimize = (tile: LayoutTile) => {
    const spec = getModuleSpec(tile.moduleId);
    const willMinimize = !tile.minimized;
    commitState(
      (prev) => ({
        ...prev,
        tiles: toggleTileMinimized(prev.tiles, tile.id),
      }),
      willMinimize ? `Minimized ${spec.label}.` : `Expanded ${spec.label}.`,
    );
  };

  const handleMoveBy = (tile: LayoutTile, delta: number) => {
    const spec = getModuleSpec(tile.moduleId);
    const targetIndex = Math.max(0, Math.min(stateRef.current.tiles.length - 1, tile.order + delta));
    commitState(
      (prev) => ({
        ...prev,
        tiles: moveTileToIndex(prev.tiles, tile.id, targetIndex),
      }),
      `Moved ${spec.label} to position ${targetIndex + 1}.`,
    );
  };

  const handleReorder = (sourceId: string, targetId: string) => {
    if (sourceId === targetId) return;
    commitState(
      (prev) => ({
        ...prev,
        tiles: reorderTile(prev.tiles, sourceId, targetId),
      }),
      `Reordered ${sourceId} to position of ${targetId}.`,
    );
  };

  const handleResize = (tile: LayoutTile, nextColSpan: number | null, nextRowSpan: number) => {
    if (effectiveColumns <= 1) return;
    const spec = getModuleSpec(tile.moduleId);
    const effectiveMinCol = Math.max(MIN_COL_SPAN, spec.minColSpan);
    const effectiveMaxCol = Math.min(MAX_COL_SPAN, effectiveColumns);
    const effectiveMinRow = Math.max(MIN_ROW_SPAN, spec.minRowSpan);
    const displayedColSpan = Math.min(tile.colSpan, effectiveMaxCol);
    const clampedColSpan = Math.max(
      effectiveMinCol,
      Math.min(effectiveMaxCol, nextColSpan ?? displayedColSpan),
    );
    const storedColSpan = clampedColSpan === displayedColSpan ? tile.colSpan : clampedColSpan;
    const clampedRowSpan = Math.max(effectiveMinRow, Math.min(MAX_ROW_SPAN, nextRowSpan));
    if (storedColSpan === tile.colSpan && clampedRowSpan === tile.rowSpan) return;
    commitState(
      (prev) => ({
        ...prev,
        tiles: resizeTile(prev.tiles, tile.id, storedColSpan, clampedRowSpan),
      }),
      `Resized ${spec.label} to ${clampedColSpan} columns by ${clampedRowSpan} rows.`,
    );
  };

  return {
    handleSelectPreset,
    handleResetPreset,
    handleDetachElement,
    handleMoveElementToTile,
    handleReturnElement,
    handleResetAllElements,
    handleInsertModule,
    handleRemoveTile,
    handleToggleMinimize,
    handleMoveBy,
    handleReorder,
    handleResize,
  };
}

export type LayoutActions = ReturnType<typeof createLayoutActions>;
