// HTML5 drag-and-drop, pointer drag, pointer resize and keyboard resize handlers for canvas tiles.

import type { DragEvent, KeyboardEvent, PointerEvent as ReactPointerEvent } from "react";
import {
  DEFAULT_ROW_UNIT_PX,
  FALLBACK_GRID_WIDTH_PX,
  readViewportEffectiveColumns,
} from "./canvasInteractionTypes";
import type { LayoutActions } from "./layoutActions";
import {
  computeResizeFromPointerDelta,
  decodeElementDragPayload,
  encodeElementDragPayload,
  LAYOUT_ELEMENT_DRAG_MIME,
  resizeTile,
  type LayoutChildElement,
  type LayoutTile,
  type ResizeAxis,
} from "./layoutCanvasState";
import type { CanvasInteraction } from "./useCanvasInteraction";
import type { LayoutModel } from "./useLayoutModel";

export function createTileGestureHandlers(
  { commitState, stateRef }: LayoutModel,
  interaction: CanvasInteraction,
  actions: LayoutActions,
) {
  const {
    editMode,
    dragSourceId,
    setDragSourceId,
    dragTargetId,
    setDragTargetId,
    dragElementId,
    setDragElementId,
    setGridDropActive,
    setResizingTileId,
    effectiveColumns,
    effectiveColumnsRef,
    gridRef,
    pointerResizeRef,
    pointerDragRef,
  } = interaction;
  const { handleDetachElement, handleMoveElementToTile, handleReorder, handleResize } = actions;

  // HTML5 Drag & Drop handlers
  const onTileDragStart = (event: DragEvent<HTMLElement>, tile: LayoutTile) => {
    if (!editMode) {
      event.preventDefault();
      return;
    }
    if (event.dataTransfer) {
      event.dataTransfer.effectAllowed = "move";
      event.dataTransfer.setData("text/plain", tile.id);
    }
    setDragSourceId(tile.id);
    setDragTargetId(null);
  };

  const onTileDragOver = (event: DragEvent<HTMLElement>, tile: LayoutTile) => {
    if (!editMode) return;
    event.preventDefault();
    if (event.dataTransfer) {
      event.dataTransfer.dropEffect = "move";
    }
    if (dragElementId) {
      if (dragTargetId !== tile.id) {
        setDragTargetId(tile.id);
      }
      return;
    }
    if (dragSourceId && dragSourceId !== tile.id && dragTargetId !== tile.id) {
      setDragTargetId(tile.id);
    }
  };

  const onTileDragLeave = (tile: LayoutTile) => {
    if (dragTargetId === tile.id) {
      setDragTargetId(null);
    }
  };

  const onTileDrop = (event: DragEvent<HTMLElement>, tile: LayoutTile) => {
    if (!editMode) return;
    event.preventDefault();
    event.stopPropagation();
    const elementFromMime = event.dataTransfer?.getData(LAYOUT_ELEMENT_DRAG_MIME) || null;
    const rawPlain = event.dataTransfer?.getData("text/plain") || null;
    const droppedElementId = dragElementId || elementFromMime || decodeElementDragPayload(rawPlain);
    if (droppedElementId) {
      setDragElementId(null);
      setDragTargetId(null);
      setGridDropActive(false);
      handleMoveElementToTile(droppedElementId, tile.id);
      return;
    }
    const fromId = dragSourceId || rawPlain || null;
    setDragSourceId(null);
    setDragTargetId(null);
    if (fromId && fromId !== tile.id) {
      handleReorder(fromId, tile.id);
    }
  };

  const onTileDragEnd = () => {
    setDragSourceId(null);
    setDragTargetId(null);
    setDragElementId(null);
    setGridDropActive(false);
  };

  const onElementDragStart = (event: DragEvent<HTMLElement>, element: LayoutChildElement) => {
    if (!editMode) {
      event.preventDefault();
      return;
    }
    event.stopPropagation();
    if (event.dataTransfer) {
      event.dataTransfer.effectAllowed = "move";
      event.dataTransfer.setData(LAYOUT_ELEMENT_DRAG_MIME, element.id);
      event.dataTransfer.setData("text/plain", encodeElementDragPayload(element.id));
    }
    setDragElementId(element.id);
    setDragSourceId(null);
    setDragTargetId(null);
  };

  const onGridDropElement = (event: DragEvent<HTMLElement>) => {
    if (!editMode) return;
    const elementFromMime = event.dataTransfer?.getData(LAYOUT_ELEMENT_DRAG_MIME) || null;
    const rawPlain = event.dataTransfer?.getData("text/plain") || null;
    const droppedElementId = dragElementId || elementFromMime || decodeElementDragPayload(rawPlain);
    if (!droppedElementId) return;
    event.preventDefault();
    setDragElementId(null);
    setDragTargetId(null);
    setGridDropActive(false);
    const target = (stateRef.current.elements ?? []).find((item) => item.id === droppedElementId);
    if (target && target.parentTileId !== null) {
      handleDetachElement(target);
    }
  };

  // Pointer drag rearrange handlers (works alongside HTML5 DnD)
  const onDragHandlePointerDown = (
    event: ReactPointerEvent<HTMLElement>,
    tile: LayoutTile,
  ) => {
    if (!editMode) return;
    if (typeof event.button === "number" && event.button !== 0) return;
    event.stopPropagation();
    pointerDragRef.current = {
      sourceId: tile.id,
      targetId: null,
      pointerId: typeof event.pointerId === "number" ? event.pointerId : null,
    };
    setDragSourceId(tile.id);
    setDragTargetId(null);
  };

  const onTilePointerEnter = (event: ReactPointerEvent<HTMLElement>, tile: LayoutTile) => {
    const active = pointerDragRef.current;
    if (!editMode || !active) return;
    if (
      active.pointerId !== null &&
      typeof event.pointerId === "number" &&
      event.pointerId !== active.pointerId
    ) {
      return;
    }
    if (active.sourceId !== tile.id) {
      active.targetId = tile.id;
      setDragTargetId(tile.id);
    }
  };

  const onTilePointerLeave = (event: ReactPointerEvent<HTMLElement>, tile: LayoutTile) => {
    const active = pointerDragRef.current;
    if (!active) return;
    if (
      active.pointerId !== null &&
      typeof event.pointerId === "number" &&
      event.pointerId !== active.pointerId
    ) {
      return;
    }
    if (active.targetId === tile.id) {
      active.targetId = null;
      setDragTargetId(null);
    }
  };

  const onTilePointerUp = (event: ReactPointerEvent<HTMLElement>, tile: LayoutTile) => {
    const active = pointerDragRef.current;
    if (!active) return;
    if (
      active.pointerId !== null &&
      typeof event.pointerId === "number" &&
      event.pointerId !== active.pointerId
    ) {
      return;
    }
    const { sourceId } = active;
    pointerDragRef.current = null;
    setDragSourceId(null);
    setDragTargetId(null);
    if (sourceId && sourceId !== tile.id) {
      handleReorder(sourceId, tile.id);
    }
  };

  // Pointer drag resize handlers
  const onResizePointerDown = (
    event: ReactPointerEvent<HTMLElement>,
    tile: LayoutTile,
    axis: ResizeAxis,
  ) => {
    if (!editMode || effectiveColumns <= 1) return;
    if (typeof event.button === "number" && event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    const gridRect = gridRef.current?.getBoundingClientRect?.();
    const gridWidthPx = gridRect && gridRect.width > 0 ? gridRect.width : FALLBACK_GRID_WIDTH_PX;
    pointerResizeRef.current = {
      tileId: tile.id,
      moduleId: tile.moduleId,
      axis,
      pointerId: typeof event.pointerId === "number" ? event.pointerId : null,
      startX: event.clientX,
      startY: event.clientY,
      startColSpan: tile.colSpan,
      startRowSpan: tile.rowSpan,
      gridWidthPx,
      gridColumns: effectiveColumns,
      rowUnitPx: DEFAULT_ROW_UNIT_PX,
    };
    setResizingTileId(tile.id);
    const target = event.currentTarget as HTMLElement & {
      setPointerCapture?: (pointerId: number) => void;
    };
    if (typeof target?.setPointerCapture === "function" && typeof event.pointerId === "number") {
      try {
        target.setPointerCapture(event.pointerId);
      } catch {
        // Synthetic or unsupported pointer capture environment.
      }
    }
  };

  const onResizePointerMove = (event: ReactPointerEvent<HTMLElement>) => {
    const active = pointerResizeRef.current;
    if (!active) return;
    if (
      active.pointerId !== null &&
      typeof event.pointerId === "number" &&
      event.pointerId !== active.pointerId
    ) {
      return;
    }
    event.stopPropagation();
    if (
      readViewportEffectiveColumns() !== active.gridColumns ||
      effectiveColumnsRef.current !== active.gridColumns
    ) {
      pointerResizeRef.current = null;
      setResizingTileId(null);
      return;
    }
    const nextSize = computeResizeFromPointerDelta({
      moduleId: active.moduleId,
      startColSpan: active.startColSpan,
      startRowSpan: active.startRowSpan,
      deltaX: event.clientX - active.startX,
      deltaY: event.clientY - active.startY,
      gridWidthPx: active.gridWidthPx,
      rowUnitPx: active.rowUnitPx,
      axis: active.axis,
      gridColumns: active.gridColumns,
    });
    commitState((prev) => ({
      ...prev,
      tiles: resizeTile(prev.tiles, active.tileId, nextSize.colSpan, nextSize.rowSpan),
    }));
  };

  const onResizePointerUp = (event: ReactPointerEvent<HTMLElement>) => {
    const active = pointerResizeRef.current;
    if (!active) return;
    if (
      active.pointerId !== null &&
      typeof event.pointerId === "number" &&
      event.pointerId !== active.pointerId
    ) {
      return;
    }
    event.stopPropagation();
    pointerResizeRef.current = null;
    setResizingTileId(null);
  };

  const onResizeKeyDown = (
    event: KeyboardEvent<HTMLElement>,
    tile: LayoutTile,
    axis: ResizeAxis,
  ) => {
    if (!editMode || effectiveColumns <= 1) return;
    const displayedColSpan = Math.min(tile.colSpan, effectiveColumns);
    if (event.key === "ArrowRight") {
      event.preventDefault();
      handleResize(tile, displayedColSpan + 1, tile.rowSpan);
    } else if (event.key === "ArrowLeft") {
      event.preventDefault();
      handleResize(tile, displayedColSpan - 1, tile.rowSpan);
    } else if (axis === "both" && event.key === "ArrowDown") {
      event.preventDefault();
      handleResize(tile, null, tile.rowSpan + 1);
    } else if (axis === "both" && event.key === "ArrowUp") {
      event.preventDefault();
      handleResize(tile, null, tile.rowSpan - 1);
    }
  };

  return {
    onTileDragStart,
    onTileDragOver,
    onTileDragLeave,
    onTileDrop,
    onTileDragEnd,
    onElementDragStart,
    onGridDropElement,
    onDragHandlePointerDown,
    onTilePointerEnter,
    onTilePointerLeave,
    onTilePointerUp,
    onResizePointerDown,
    onResizePointerMove,
    onResizePointerUp,
    onResizeKeyDown,
  };
}

export type TileGestureHandlers = ReturnType<typeof createTileGestureHandlers>;
