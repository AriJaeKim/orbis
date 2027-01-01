// Operations on child elements nested inside, moved between, or detached from container tiles.

import {
  DETACHED_ELEMENT_DEFAULT_COL_SPAN,
  DETACHED_ELEMENT_DEFAULT_ROW_SPAN,
  LAYOUT_ELEMENT_DRAG_PREFIX,
  MAX_COL_SPAN,
  MAX_ROW_SPAN,
  MIN_COL_SPAN,
  MIN_ROW_SPAN,
  type LayoutChildElement,
  type LayoutTile,
} from "./layoutCatalog";
import { clampSpan } from "./layoutTiles";

export function encodeElementDragPayload(elementId: string): string {
  return `${LAYOUT_ELEMENT_DRAG_PREFIX}${elementId}`;
}

export function decodeElementDragPayload(raw: string | null | undefined): string | null {
  if (typeof raw !== "string" || !raw.startsWith(LAYOUT_ELEMENT_DRAG_PREFIX)) return null;
  const id = raw.slice(LAYOUT_ELEMENT_DRAG_PREFIX.length).trim();
  return id.length > 0 ? id : null;
}

export function normalizeChildElements(
  elements: readonly LayoutChildElement[],
  tiles: readonly LayoutTile[],
): LayoutChildElement[] {
  const tileIds = new Set(tiles.map((tile) => tile.id));
  const seen = new Set<string>();
  const out: LayoutChildElement[] = [];
  for (const el of elements) {
    const id = typeof el.id === "string" ? el.id.trim() : "";
    const label = typeof el.label === "string" ? el.label.trim() : "";
    const originTileId = typeof el.originTileId === "string" ? el.originTileId.trim() : "";
    if (!id || !label || !originTileId || seen.has(id)) continue;
    seen.add(id);
    const parentTileId =
      el.parentTileId !== null && typeof el.parentTileId === "string" && tileIds.has(el.parentTileId)
        ? el.parentTileId
        : null;
    out.push({
      id,
      label,
      originTileId,
      parentTileId,
      colSpan: clampSpan(el.colSpan, MIN_COL_SPAN, MAX_COL_SPAN, DETACHED_ELEMENT_DEFAULT_COL_SPAN),
      rowSpan: clampSpan(el.rowSpan, MIN_ROW_SPAN, MAX_ROW_SPAN, DETACHED_ELEMENT_DEFAULT_ROW_SPAN),
    });
  }
  return out;
}

/** Detach a child element OUT of its parent container onto the main layout grid. */
export function detachElementToGrid(
  elements: readonly LayoutChildElement[],
  elementId: string,
): LayoutChildElement[] {
  let changed = false;
  const next = elements.map((el) => {
    if (el.id !== elementId) return el;
    if (el.parentTileId === null) return el;
    changed = true;
    return {
      ...el,
      parentTileId: null,
      colSpan: clampSpan(el.colSpan, MIN_COL_SPAN, MAX_COL_SPAN, DETACHED_ELEMENT_DEFAULT_COL_SPAN),
      rowSpan: clampSpan(el.rowSpan, MIN_ROW_SPAN, MAX_ROW_SPAN, DETACHED_ELEMENT_DEFAULT_ROW_SPAN),
    };
  });
  return changed ? next : elements.slice();
}

/** Move a child element into another container tile (from another container or from the main grid). */
export function moveElementToContainer(
  elements: readonly LayoutChildElement[],
  tiles: readonly LayoutTile[],
  elementId: string,
  targetTileId: string,
): LayoutChildElement[] {
  if (!tiles.some((tile) => tile.id === targetTileId)) return elements.slice();
  let changed = false;
  const next = elements.map((el) => {
    if (el.id !== elementId || el.parentTileId === targetTileId) return el;
    changed = true;
    return { ...el, parentTileId: targetTileId };
  });
  return changed ? next : elements.slice();
}

/** Cleanly return a moved or detached element back to its original parent container tile. */
export function returnElementToOrigin(
  elements: readonly LayoutChildElement[],
  tiles: readonly LayoutTile[],
  elementId: string,
): LayoutChildElement[] {
  const tileIds = new Set(tiles.map((tile) => tile.id));
  let changed = false;
  const next = elements.map((el) => {
    if (el.id !== elementId) return el;
    if (!tileIds.has(el.originTileId) || el.parentTileId === el.originTileId) return el;
    changed = true;
    return { ...el, parentTileId: el.originTileId };
  });
  return changed ? next : elements.slice();
}

/** Cleanly return all detached or reparented elements to their original parent container tiles. */
export function resetDetachedElements(
  elements: readonly LayoutChildElement[],
  tiles: readonly LayoutTile[],
): LayoutChildElement[] {
  const tileIds = new Set(tiles.map((tile) => tile.id));
  return elements.map((el) => ({
    ...el,
    parentTileId: tileIds.has(el.originTileId) ? el.originTileId : null,
  }));
}
