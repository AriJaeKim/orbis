// Shared pointer-gesture types and viewport helpers for the layout canvas.

import {
  getEffectiveGridColumns,
  GRID_COLUMNS,
  type LayoutModuleId,
  type ResizeAxis,
} from "./layoutCanvasState";

export const DEFAULT_ROW_UNIT_PX = 120;
export const FALLBACK_GRID_WIDTH_PX = 960;

export interface ActivePointerResize {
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

export interface ActivePointerDrag {
  sourceId: string;
  targetId: string | null;
  pointerId: number | null;
}

export function readViewportEffectiveColumns(): 12 | 6 | 1 {
  if (typeof window !== "undefined" && typeof window.innerWidth === "number") {
    return getEffectiveGridColumns(window.innerWidth);
  }
  return GRID_COLUMNS;
}
