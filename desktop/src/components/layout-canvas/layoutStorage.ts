// Validated localStorage persistence for the active layout and named saved layouts.

import {
  isLayoutModuleId,
  isLayoutPresetId,
  LAYOUT_STORAGE_KEY,
  LAYOUT_STORAGE_VERSION,
  MAX_SAVED_LAYOUT_NAME_LENGTH,
  MAX_SAVED_LAYOUTS,
  SAVED_LAYOUTS_STORAGE_KEY,
  SAVED_LAYOUTS_VERSION,
  type LayoutCanvasState,
  type LayoutChildElement,
  type LayoutPresetId,
  type LayoutTile,
  type SavedLayout,
  type StorageLike,
} from "./layoutCatalog";
import { normalizeChildElements, resetDetachedElements } from "./layoutElements";
import {
  clampColSpanForModule,
  clampRowSpanForModule,
  createPresetTiles,
  normalizeTiles,
} from "./layoutTiles";

interface SavedLayoutsCollection {
  version: number;
  layouts: SavedLayout[];
}

export function resetLayoutForPreset(
  preset: LayoutPresetId = "Default",
  elements?: readonly LayoutChildElement[],
): LayoutCanvasState {
  const safePreset: LayoutPresetId = isLayoutPresetId(preset) ? preset : "Default";
  const tiles = createPresetTiles(safePreset);
  if (elements && elements.length > 0) {
    return {
      version: LAYOUT_STORAGE_VERSION,
      preset: safePreset,
      tiles,
      elements: resetDetachedElements(elements, tiles),
    };
  }
  return {
    version: LAYOUT_STORAGE_VERSION,
    preset: safePreset,
    tiles,
  };
}

export function resolveLayoutStorage(explicit?: StorageLike | null): StorageLike | null {
  if (explicit !== undefined) return explicit;
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    // Restricted storage environment (e.g., SSR or sandboxed context).
  }
  return null;
}

export function validateLayoutCanvasState(
  raw: unknown,
  fallbackPreset: LayoutPresetId = "Default",
): LayoutCanvasState {
  const safeFallback: LayoutPresetId = isLayoutPresetId(fallbackPreset) ? fallbackPreset : "Default";
  return parseLayoutCanvasState(raw, safeFallback) ?? resetLayoutForPreset(safeFallback);
}

// The active canvas can recover from partial data. Named snapshots require a valid layout.
function parseLayoutCanvasState(raw: unknown, fallbackPreset?: LayoutPresetId): LayoutCanvasState | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return null;
  }

  const record = raw as Record<string, unknown>;
  if (record.version !== LAYOUT_STORAGE_VERSION) {
    return null;
  }

  const preset = isLayoutPresetId(record.preset) ? record.preset : fallbackPreset;
  if (!preset) return null;
  if (!Array.isArray(record.tiles)) {
    return fallbackPreset ? resetLayoutForPreset(preset) : null;
  }

  const seenIds = new Set<string>();
  const validTiles: LayoutTile[] = [];

  for (let i = 0; i < record.tiles.length; i += 1) {
    const entry = record.tiles[i];
    if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
    const item = entry as Record<string, unknown>;
    if (!isLayoutModuleId(item.moduleId)) continue;
    if (typeof item.id !== "string") continue;
    const trimmedId = item.id.trim();
    if (!trimmedId || seenIds.has(trimmedId)) continue;
    seenIds.add(trimmedId);

    const orderValue =
      typeof item.order === "number" && Number.isFinite(item.order) ? item.order : i;
    const tile: LayoutTile = {
      id: trimmedId,
      moduleId: item.moduleId,
      colSpan: clampColSpanForModule(item.moduleId, item.colSpan),
      rowSpan: clampRowSpanForModule(item.moduleId, item.rowSpan),
      order: orderValue,
      ...(item.minimized === true ? { minimized: true } : {}),
    };
    if (!fallbackPreset && (
      item.colSpan !== tile.colSpan ||
      item.rowSpan !== tile.rowSpan ||
      typeof item.order !== "number" ||
      !Number.isFinite(item.order) ||
      (item.minimized !== undefined && typeof item.minimized !== "boolean")
    )) return null;
    validTiles.push(tile);
  }

  if (!fallbackPreset && validTiles.length !== record.tiles.length) return null;
  // Recover the active canvas if every stored tile failed validation.
  if (record.tiles.length > 0 && validTiles.length === 0) {
    return resetLayoutForPreset(preset);
  }

  const normalizedTiles = normalizeTiles(validTiles);
  let validElements: LayoutChildElement[] | undefined;
  if (record.elements !== undefined) {
    if (!Array.isArray(record.elements)) {
      if (!fallbackPreset) return null;
    } else {
      const candidateElements: LayoutChildElement[] = [];
      for (const rawEl of record.elements) {
        if (!rawEl || typeof rawEl !== "object" || Array.isArray(rawEl)) {
          if (!fallbackPreset) return null;
          continue;
        }
        const item = rawEl as Record<string, unknown>;
        if (
          typeof item.id !== "string" ||
          typeof item.label !== "string" ||
          typeof item.originTileId !== "string" ||
          (item.parentTileId !== null && typeof item.parentTileId !== "string")
        ) {
          if (!fallbackPreset) return null;
          continue;
        }
        candidateElements.push({
          id: item.id,
          label: item.label,
          originTileId: item.originTileId,
          parentTileId: item.parentTileId,
          colSpan: typeof item.colSpan === "number" ? item.colSpan : undefined,
          rowSpan: typeof item.rowSpan === "number" ? item.rowSpan : undefined,
        });
      }
      const normalized = normalizeChildElements(candidateElements, normalizedTiles);
      if (normalized.length > 0) {
        validElements = normalized;
      }
    }
  }

  return {
    version: LAYOUT_STORAGE_VERSION,
    preset,
    tiles: normalizedTiles,
    ...(validElements ? { elements: validElements } : {}),
  };
}

export function loadLayoutCanvasState(
  storage?: StorageLike | null,
  fallbackPreset: LayoutPresetId = "Default",
): LayoutCanvasState {
  const store = resolveLayoutStorage(storage);
  if (!store) return resetLayoutForPreset(fallbackPreset);
  try {
    const rawText = store.getItem(LAYOUT_STORAGE_KEY);
    if (!rawText) return resetLayoutForPreset(fallbackPreset);
    const parsed: unknown = JSON.parse(rawText);
    return validateLayoutCanvasState(parsed, fallbackPreset);
  } catch {
    return resetLayoutForPreset(fallbackPreset);
  }
}

export function saveLayoutCanvasState(
  state: LayoutCanvasState,
  storage?: StorageLike | null,
): boolean {
  const store = resolveLayoutStorage(storage);
  if (!store) return false;
  try {
    const validated = validateLayoutCanvasState(state, state.preset);
    store.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(validated));
    return true;
  } catch {
    return false;
  }
}

export function loadSavedLayouts(storage?: StorageLike | null): SavedLayout[] {
  const store = resolveLayoutStorage(storage);
  if (!store) return [];
  try {
    return readSavedLayouts(store);
  } catch {
    return [];
  }
}

function readSavedLayouts(store: StorageLike): SavedLayout[] {
  const raw = store.getItem(SAVED_LAYOUTS_STORAGE_KEY);
  try {
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return [];
    const collection = parsed as Partial<SavedLayoutsCollection>;
    if (collection.version !== SAVED_LAYOUTS_VERSION || !Array.isArray(collection.layouts)) return [];
    const layouts: SavedLayout[] = [];
    const names = new Set<string>();
    for (const entry of collection.layouts) {
      if (!entry || typeof entry !== "object") continue;
      const name = typeof entry.name === "string" ? entry.name.trim() : "";
      if (!name || name.length > MAX_SAVED_LAYOUT_NAME_LENGTH || names.has(name.toLocaleLowerCase())) continue;
      const state = parseLayoutCanvasState(entry.state);
      if (!state) continue;
      layouts.push({ name, state });
      names.add(name.toLocaleLowerCase());
      if (layouts.length === MAX_SAVED_LAYOUTS) break;
    }
    return layouts;
  } catch {
    return [];
  }
}

export function saveNamedLayout(
  name: string,
  state: LayoutCanvasState,
  storage?: StorageLike | null,
): { status: "saved"; layouts: SavedLayout[] } | { status: "invalid-name" | "limit" | "storage-error" } {
  const cleanName = name.trim();
  if (!cleanName || cleanName.length > MAX_SAVED_LAYOUT_NAME_LENGTH) return { status: "invalid-name" };
  const store = resolveLayoutStorage(storage);
  if (!store) return { status: "storage-error" };
  try {
    const next = readSavedLayouts(store);
    const existing = next.findIndex((item) => item.name.toLocaleLowerCase() === cleanName.toLocaleLowerCase());
    if (existing < 0 && next.length >= MAX_SAVED_LAYOUTS) return { status: "limit" };
    const snapshot = validateLayoutCanvasState(state, state.preset);
    if (existing >= 0) next[existing] = { name: cleanName, state: snapshot };
    else next.push({ name: cleanName, state: snapshot });
    store.setItem(SAVED_LAYOUTS_STORAGE_KEY, JSON.stringify({ version: SAVED_LAYOUTS_VERSION, layouts: next }));
    return { status: "saved", layouts: next };
  } catch {
    return { status: "storage-error" };
  }
}

export function deleteNamedLayout(name: string, storage?: StorageLike | null): SavedLayout[] | null {
  const store = resolveLayoutStorage(storage);
  if (!store) return null;
  try {
    const key = name.trim().toLocaleLowerCase();
    const next = readSavedLayouts(store).filter((item) => item.name.toLocaleLowerCase() !== key);
    store.setItem(SAVED_LAYOUTS_STORAGE_KEY, JSON.stringify({ version: SAVED_LAYOUTS_VERSION, layouts: next }));
    return next;
  } catch {
    return null;
  }
}
