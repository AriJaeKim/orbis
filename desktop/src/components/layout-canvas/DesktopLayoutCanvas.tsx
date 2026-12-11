import {
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type DragEvent,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import {
  DETACHED_ELEMENT_DEFAULT_COL_SPAN,
  DETACHED_ELEMENT_DEFAULT_ROW_SPAN,
  GRID_COLUMNS,
  LAYOUT_ELEMENT_DRAG_MIME,
  LAYOUT_MODULE_CATEGORIES,
  LAYOUT_PRESET_IDS,
  LAYOUT_PRESET_META,
  MAX_COL_SPAN,
  MAX_ROW_SPAN,
  MAX_SAVED_LAYOUTS,
  MIN_COL_SPAN,
  MIN_ROW_SPAN,
  QUICK_COL_CHIPS,
  addTileAt,
  computeResizeFromPointerDelta,
  decodeElementDragPayload,
  detachElementToGrid,
  encodeElementDragPayload,
  filterModuleCatalog,
  getEffectiveGridColumns,
  getModuleSpec,
  loadLayoutCanvasState,
  loadSavedLayouts,
  moveElementToContainer,
  moveTileToIndex,
  normalizeChildElements,
  removeTile,
  reorderTile,
  resetDetachedElements,
  resetLayoutForPreset,
  resizeTile,
  resolveLayoutStorage,
  returnElementToOrigin,
  saveLayoutCanvasState,
  saveNamedLayout,
  deleteNamedLayout,
  toggleTileMinimized,
  type LayoutCanvasState,
  type LayoutChildElement,
  type LayoutModuleCategory,
  type LayoutModuleId,
  type LayoutModuleSpec,
  type LayoutPresetId,
  type LayoutTile,
  type SavedLayout,
  type ResizeAxis,
  type StorageLike,
} from "./layoutCanvasState";
import { PUBLIC_BRAND_TITLE } from "../../releaseUx";
import "./layout-canvas.css";

const DEFAULT_ROW_UNIT_PX = 120;
const FALLBACK_GRID_WIDTH_PX = 960;

export interface DesktopLayoutCanvasProps {
  /** Optional custom renderer for each module tile body. */
  renderModule?: (tile: LayoutTile, spec: LayoutModuleSpec) => ReactNode;
  /** Optional nested elements inside container tiles that can be dragged out to other tiles or onto the main grid. */
  initialElements?: readonly LayoutChildElement[];
  /** Optional custom renderer for a nested or detached child element. */
  renderElement?: (element: LayoutChildElement) => ReactNode;
  /** Optional storage adapter (defaults to globalThis.localStorage when available). */
  storage?: StorageLike | null;
  /** Fallback preset when storage is empty or corrupt. Defaults to "Default". */
  initialPreset?: LayoutPresetId;
  /** Initial Edit Layout unlocked state. Defaults to false (locked). */
  initialEditMode?: boolean;
  /** Called whenever layout state changes (reorder, resize, add, remove, minimize, preset reset). */
  onLayoutChange?: (nextState: LayoutCanvasState) => void;
  /** Optional extra CSS class on the canvas root. */
  className?: string;
}

interface ActivePointerResize {
  tileId: string;
  moduleId: LayoutModuleId;
  axis: ResizeAxis;
  pointerId: number | null;
  startX: number;
  startY: number;
  startColSpan: number;
  startRowSpan: number;
  gridWidthPx: number;
  gridColumns: number;
  rowUnitPx: number;
}

interface ActivePointerDrag {
  sourceId: string;
  targetId: string | null;
  pointerId: number | null;
}

function readViewportEffectiveColumns(): 12 | 6 | 1 {
  if (typeof window !== "undefined" && typeof window.innerWidth === "number") {
    return getEffectiveGridColumns(window.innerWidth);
  }
  return GRID_COLUMNS;
}

function cloneLayoutCanvasState(state: LayoutCanvasState): LayoutCanvasState {
  return {
    version: state.version,
    preset: state.preset,
    tiles: state.tiles.map((tile) => ({ ...tile })),
    ...(state.elements && state.elements.length > 0
      ? { elements: state.elements.map((el) => ({ ...el })) }
      : {}),
  };
}

function DefaultModuleBody({ tile, spec }: { tile: LayoutTile; spec: LayoutModuleSpec }) {
  return (
    <div className="lc-default-module" data-module-body={tile.moduleId}>
      <p className="lc-default-module-desc">{spec.description}</p>
      <div className="lc-default-module-meta">
        <span className="lc-meta-pill">{spec.category}</span>
        <span className="lc-meta-pill">
          {tile.colSpan}/12 cols · {tile.rowSpan} {tile.rowSpan === 1 ? "row" : "rows"}
        </span>
      </div>
    </div>
  );
}

export function DesktopLayoutCanvas(props: DesktopLayoutCanvasProps) {
  const {
    renderModule,
    initialElements,
    renderElement,
    storage,
    initialPreset = "Default",
    initialEditMode = false,
    onLayoutChange,
    className = "",
  } = props;

  const [layoutState, setLayoutState] = useState<LayoutCanvasState>(() => {
    const loaded = loadLayoutCanvasState(storage, initialPreset);
    if (!loaded.elements && initialElements && initialElements.length > 0) {
      return {
        ...loaded,
        elements: normalizeChildElements(initialElements, loaded.tiles),
      };
    }
    return loaded;
  });
  const [savedLayouts, setSavedLayouts] = useState<SavedLayout[]>(() => loadSavedLayouts(storage));
  const [savedLayoutName, setSavedLayoutName] = useState("");
  const [selectedSavedLayout, setSelectedSavedLayout] = useState("");
  const [previewedSavedLayoutName, setPreviewedSavedLayoutName] = useState<string | null>(null);
  const [editMode, setEditMode] = useState<boolean>(initialEditMode);
  const [pickerOpen, setPickerOpen] = useState<boolean>(false);
  const [insertSlotIndex, setInsertSlotIndex] = useState<number | null>(null);
  const [searchQuery, setSearchQuery] = useState<string>("");
  const [selectedCategory, setSelectedCategory] = useState<LayoutModuleCategory | "all">("all");
  const [dragSourceId, setDragSourceId] = useState<string | null>(null);
  const [dragTargetId, setDragTargetId] = useState<string | null>(null);
  const [dragElementId, setDragElementId] = useState<string | null>(null);
  const [gridDropActive, setGridDropActive] = useState<boolean>(false);
  const [resizingTileId, setResizingTileId] = useState<string | null>(null);
  const [effectiveColumns, setEffectiveColumns] = useState<12 | 6 | 1>(() =>
    readViewportEffectiveColumns(),
  );
  const [announcement, setAnnouncement] = useState<string>("");
  const [storageWarning, setStorageWarning] = useState(false);

  const gridRef = useRef<HTMLDivElement | null>(null);
  const savedLayoutSelectRef = useRef<HTMLSelectElement | null>(null);
  const restoreSavedLayoutFocusRef = useRef<boolean>(false);
  const pickerRef = useRef<HTMLDivElement | null>(null);
  const pickerSearchRef = useRef<HTMLInputElement | null>(null);
  const pickerInvokerRef = useRef<HTMLButtonElement | null>(null);
  const addElementRef = useRef<HTMLButtonElement | null>(null);
  const pointerResizeRef = useRef<ActivePointerResize | null>(null);
  const pointerDragRef = useRef<ActivePointerDrag | null>(null);
  const effectiveColumnsRef = useRef<12 | 6 | 1>(effectiveColumns);
  effectiveColumnsRef.current = effectiveColumns;
  const stateRef = useRef<LayoutCanvasState>(layoutState);
  stateRef.current = layoutState;
  const lastPersistedStateRef = useRef<LayoutCanvasState>(layoutState);
  const lastNotifiedStateRef = useRef<LayoutCanvasState>(layoutState);
  const onLayoutChangeRef = useRef(onLayoutChange);
  onLayoutChangeRef.current = onLayoutChange;

  const commitState = (
    updater: (prev: LayoutCanvasState) => LayoutCanvasState,
    statusText?: string,
  ) => {
    setLayoutState((prev) => updater(prev));
    setSelectedSavedLayout("");
    setPreviewedSavedLayoutName(null);
    if (statusText) {
      setAnnouncement(statusText);
    }
  };

  // Persist layout changes and notify parent strictly after commit (StrictMode-safe).
  useEffect(() => {
    if (lastPersistedStateRef.current !== layoutState) {
      const saved = saveLayoutCanvasState(layoutState, storage);
      if (saved) lastPersistedStateRef.current = layoutState;
      setStorageWarning(!saved);
    }
    if (lastNotifiedStateRef.current !== layoutState) {
      lastNotifiedStateRef.current = layoutState;
      onLayoutChangeRef.current?.(layoutState);
    }
  }, [layoutState, storage]);

  // Track responsive grid columns matching CSS breakpoints (>960px: 12, 641-960px: 6, <=640px: 1).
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

  // Cancel any active pointer resize if effectiveColumns changes mid-drag.
  useEffect(() => {
    if (pointerResizeRef.current && pointerResizeRef.current.gridColumns !== effectiveColumns) {
      pointerResizeRef.current = null;
      setResizingTileId(null);
    }
  }, [effectiveColumns]);

  const closePicker = () => {
    setPickerOpen(false);
    setInsertSlotIndex(null);
  };

  // Move focus after the picker mounts or unmounts so keyboard users keep their place.
  useEffect(() => {
    if (!pickerOpen) {
      const invoker = pickerInvokerRef.current;
      pickerInvokerRef.current = null;
      if (invoker) {
        (invoker.isConnected ? invoker : addElementRef.current)?.focus();
      }
      return undefined;
    }
    pickerSearchRef.current?.focus();
    if (typeof document === "undefined") return undefined;
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        closePicker();
      }
    };
    const onMouseDown = (event: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(event.target as Node)) {
        closePicker();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onMouseDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onMouseDown);
    };
  }, [pickerOpen]);

  // Close saved-layout blind preview on Escape and restore focus to the layout picker on cancel.
  useEffect(() => {
    if (!previewedSavedLayoutName) {
      if (restoreSavedLayoutFocusRef.current) {
        restoreSavedLayoutFocusRef.current = false;
        savedLayoutSelectRef.current?.focus();
      }
      return undefined;
    }
    if (typeof document === "undefined") return undefined;
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && !pickerOpen) {
        event.preventDefault?.();
        restoreSavedLayoutFocusRef.current = true;
        setPreviewedSavedLayoutName(null);
        setAnnouncement("Canceled saved layout preview.");
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [previewedSavedLayoutName, pickerOpen]);

  // Global pointer listeners so pointer-drag rearrange and pointer-drag resize finish cleanly.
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

  const handleSaveNamedLayout = () => {
    const result = saveNamedLayout(savedLayoutName, stateRef.current, storage);
    if (result.status === "storage-error") {
      setStorageWarning(true);
      setAnnouncement("Could not save the named layout to local storage.");
      return;
    }
    if (result.status !== "saved") {
      setAnnouncement(result.status === "limit"
        ? `You can keep up to ${MAX_SAVED_LAYOUTS} saved layouts.`
        : "Enter a valid layout name.");
      return;
    }
    const name = savedLayoutName.trim();
    setStorageWarning(lastPersistedStateRef.current !== stateRef.current);
    setSavedLayouts(result.layouts);
    setPreviewedSavedLayoutName(null);
    setSelectedSavedLayout(name);
    setSavedLayoutName("");
    setAnnouncement(`Saved ${name} layout.`);
  };

  const previewedSavedLayout = previewedSavedLayoutName
    ? (savedLayouts.find((item) => item.name === previewedSavedLayoutName) ?? null)
    : null;
  const activeSavedLayoutTarget = previewedSavedLayoutName ?? selectedSavedLayout;

  const handleApplySavedLayoutPreview = () => {
    if (!previewedSavedLayoutName) return;
    const store = resolveLayoutStorage(storage);
    const latestLayouts = store ? loadSavedLayouts(storage) : savedLayouts;
    const target = latestLayouts.find((item) => item.name === previewedSavedLayoutName) ?? null;
    if (store) {
      setSavedLayouts(latestLayouts);
    }
    if (!target) {
      if (
        selectedSavedLayout === previewedSavedLayoutName ||
        (selectedSavedLayout && !latestLayouts.some((item) => item.name === selectedSavedLayout))
      ) {
        setSelectedSavedLayout("");
      }
      restoreSavedLayoutFocusRef.current = true;
      setPreviewedSavedLayoutName(null);
      setAnnouncement(`Saved layout ${previewedSavedLayoutName} is no longer available.`);
      return;
    }
    const nextState = cloneLayoutCanvasState(target.state);
    restoreSavedLayoutFocusRef.current = false;
    commitState(() => nextState, `Applied ${target.name} layout.`);
    setSelectedSavedLayout(target.name);
  };

  const handleCancelSavedLayoutPreview = () => {
    if (!previewedSavedLayoutName) return;
    restoreSavedLayoutFocusRef.current = true;
    setPreviewedSavedLayoutName(null);
    setAnnouncement("Canceled saved layout preview.");
  };

  const handleDeleteNamedLayout = () => {
    const targetName = activeSavedLayoutTarget;
    if (!targetName) return;
    const next = deleteNamedLayout(targetName, storage);
    if (!next) {
      setStorageWarning(true);
      setAnnouncement("Could not delete the named layout from local storage.");
      return;
    }
    setStorageWarning(lastPersistedStateRef.current !== stateRef.current);
    setSavedLayouts(next);
    if (previewedSavedLayoutName === targetName) {
      setPreviewedSavedLayoutName(null);
    }
    if (selectedSavedLayout === targetName) {
      setSelectedSavedLayout("");
    }
    setAnnouncement(`Deleted ${targetName} layout.`);
  };

  const handleOpenPickerAt = (slotIndex: number | null, invoker: HTMLButtonElement) => {
    pickerInvokerRef.current = invoker;
    setInsertSlotIndex(slotIndex);
    setSearchQuery("");
    setSelectedCategory("all");
    setPickerOpen(true);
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

  const filteredModules = filterModuleCatalog(searchQuery, selectedCategory);
  const activeCounts = layoutState.tiles.reduce<Record<string, number>>((acc, tile) => {
    acc[tile.moduleId] = (acc[tile.moduleId] ?? 0) + 1;
    return acc;
  }, {});

  const childElements = layoutState.elements ?? [];
  const detachedElements = childElements.filter((el) => el.parentTileId === null);
  const hasMovedElements = childElements.some((el) => el.parentTileId !== el.originTileId);
  const tileIdSet = new Set(layoutState.tiles.map((tile) => tile.id));

  const resolvedSlotLabel =
    insertSlotIndex === null
      ? `End of canvas (Position #${layoutState.tiles.length + 1})`
      : `Position #${insertSlotIndex + 1}`;

  return (
    <section
      className={`lc-root${editMode ? " is-editing" : ""}${className ? ` ${className}` : ""}`}
      aria-label="Desktop modular layout canvas"
      data-edit-mode={editMode ? "true" : "false"}
      data-preset={layoutState.preset}
    >
      <div className="lc-toolbar" role="toolbar" aria-label="Layout canvas controls">
        <div className="lc-toolbar-group lc-presets" role="group" aria-label="Layout presets">
          {LAYOUT_PRESET_IDS.map((presetId) => {
            const active = layoutState.preset === presetId;
            return (
              <button
                key={presetId}
                type="button"
                className={`lc-preset-btn${active ? " is-active" : ""}`}
                aria-pressed={active}
                title={LAYOUT_PRESET_META[presetId].tagline}
                data-preset-btn={presetId}
                onClick={() => handleSelectPreset(presetId)}
              >
                {presetId}
              </button>
            );
          })}
        </div>

        <div className="lc-toolbar-group lc-toolbar-actions">
          <div className="lc-saved-layouts" role="group" aria-label="Saved layouts">
            <input
              type="text"
              aria-label="Saved layout name"
              placeholder="Name this layout"
              maxLength={40}
              value={savedLayoutName}
              onChange={(event) => setSavedLayoutName(event.target.value)}
            />
            <button type="button" className="lc-btn" data-testid="save-named-layout" onClick={handleSaveNamedLayout}>
              Save Layout
            </button>
            <select
              ref={savedLayoutSelectRef}
              aria-label="Saved dashboard layout"
              value={activeSavedLayoutTarget}
              onChange={(event) => {
                const name = event.target.value;
                if (!name) {
                  setPreviewedSavedLayoutName(null);
                  setSelectedSavedLayout("");
                  return;
                }
                const selected = savedLayouts.find((item) => item.name === name);
                if (!selected) return;
                setPreviewedSavedLayoutName(selected.name);
                const tileCount = selected.state.tiles.length;
                setAnnouncement(
                  `Previewing ${selected.name} layout (${tileCount} ${tileCount === 1 ? "tile" : "tiles"}). Apply to switch or Cancel to keep current layout.`,
                );
              }}
              onKeyDown={(event) => {
                if (event.key === "Escape" && previewedSavedLayoutName) {
                  event.preventDefault();
                  handleCancelSavedLayoutPreview();
                }
              }}
            >
              <option value="">Saved layouts ({savedLayouts.length})</option>
              {savedLayouts.map((item) => <option key={item.name} value={item.name}>{item.name}</option>)}
            </select>
            <button type="button" className="lc-btn" data-testid="delete-named-layout" disabled={!activeSavedLayoutTarget} onClick={handleDeleteNamedLayout}>
              Delete
            </button>
          </div>
          <button
            type="button"
            className={`lc-btn lc-edit-toggle${editMode ? " is-unlocked" : ""}`}
            aria-pressed={editMode}
            data-testid="toggle-edit-layout"
            onClick={handleToggleEditMode}
          >
            <span className="lc-lock-indicator" aria-hidden="true" />
            <span>Edit Layout</span>
            <span className="lc-mode-pill">{editMode ? "Unlocked" : "Locked"}</span>
          </button>

          <div className="lc-picker-anchor" ref={pickerRef}>
            <button
              ref={addElementRef}
              type="button"
              className="lc-btn lc-add-btn"
              aria-haspopup="dialog"
              aria-expanded={pickerOpen}
              aria-controls="lc-add-element-popover"
              data-testid="add-element-btn"
              onClick={(event) => {
                if (pickerOpen) {
                  closePicker();
                } else {
                  handleOpenPickerAt(null, event.currentTarget);
                }
              }}
            >
              + Add Element
            </button>

            {pickerOpen && (
              <div
                id="lc-add-element-popover"
                className="lc-picker-popover"
                role="dialog"
                aria-label="Add module to canvas"
                data-testid="add-element-popover"
                data-insert-slot={insertSlotIndex ?? layoutState.tiles.length}
              >
                <div className="lc-picker-head">
                  <div className="lc-picker-title-row">
                    <strong className="lc-picker-title">Add Module</strong>
                    <button
                      type="button"
                      className="lc-picker-close"
                      aria-label="Close module picker"
                      onClick={closePicker}
                    >
                      Close
                    </button>
                  </div>
                  <div className="lc-picker-slot-note" data-testid="picker-slot-note">
                    Inserting at: <strong>{resolvedSlotLabel}</strong>
                  </div>
                  <input
                    ref={pickerSearchRef}
                    type="search"
                    className="lc-picker-search"
                    placeholder="Search modules..."
                    aria-label="Search modules"
                    value={searchQuery}
                    onChange={(event) => setSearchQuery(event.target.value)}
                  />
                  <div className="lc-picker-cats" role="group" aria-label="Filter modules by category">
                    <button
                      type="button"
                      className={`lc-cat-chip${selectedCategory === "all" ? " is-active" : ""}`}
                      aria-pressed={selectedCategory === "all"}
                      onClick={() => setSelectedCategory("all")}
                    >
                      All
                    </button>
                    {LAYOUT_MODULE_CATEGORIES.map((cat) => (
                      <button
                        key={cat.id}
                        type="button"
                        className={`lc-cat-chip${selectedCategory === cat.id ? " is-active" : ""}`}
                        aria-pressed={selectedCategory === cat.id}
                        onClick={() => setSelectedCategory(cat.id)}
                      >
                        {cat.label}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="lc-picker-list" role="list">
                  {filteredModules.length === 0 ? (
                    <div className="lc-picker-empty">No modules match "{searchQuery}".</div>
                  ) : (
                    filteredModules.map((spec) => {
                      const count = activeCounts[spec.id] ?? 0;
                      return (
                        <div key={spec.id} role="listitem">
                          <button
                            type="button"
                            className="lc-picker-item"
                            data-pick-module={spec.id}
                            onClick={() => handleInsertModule(spec.id)}
                          >
                            <span className="lc-picker-item-main">
                              <span className="lc-picker-item-title">{spec.label}</span>
                              <span className="lc-picker-item-desc">{spec.description}</span>
                            </span>
                            <span className="lc-picker-item-meta">
                              <span className="lc-meta-pill">{spec.defaultColSpan}/12</span>
                              {count > 0 && (
                                <span className="lc-meta-pill is-on-canvas">
                                  On canvas ({count})
                                </span>
                              )}
                            </span>
                          </button>
                        </div>
                      );
                    })
                  )}
                </div>
              </div>
            )}
          </div>

          {hasMovedElements && (
            <button
              type="button"
              className="lc-btn"
              data-testid="reset-elements-btn"
              onClick={handleResetAllElements}
            >
              Return All Elements
            </button>
          )}

          <button
            type="button"
            className="lc-btn lc-reset-btn"
            data-testid="reset-preset-btn"
            onClick={handleResetPreset}
          >
            Reset Preset
          </button>
        </div>
      </div>

      <div className="sr-only" aria-live="polite" data-testid="layout-live-region">
        {announcement}
      </div>
      {storageWarning && (
        <div className="banner warn" role="alert">
          {lastPersistedStateRef.current !== layoutState
            ? "Layout changes could not be saved and are available only for this session."
            : "A layout change could not be written to local storage."}
        </div>
      )}

      {previewedSavedLayout && (
        <div
          className="lc-layout-preview"
          role="region"
          aria-label={`Preview of saved layout ${previewedSavedLayout.name}`}
          data-testid="saved-layout-preview"
          data-preview-layout={previewedSavedLayout.name}
          data-preview-columns={effectiveColumns}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              handleCancelSavedLayoutPreview();
            }
          }}
        >
          <div className="lc-layout-preview-head">
            <div className="lc-layout-preview-meta">
              <strong className="lc-layout-preview-title">
                Preview: {previewedSavedLayout.name}
              </strong>
              <span className="lc-meta-pill">{previewedSavedLayout.state.preset}</span>
              <span className="lc-meta-pill">
                {previewedSavedLayout.state.tiles.length}{" "}
                {previewedSavedLayout.state.tiles.length === 1 ? "tile" : "tiles"}
              </span>
              <span className="lc-layout-preview-note">
                Live dashboard unchanged until applied
              </span>
            </div>
            <div className="lc-layout-preview-actions">
              <button
                type="button"
                className="lc-btn lc-preview-apply-btn"
                data-testid="apply-saved-layout-preview"
                onClick={handleApplySavedLayoutPreview}
              >
                Apply
              </button>
              <button
                type="button"
                className="lc-btn lc-preview-cancel-btn"
                data-testid="cancel-saved-layout-preview"
                onClick={handleCancelSavedLayoutPreview}
              >
                Cancel
              </button>
            </div>
          </div>

          {previewedSavedLayout.state.tiles.length === 0 ? (
            <div className="lc-layout-preview-empty" data-testid="saved-layout-preview-empty">
              Empty canvas ({previewedSavedLayout.state.preset} preset)
            </div>
          ) : (
            <div
              className="lc-layout-preview-grid"
              data-testid="saved-layout-preview-grid"
              style={{
                gridTemplateColumns: `repeat(${effectiveColumns}, minmax(0, 1fr))`,
              }}
            >
              {previewedSavedLayout.state.tiles.map((tile, index) => {
                const spec = getModuleSpec(tile.moduleId);
                const minimized = tile.minimized === true;
                const previewColSpan = Math.min(tile.colSpan, effectiveColumns);
                const previewRowSpan = minimized ? 1 : tile.rowSpan;
                const previewTileStyle: CSSProperties & {
                  "--lc-preview-col-span"?: number;
                  "--lc-preview-row-span"?: number;
                } = {
                  gridColumn: effectiveColumns === 1 ? "1 / -1" : `span ${previewColSpan}`,
                  gridRow: effectiveColumns === 1 ? "auto" : `span ${previewRowSpan}`,
                  "--lc-preview-col-span": tile.colSpan,
                  "--lc-preview-row-span": previewRowSpan,
                };
                return (
                  <div
                    key={tile.id}
                    className={`lc-layout-preview-tile${minimized ? " is-minimized" : ""}`}
                    style={previewTileStyle}
                    data-preview-tile-id={tile.id}
                    data-preview-module-id={tile.moduleId}
                    data-preview-col-span={tile.colSpan}
                    data-preview-row-span={tile.rowSpan}
                    data-preview-order={index}
                    data-preview-minimized={minimized ? "true" : "false"}
                  >
                    <span className="lc-layout-preview-tile-name">{spec.label}</span>
                    <span className="lc-layout-preview-tile-geo">
                      {tile.colSpan}×{tile.rowSpan}
                      {minimized ? " · Minimized" : ""}
                    </span>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      {layoutState.tiles.length === 0 ? (
        <div className="lc-empty-state" data-testid="layout-empty-state">
          <p className="lc-empty-title">No modules on the canvas yet.</p>
          <p className="lc-empty-sub">
            Insert any {PUBLIC_BRAND_TITLE} module or restore the {layoutState.preset} preset.
          </p>
          <div className="lc-empty-actions">
            <button
              type="button"
              className="lc-btn lc-add-btn"
              data-insert-slot={0}
              onClick={(event) => handleOpenPickerAt(0, event.currentTarget)}
            >
              + Insert Here
            </button>
            <button
              type="button"
              className="lc-btn lc-reset-btn"
              onClick={handleResetPreset}
            >
              Reset Preset
            </button>
          </div>
        </div>
      ) : (
        <div
          ref={gridRef}
          className={`lc-grid${gridDropActive ? " is-element-drop-target" : ""}`}
          data-testid="layout-grid"
          data-tile-count={layoutState.tiles.length}
          onDragOver={(event) => {
            if (!editMode || !dragElementId) return;
            event.preventDefault();
            if (!gridDropActive) setGridDropActive(true);
          }}
          onDragLeave={(event) => {
            if (event.currentTarget === event.target) setGridDropActive(false);
          }}
          onDrop={onGridDropElement}
        >
          {layoutState.tiles.map((tile, index) => {
            const spec = getModuleSpec(tile.moduleId);
            const minimized = tile.minimized === true;
            const bodyId = `lc-tile-body-${tile.id}`;
            const effectiveMinCol = Math.max(MIN_COL_SPAN, spec.minColSpan);
            const effectiveMaxCol = Math.min(MAX_COL_SPAN, effectiveColumns);
            const displayedColSpan = Math.min(tile.colSpan, effectiveMaxCol);
            const effectiveMinRow = Math.max(MIN_ROW_SPAN, spec.minRowSpan);
            const canResize = effectiveColumns > 1;
            const isDragging = dragSourceId === tile.id;
            const isDropTarget = dragTargetId === tile.id;
            const isResizing = resizingTileId === tile.id;

            const tileStyle: CSSProperties & {
              "--lc-col-span"?: number;
              "--lc-row-span"?: number;
            } = {
              gridColumn: `span ${tile.colSpan}`,
              gridRow: minimized ? "span 1" : `span ${tile.rowSpan}`,
              "--lc-col-span": tile.colSpan,
              "--lc-row-span": minimized ? 1 : tile.rowSpan,
            };

            return (
              <article
                key={tile.id}
                className={`lc-tile${minimized ? " is-minimized" : ""}${isDragging ? " is-dragging" : ""}${isDropTarget ? " is-drop-target" : ""}${isResizing ? " is-resizing" : ""}`}
                style={tileStyle}
                draggable={editMode}
                data-tile-id={tile.id}
                data-module-id={tile.moduleId}
                data-col-span={tile.colSpan}
                data-row-span={tile.rowSpan}
                data-order={index}
                data-minimized={minimized ? "true" : "false"}
                data-drop-target={isDropTarget ? "true" : "false"}
                onDragStart={(event) => onTileDragStart(event, tile)}
                onDragOver={(event) => onTileDragOver(event, tile)}
                onDragLeave={() => onTileDragLeave(tile)}
                onDrop={(event) => onTileDrop(event, tile)}
                onDragEnd={onTileDragEnd}
                onPointerEnter={(event) => onTilePointerEnter(event, tile)}
                onPointerLeave={(event) => onTilePointerLeave(event, tile)}
                onPointerUp={(event) => onTilePointerUp(event, tile)}
              >
                {editMode && (
                  <button
                    type="button"
                    className="lc-insert-slot lc-insert-before"
                    data-insert-slot={index}
                    aria-label={`Insert module before ${spec.label} at position ${index + 1}`}
                    onClick={(event) => {
                      event.stopPropagation();
                      handleOpenPickerAt(index, event.currentTarget);
                    }}
                  >
                    + Insert Here
                  </button>
                )}

                <header className="lc-tile-header">
                  {editMode && (
                    <span
                      className="lc-drag-grip"
                      data-drag-handle={tile.id}
                      aria-hidden="true"
                      title={`Drag to move ${spec.label}`}
                      onPointerDown={(event) => onDragHandlePointerDown(event, tile)}
                    >
                      ::
                    </span>
                  )}

                  <button
                    type="button"
                    className="lc-tile-title-btn"
                    data-testid={`tile-header-${tile.id}`}
                    aria-expanded={!minimized}
                    aria-controls={bodyId}
                    onClick={() => handleToggleMinimize(tile)}
                  >
                    <span className="lc-tile-title">{spec.label}</span>
                    {minimized ? (
                      <span className="lc-tile-min-hint">Minimized · click bar to open</span>
                    ) : (
                      <span className="lc-tile-span-badge">
                        {tile.colSpan}×{tile.rowSpan}
                      </span>
                    )}
                  </button>

                  {editMode && (
                    <button
                      type="button"
                      className="lc-remove-btn"
                      data-remove-tile={tile.id}
                      aria-label={`Remove ${spec.label}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        handleRemoveTile(tile);
                      }}
                    >
                      Remove
                    </button>
                  )}
                </header>

                {editMode && (
                  <div
                    className="lc-edit-bar"
                    aria-label={`${spec.label} layout controls`}
                    onClick={(event) => event.stopPropagation()}
                  >
                    {canResize && (
                      <div className="lc-quick-chips" role="group" aria-label={`Quick width for ${spec.label}`}>
                        {QUICK_COL_CHIPS.map((chip) => {
                          const disabled =
                            chip.colSpan < effectiveMinCol || chip.colSpan > effectiveMaxCol;
                          const active = displayedColSpan === chip.colSpan;
                          return (
                            <button
                              key={chip.label}
                              type="button"
                              className={`lc-chip-btn${active ? " is-active" : ""}`}
                              aria-pressed={active}
                              disabled={disabled}
                              data-quick-size={`${tile.id}:${chip.label}`}
                              onClick={() => handleResize(tile, chip.colSpan, tile.rowSpan)}
                            >
                              {chip.label}
                            </button>
                          );
                        })}
                      </div>
                    )}

                    <div className="lc-a11y-controls" role="group" aria-label={`Keyboard layout controls for ${spec.label}`}>
                      <button
                        type="button"
                        className="lc-step-btn"
                        disabled={index === 0}
                        aria-label={`Move ${spec.label} Left`}
                        data-action={`move-left:${tile.id}`}
                        onClick={() => handleMoveBy(tile, -1)}
                      >
                        Move Left
                      </button>
                      <button
                        type="button"
                        className="lc-step-btn"
                        disabled={index === layoutState.tiles.length - 1}
                        aria-label={`Move ${spec.label} Right`}
                        data-action={`move-right:${tile.id}`}
                        onClick={() => handleMoveBy(tile, 1)}
                      >
                        Move Right
                      </button>
                      {canResize && (
                        <>
                          <button
                            type="button"
                            className="lc-step-btn"
                            disabled={displayedColSpan <= effectiveMinCol}
                            aria-label={`Make ${spec.label} Narrower`}
                            data-action={`narrower:${tile.id}`}
                            onClick={() => handleResize(tile, displayedColSpan - 1, tile.rowSpan)}
                          >
                            Narrower
                          </button>
                          <button
                            type="button"
                            className="lc-step-btn"
                            disabled={displayedColSpan >= effectiveMaxCol}
                            aria-label={`Make ${spec.label} Wider`}
                            data-action={`wider:${tile.id}`}
                            onClick={() => handleResize(tile, displayedColSpan + 1, tile.rowSpan)}
                          >
                            Wider
                          </button>
                          <button
                            type="button"
                            className="lc-step-btn"
                            disabled={tile.rowSpan <= effectiveMinRow}
                            aria-label={`Make ${spec.label} Shorter`}
                            data-action={`shorter:${tile.id}`}
                            onClick={() => handleResize(tile, null, tile.rowSpan - 1)}
                          >
                            Shorter
                          </button>
                          <button
                            type="button"
                            className="lc-step-btn"
                            disabled={tile.rowSpan >= MAX_ROW_SPAN}
                            aria-label={`Make ${spec.label} Taller`}
                            data-action={`taller:${tile.id}`}
                            onClick={() => handleResize(tile, null, tile.rowSpan + 1)}
                          >
                            Taller
                          </button>
                        </>
                      )}
                    </div>
                  </div>
                )}

                {!minimized && (
                  <div className="lc-tile-body" id={bodyId}>
                    {renderModule ? renderModule(tile, spec) : <DefaultModuleBody tile={tile} spec={spec} />}
                    {childElements.some((el) => el.parentTileId === tile.id) && (
                      <div className="lc-child-elements" data-tile-elements={tile.id}>
                        {childElements
                          .filter((el) => el.parentTileId === tile.id)
                          .map((el) => {
                            const movedFromOrigin = el.parentTileId !== el.originTileId;
                            const canReturn = movedFromOrigin && tileIdSet.has(el.originTileId);
                            return (
                              <div
                                key={el.id}
                                className={`lc-child-element${dragElementId === el.id ? " is-dragging" : ""}`}
                                draggable={editMode}
                                data-child-element-id={el.id}
                                data-origin-tile-id={el.originTileId}
                                data-parent-tile-id={tile.id}
                                onDragStart={(event) => onElementDragStart(event, el)}
                                onDragEnd={onTileDragEnd}
                              >
                                <div className="lc-child-element-head">
                                  <span className="lc-child-element-title">{el.label}</span>
                                  {editMode && (
                                    <div className="lc-child-element-actions">
                                      <button
                                        type="button"
                                        className="lc-step-btn"
                                        data-detach-element={el.id}
                                        onClick={() => handleDetachElement(el)}
                                      >
                                        Move to Grid
                                      </button>
                                      {canReturn && (
                                        <button
                                          type="button"
                                          className="lc-step-btn"
                                          data-return-element={el.id}
                                          onClick={() => handleReturnElement(el)}
                                        >
                                          Return
                                        </button>
                                      )}
                                    </div>
                                  )}
                                </div>
                                {renderElement && (
                                  <div className="lc-child-element-body">{renderElement(el)}</div>
                                )}
                              </div>
                            );
                          })}
                      </div>
                    )}
                  </div>
                )}

                {editMode && !minimized && canResize && (
                  <>
                    <div
                      role="separator"
                      tabIndex={0}
                      aria-orientation="vertical"
                      aria-label={`Resize ${spec.label} width`}
                      aria-valuemin={effectiveMinCol}
                      aria-valuemax={effectiveMaxCol}
                      aria-valuenow={displayedColSpan}
                      className="lc-resize-edge"
                      data-resize-handle="col"
                      data-resize-tile={tile.id}
                      onPointerDown={(event) => onResizePointerDown(event, tile, "col")}
                      onPointerMove={onResizePointerMove}
                      onPointerUp={onResizePointerUp}
                      onKeyDown={(event) => onResizeKeyDown(event, tile, "col")}
                    />
                    <div
                      role="separator"
                      tabIndex={0}
                      aria-label={`Resize ${spec.label} width and height`}
                      aria-valuemin={effectiveMinCol}
                      aria-valuemax={effectiveMaxCol}
                      aria-valuenow={displayedColSpan}
                      className="lc-resize-corner"
                      data-resize-handle="both"
                      data-resize-tile={tile.id}
                      onPointerDown={(event) => onResizePointerDown(event, tile, "both")}
                      onPointerMove={onResizePointerMove}
                      onPointerUp={onResizePointerUp}
                      onKeyDown={(event) => onResizeKeyDown(event, tile, "both")}
                    />
                  </>
                )}
              </article>
            );
          })}

          {detachedElements.map((el) => {
            const colSpan = el.colSpan ?? DETACHED_ELEMENT_DEFAULT_COL_SPAN;
            const rowSpan = el.rowSpan ?? DETACHED_ELEMENT_DEFAULT_ROW_SPAN;
            const canReturn = tileIdSet.has(el.originTileId);
            const detachedStyle: CSSProperties & {
              "--lc-col-span"?: number;
              "--lc-row-span"?: number;
            } = {
              gridColumn: `span ${colSpan}`,
              gridRow: `span ${rowSpan}`,
              "--lc-col-span": colSpan,
              "--lc-row-span": rowSpan,
            };
            return (
              <div
                key={el.id}
                className={`lc-tile lc-detached-element${dragElementId === el.id ? " is-dragging" : ""}`}
                style={detachedStyle}
                draggable={editMode}
                data-detached-element-id={el.id}
                data-origin-tile-id={el.originTileId}
                onDragStart={(event) => onElementDragStart(event, el)}
                onDragEnd={onTileDragEnd}
              >
                <header className="lc-tile-header">
                  <span className="lc-tile-title">{el.label}</span>
                  <span className="lc-meta-pill">Detached</span>
                  {canReturn && (
                    <button
                      type="button"
                      className="lc-step-btn"
                      data-return-element={el.id}
                      onClick={() => handleReturnElement(el)}
                    >
                      Return
                    </button>
                  )}
                </header>
                {renderElement && <div className="lc-tile-body">{renderElement(el)}</div>}
              </div>
            );
          })}

          {editMode && dragElementId && (
            <div
              className={`lc-grid-dropzone${gridDropActive ? " is-active" : ""}`}
              data-testid="layout-grid-dropzone"
              onDragOver={(event) => {
                event.preventDefault();
                setGridDropActive(true);
              }}
              onDragLeave={() => setGridDropActive(false)}
              onDrop={onGridDropElement}
            >
              Drop element here to place it directly on the main layout grid
            </div>
          )}

          {editMode && (
            <button
              type="button"
              className="lc-insert-slot lc-insert-end"
              data-insert-slot={layoutState.tiles.length}
              aria-label={`Insert module at end of canvas (position ${layoutState.tiles.length + 1})`}
              onClick={(event) => handleOpenPickerAt(layoutState.tiles.length, event.currentTarget)}
            >
              + Insert Here
            </button>
          )}
        </div>
      )}
    </section>
  );
}
