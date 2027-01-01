// Edit mode, responsive columns and window-level pointer tracking for tile drag and resize.

import { useEffect, useRef, useState } from "react";
import {
  readViewportEffectiveColumns,
  type ActivePointerDrag,
  type ActivePointerResize,
} from "./canvasInteractionTypes";
import { computeResizeFromPointerDelta, reorderTile, resizeTile } from "./layoutCanvasState";
import type { LayoutModel } from "./useLayoutModel";

export function useCanvasInteraction(model: LayoutModel, initialEditMode: boolean) {
  const { commitState, setAnnouncement } = model;
  const [editMode, setEditMode] = useState<boolean>(initialEditMode);
  const [dragSourceId, setDragSourceId] = useState<string | null>(null);
  const [dragTargetId, setDragTargetId] = useState<string | null>(null);
  const [dragElementId, setDragElementId] = useState<string | null>(null);
  const [gridDropActive, setGridDropActive] = useState<boolean>(false);
  const [resizingTileId, setResizingTileId] = useState<string | null>(null);
  const [effectiveColumns, setEffectiveColumns] = useState<12 | 6 | 1>(() =>
    readViewportEffectiveColumns(),
  );

  const gridRef = useRef<HTMLDivElement | null>(null);
  const pointerResizeRef = useRef<ActivePointerResize | null>(null);
  const pointerDragRef = useRef<ActivePointerDrag | null>(null);
  const effectiveColumnsRef = useRef<12 | 6 | 1>(effectiveColumns);
  effectiveColumnsRef.current = effectiveColumns;

  // Track responsive grid columns matching CSS breakpoints (>960px: 12, 641-960px: 6, <=640px: 1).
  // eslint-disable-next-line no-restricted-syntax -- Subscribes to window resize, an external browser event.
  useEffect(() => {
    if (typeof window === "undefined") return undefined;
    const syncColumns = () => {
      const nextColumns = readViewportEffectiveColumns();
      if (nextColumns !== effectiveColumnsRef.current) {
        effectiveColumnsRef.current = nextColumns;
        if (pointerResizeRef.current) {
          pointerResizeRef.current = null;
          setResizingTileId(null);
        }
      }
      setEffectiveColumns(nextColumns);
    };
    syncColumns();
    window.addEventListener("resize", syncColumns);
    return () => {
      window.removeEventListener("resize", syncColumns);
    };
  }, []);

  // Global pointer listeners so pointer-drag rearrange and pointer-drag resize finish cleanly.
  // eslint-disable-next-line no-restricted-syntax -- Subscribes to window pointer events, which fire outside the canvas tree.
  useEffect(() => {
    if (typeof window === "undefined") return undefined;

    const matchesPointerId = (trackedId: number | null, eventId: unknown): boolean =>
      trackedId === null || typeof eventId !== "number" || trackedId === eventId;

    const resolveDropTargetAtPoint = (clientX: number, clientY: number): string | null => {
      if (
        typeof document === "undefined" ||
        typeof document.elementFromPoint !== "function" ||
        !Number.isFinite(clientX) ||
        !Number.isFinite(clientY)
      ) {
        return null;
      }
      const hit = document.elementFromPoint(clientX, clientY);
      const tileEl = hit?.closest?.("[data-tile-id]") as HTMLElement | null | undefined;
      if (!tileEl) return null;
      if (
        gridRef.current &&
        typeof gridRef.current.contains === "function" &&
        !gridRef.current.contains(tileEl)
      ) {
        return null;
      }
      return tileEl.getAttribute?.("data-tile-id") ?? null;
    };

    const handleWindowPointerMove = (event: PointerEvent) => {
      const activeResize = pointerResizeRef.current;
      if (activeResize && matchesPointerId(activeResize.pointerId, event.pointerId)) {
        const currentColumns = readViewportEffectiveColumns();
        if (
          currentColumns !== activeResize.gridColumns ||
          effectiveColumnsRef.current !== activeResize.gridColumns
        ) {
          pointerResizeRef.current = null;
          setResizingTileId(null);
          return;
        }
        const nextSize = computeResizeFromPointerDelta({
          moduleId: activeResize.moduleId,
          startColSpan: activeResize.startColSpan,
          startRowSpan: activeResize.startRowSpan,
          deltaX: event.clientX - activeResize.startX,
          deltaY: event.clientY - activeResize.startY,
          gridWidthPx: activeResize.gridWidthPx,
          rowUnitPx: activeResize.rowUnitPx,
          axis: activeResize.axis,
          gridColumns: activeResize.gridColumns,
        });
        commitState((prev) => ({
          ...prev,
          tiles: resizeTile(prev.tiles, activeResize.tileId, nextSize.colSpan, nextSize.rowSpan),
        }));
      }
    };

    const handleWindowPointerUp = (event: PointerEvent) => {
      const activeResize = pointerResizeRef.current;
      if (activeResize && matchesPointerId(activeResize.pointerId, event.pointerId)) {
        pointerResizeRef.current = null;
        setResizingTileId(null);
      }
      const activeDrag = pointerDragRef.current;
      if (activeDrag && matchesPointerId(activeDrag.pointerId, event.pointerId)) {
        const { sourceId, targetId } = activeDrag;
        const canHitTest =
          typeof document !== "undefined" &&
          typeof document.elementFromPoint === "function" &&
          typeof event.clientX === "number" &&
          typeof event.clientY === "number";
        const resolvedTargetId = canHitTest
          ? resolveDropTargetAtPoint(event.clientX, event.clientY)
          : targetId;
        pointerDragRef.current = null;
        setDragSourceId(null);
        setDragTargetId(null);
        if (resolvedTargetId && resolvedTargetId !== sourceId) {
          commitState(
            (prev) => ({
              ...prev,
              tiles: reorderTile(prev.tiles, sourceId, resolvedTargetId),
            }),
            `Moved ${sourceId} to position of ${resolvedTargetId}.`,
          );
        }
      }
    };

    const handleWindowPointerCancel = (event: PointerEvent) => {
      const activeResize = pointerResizeRef.current;
      if (activeResize && matchesPointerId(activeResize.pointerId, event.pointerId)) {
        pointerResizeRef.current = null;
        setResizingTileId(null);
      }
      const activeDrag = pointerDragRef.current;
      if (activeDrag && matchesPointerId(activeDrag.pointerId, event.pointerId)) {
        pointerDragRef.current = null;
        setDragSourceId(null);
        setDragTargetId(null);
      }
    };

    window.addEventListener("pointermove", handleWindowPointerMove);
    window.addEventListener("pointerup", handleWindowPointerUp);
    window.addEventListener("pointercancel", handleWindowPointerCancel);
    return () => {
      window.removeEventListener("pointermove", handleWindowPointerMove);
      window.removeEventListener("pointerup", handleWindowPointerUp);
      window.removeEventListener("pointercancel", handleWindowPointerCancel);
    };
  }, []);

  const handleToggleEditMode = () => {
    const next = !editMode;
    setEditMode(next);
    if (!next) {
      setDragSourceId(null);
      setDragTargetId(null);
      setDragElementId(null);
      setGridDropActive(false);
      setResizingTileId(null);
      pointerDragRef.current = null;
      pointerResizeRef.current = null;
    }
    setAnnouncement(next ? "Layout unlocked for editing." : "Layout locked.");
  };

  return {
    editMode,
    handleToggleEditMode,
    dragSourceId,
    setDragSourceId,
    dragTargetId,
    setDragTargetId,
    dragElementId,
    setDragElementId,
    gridDropActive,
    setGridDropActive,
    resizingTileId,
    setResizingTileId,
    effectiveColumns,
    effectiveColumnsRef,
    gridRef,
    pointerResizeRef,
    pointerDragRef,
  };
}

export type CanvasInteraction = ReturnType<typeof useCanvasInteraction>;
