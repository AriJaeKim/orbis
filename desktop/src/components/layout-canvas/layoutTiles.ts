// Deterministic tile operations: span clamping, presets, ordering, resizing and responsive columns.

import {
  getModuleSpec,
  GRID_COLUMNS,
  isLayoutModuleId,
  MAX_COL_SPAN,
  MAX_ROW_SPAN,
  MIN_COL_SPAN,
  MIN_ROW_SPAN,
  type LayoutModuleId,
  type LayoutPresetId,
  type LayoutTile,
} from "./layoutCatalog";

interface PresetTileBlueprint {
  moduleId: LayoutModuleId;
  colSpan: number;
  rowSpan: number;
}

const PRESET_BLUEPRINTS: Readonly<Record<LayoutPresetId, readonly PresetTileBlueprint[]>> = {
  Default: [
    { moduleId: "composer", colSpan: 8, rowSpan: 2 },
    { moduleId: "quotas", colSpan: 4, rowSpan: 2 },
    { moduleId: "timeline", colSpan: 6, rowSpan: 2 },
    { moduleId: "orbit", colSpan: 6, rowSpan: 2 },
  ],
  Vibe: [
    { moduleId: "composer", colSpan: 8, rowSpan: 3 },
    { moduleId: "quotas", colSpan: 4, rowSpan: 2 },
    { moduleId: "maximize-token", colSpan: 4, rowSpan: 2 },
    { moduleId: "agent-brain", colSpan: 8, rowSpan: 2 },
  ],
  Engineer: [
    { moduleId: "quotas", colSpan: 4, rowSpan: 2 },
    { moduleId: "layer3-meter", colSpan: 4, rowSpan: 2 },
    { moduleId: "maximize-token", colSpan: 4, rowSpan: 2 },
    { moduleId: "gate-queue", colSpan: 4, rowSpan: 2 },
    { moduleId: "open-prs", colSpan: 4, rowSpan: 2 },
    { moduleId: "backlog", colSpan: 4, rowSpan: 2 },
    { moduleId: "timeline", colSpan: 6, rowSpan: 3 },
    { moduleId: "hooks", colSpan: 6, rowSpan: 2 },
  ],
  Complex: [
    { moduleId: "composer", colSpan: 6, rowSpan: 2 },
    { moduleId: "quotas", colSpan: 3, rowSpan: 2 },
    { moduleId: "layer3-meter", colSpan: 3, rowSpan: 2 },
    { moduleId: "orbit", colSpan: 6, rowSpan: 3 },
    { moduleId: "timeline", colSpan: 6, rowSpan: 3 },
    { moduleId: "gate-queue", colSpan: 4, rowSpan: 2 },
    { moduleId: "open-prs", colSpan: 4, rowSpan: 2 },
    { moduleId: "backlog", colSpan: 4, rowSpan: 2 },
    { moduleId: "hooks", colSpan: 6, rowSpan: 2 },
    { moduleId: "hardware-gates", colSpan: 6, rowSpan: 2 },
    { moduleId: "agent-brain", colSpan: 4, rowSpan: 2 },
    { moduleId: "maximize-token", colSpan: 4, rowSpan: 2 },
    { moduleId: "team-cloud", colSpan: 4, rowSpan: 2 },
  ],
};

export function clampSpan(value: unknown, min: number, max: number, fallback: number): number {
  const numeric = typeof value === "number" ? value : Number.NaN;
  if (!Number.isFinite(numeric)) return Math.min(max, Math.max(min, Math.round(fallback)));
  const rounded = Math.round(numeric);
  if (rounded < min) return min;
  if (rounded > max) return max;
  return rounded;
}

export function clampColSpanForModule(moduleId: LayoutModuleId, value: unknown, fallback?: number): number {
  const spec = getModuleSpec(moduleId);
  const effectiveMin = Math.max(MIN_COL_SPAN, spec.minColSpan);
  const effectiveFallback = fallback ?? spec.defaultColSpan;
  return clampSpan(value, effectiveMin, MAX_COL_SPAN, effectiveFallback);
}

export function clampRowSpanForModule(moduleId: LayoutModuleId, value: unknown, fallback?: number): number {
  const spec = getModuleSpec(moduleId);
  const effectiveMin = Math.max(MIN_ROW_SPAN, spec.minRowSpan);
  const effectiveFallback = fallback ?? spec.defaultRowSpan;
  return clampSpan(value, effectiveMin, MAX_ROW_SPAN, effectiveFallback);
}

export function normalizeTiles(tiles: readonly LayoutTile[]): LayoutTile[] {
  const sorted = tiles
    .map((tile, index) => ({ tile, index }))
    .sort((a, b) => {
      const aOrder = Number.isFinite(a.tile.order) ? a.tile.order : a.index;
      const bOrder = Number.isFinite(b.tile.order) ? b.tile.order : b.index;
      if (aOrder !== bOrder) return aOrder - bOrder;
      return a.index - b.index;
    });

  return sorted.map(({ tile }, idx) => ({
    id: tile.id,
    moduleId: tile.moduleId,
    colSpan: clampColSpanForModule(tile.moduleId, tile.colSpan),
    rowSpan: clampRowSpanForModule(tile.moduleId, tile.rowSpan),
    order: idx,
    ...(tile.minimized ? { minimized: true } : {}),
  }));
}

export function createPresetTiles(preset: LayoutPresetId): LayoutTile[] {
  const blueprint = PRESET_BLUEPRINTS[preset] ?? PRESET_BLUEPRINTS.Default;
  return blueprint.map((item, idx) => ({
    id: item.moduleId,
    moduleId: item.moduleId,
    colSpan: clampColSpanForModule(item.moduleId, item.colSpan),
    rowSpan: clampRowSpanForModule(item.moduleId, item.rowSpan),
    order: idx,
  }));
}

export function moveTileToIndex(
  tiles: readonly LayoutTile[],
  id: string,
  newIndex: number,
): LayoutTile[] {
  const ordered = normalizeTiles(tiles);
  const fromIndex = ordered.findIndex((tile) => tile.id === id);
  if (fromIndex === -1) return ordered;
  const clampedTarget = clampSpan(newIndex, 0, Math.max(0, ordered.length - 1), fromIndex);
  if (clampedTarget === fromIndex) return ordered;

  const next = ordered.slice();
  const [moved] = next.splice(fromIndex, 1);
  next.splice(clampedTarget, 0, moved);
  return next.map((tile, idx) => ({ ...tile, order: idx }));
}

export function reorderTile(
  tiles: readonly LayoutTile[],
  sourceId: string,
  targetId: string,
): LayoutTile[] {
  const ordered = normalizeTiles(tiles);
  if (sourceId === targetId) return ordered;
  const sourceIndex = ordered.findIndex((tile) => tile.id === sourceId);
  const targetIndex = ordered.findIndex((tile) => tile.id === targetId);
  if (sourceIndex === -1 || targetIndex === -1) return ordered;

  const next = ordered.slice();
  const [moved] = next.splice(sourceIndex, 1);
  next.splice(targetIndex, 0, moved);
  return next.map((tile, idx) => ({ ...tile, order: idx }));
}

export function resizeTile(
  tiles: readonly LayoutTile[],
  id: string,
  nextColSpan: number,
  nextRowSpan: number,
): LayoutTile[] {
  const ordered = normalizeTiles(tiles);
  let changed = false;
  const updated = ordered.map((tile) => {
    if (tile.id !== id) return tile;
    const clampedCol = clampColSpanForModule(tile.moduleId, nextColSpan, tile.colSpan);
    const clampedRow = clampRowSpanForModule(tile.moduleId, nextRowSpan, tile.rowSpan);
    if (clampedCol === tile.colSpan && clampedRow === tile.rowSpan) return tile;
    changed = true;
    return {
      ...tile,
      colSpan: clampedCol,
      rowSpan: clampedRow,
    };
  });
  return changed ? updated : ordered;
}

export function generateUniqueTileId(
  tiles: readonly LayoutTile[],
  moduleId: LayoutModuleId,
): string {
  const used = new Set(tiles.map((tile) => tile.id));
  if (!used.has(moduleId)) return moduleId;
  let suffix = 2;
  while (used.has(`${moduleId}-${suffix}`)) {
    suffix += 1;
  }
  return `${moduleId}-${suffix}`;
}

export function addTileAt(
  tiles: readonly LayoutTile[],
  moduleId: LayoutModuleId,
  insertIndex?: number,
): LayoutTile[] {
  const ordered = normalizeTiles(tiles);
  if (!isLayoutModuleId(moduleId)) return ordered;
  const spec = getModuleSpec(moduleId);
  const id = generateUniqueTileId(ordered, moduleId);
  const clampedIndex =
    insertIndex === undefined
      ? ordered.length
      : clampSpan(insertIndex, 0, ordered.length, ordered.length);

  const newTile: LayoutTile = {
    id,
    moduleId,
    colSpan: spec.defaultColSpan,
    rowSpan: spec.defaultRowSpan,
    order: clampedIndex,
  };

  const next = ordered.slice();
  next.splice(clampedIndex, 0, newTile);
  return next.map((tile, idx) => ({ ...tile, order: idx }));
}

export function removeTile(tiles: readonly LayoutTile[], id: string): LayoutTile[] {
  const ordered = normalizeTiles(tiles);
  const filtered = ordered.filter((tile) => tile.id !== id);
  if (filtered.length === ordered.length) return ordered;
  return filtered.map((tile, idx) => ({ ...tile, order: idx }));
}

export function toggleTileMinimized(tiles: readonly LayoutTile[], id: string): LayoutTile[] {
  const ordered = normalizeTiles(tiles);
  return ordered.map((tile) => {
    if (tile.id !== id) return tile;
    if (tile.minimized) {
      return {
        id: tile.id,
        moduleId: tile.moduleId,
        colSpan: tile.colSpan,
        rowSpan: tile.rowSpan,
        order: tile.order,
      };
    }
    return { ...tile, minimized: true };
  });
}

export type ResizeAxis = "col" | "both";

export const TABLET_BREAKPOINT_PX = 960;
export const MOBILE_BREAKPOINT_PX = 640;

export function getEffectiveGridColumns(viewportWidthPx: number): 12 | 6 | 1 {
  if (!Number.isFinite(viewportWidthPx) || viewportWidthPx <= 0) {
    return GRID_COLUMNS;
  }
  if (viewportWidthPx <= MOBILE_BREAKPOINT_PX) {
    return 1;
  }
  if (viewportWidthPx <= TABLET_BREAKPOINT_PX) {
    return 6;
  }
  return GRID_COLUMNS;
}

export interface PointerResizeParams {
  moduleId: LayoutModuleId;
  startColSpan: number;
  startRowSpan: number;
  deltaX: number;
  deltaY: number;
  gridWidthPx: number;
  rowUnitPx: number;
  axis: ResizeAxis;
  gridColumns?: number;
}

export function computeResizeFromPointerDelta(
  params: PointerResizeParams,
): { colSpan: number; rowSpan: number } {
  const {
    moduleId,
    startColSpan,
    startRowSpan,
    deltaX,
    deltaY,
    gridWidthPx,
    rowUnitPx,
    axis,
    gridColumns,
  } = params;
  const effectiveCols =
    typeof gridColumns === "number" && Number.isFinite(gridColumns) && gridColumns > 0
      ? Math.min(GRID_COLUMNS, Math.floor(gridColumns))
      : GRID_COLUMNS;
  if (effectiveCols <= 1) {
    return { colSpan: startColSpan, rowSpan: startRowSpan };
  }
  const safeGridWidth = Number.isFinite(gridWidthPx) && gridWidthPx > 0 ? gridWidthPx : 960;
  const safeRowUnit = Number.isFinite(rowUnitPx) && rowUnitPx > 0 ? rowUnitPx : 120;
  const colTrackWidth = safeGridWidth / effectiveCols;
  const deltaCols = Number.isFinite(deltaX) ? Math.round(deltaX / colTrackWidth) : 0;
  const deltaRows =
    axis === "both" && Number.isFinite(deltaY) ? Math.round(deltaY / safeRowUnit) : 0;

  const maxEffectiveCol = Math.max(getModuleSpec(moduleId).minColSpan, effectiveCols);
  const displayedStartCol = Math.min(startColSpan, maxEffectiveCol);
  const displayedNextCol = Math.min(
    clampColSpanForModule(moduleId, displayedStartCol + deltaCols, displayedStartCol),
    maxEffectiveCol,
  );

  return {
    // A height-only drag (or a return to the starting track) keeps the stored width.
    colSpan: displayedNextCol === displayedStartCol ? startColSpan : displayedNextCol,
    rowSpan: clampRowSpanForModule(moduleId, startRowSpan + deltaRows, startRowSpan),
  };
}
