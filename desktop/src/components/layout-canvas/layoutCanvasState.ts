// Pure state model, module catalog, built-in presets, deterministic grid operations,
// and validated localStorage persistence for Fleet Watch Desktop's 12-column free-layout canvas.

export const LAYOUT_STORAGE_KEY = "fw_desktop_layout_v1";
export const LAYOUT_STORAGE_VERSION = 1;
export const SAVED_LAYOUTS_STORAGE_KEY = "fw_desktop_saved_layouts_v1";
export const SAVED_LAYOUTS_VERSION = 1;
export const MAX_SAVED_LAYOUTS = 20;
export const MAX_SAVED_LAYOUT_NAME_LENGTH = 40;

export const GRID_COLUMNS = 12;
export const MIN_COL_SPAN = 3;
export const MAX_COL_SPAN = 12;
export const MIN_ROW_SPAN = 1;
export const MAX_ROW_SPAN = 6;
export const DETACHED_ELEMENT_DEFAULT_COL_SPAN = 4;
export const DETACHED_ELEMENT_DEFAULT_ROW_SPAN = 1;
export const LAYOUT_ELEMENT_DRAG_PREFIX = "element:";
export const LAYOUT_ELEMENT_DRAG_MIME = "application/x-orbis-layout-element";

export const QUICK_COL_CHIPS = [
  { label: "1/3", colSpan: 4 },
  { label: "1/2", colSpan: 6 },
  { label: "2/3", colSpan: 8 },
  { label: "Full", colSpan: 12 },
] as const;

export type LayoutModuleId =
  | "composer"
  | "quotas"
  | "orbit"
  | "timeline"
  | "gate-queue"
  | "open-prs"
  | "backlog"
  | "hooks"
  | "agent-brain"
  | "layer3-meter"
  | "hardware-gates"
  | "maximize-token"
  | "team-cloud";

export type LayoutModuleCategory = "workspace" | "quotas" | "operations" | "safety" | "team";

export type LayoutPresetId = "Default" | "Vibe" | "Engineer" | "Complex";

export const LAYOUT_PRESET_IDS: readonly LayoutPresetId[] = [
  "Default",
  "Vibe",
  "Engineer",
  "Complex",
];

export interface LayoutPresetMeta {
  id: LayoutPresetId;
  label: string;
  tagline: string;
}

export const LAYOUT_PRESET_META: Readonly<Record<LayoutPresetId, LayoutPresetMeta>> = {
  Default: {
    id: "Default",
    label: "Default",
    tagline: "Clean guided starter with composer, quotas, timeline, and orbit.",
  },
  Vibe: {
    id: "Vibe",
    label: "Vibe",
    tagline: "Streamlined builder canvas focused on prompt flow and quota headroom.",
  },
  Engineer: {
    id: "Engineer",
    label: "Engineer",
    tagline: "Bright-box telemetry alongside gate queue, open PRs, backlog, and hooks.",
  },
  Complex: {
    id: "Complex",
    label: "Complex",
    tagline: "Full pro multi-panel cockpit spanning all Fleet Watch modules.",
  },
};

export interface LayoutModuleSpec {
  id: LayoutModuleId;
  label: string;
  shortLabel: string;
  category: LayoutModuleCategory;
  description: string;
  defaultColSpan: number;
  defaultRowSpan: number;
  minColSpan: number;
  minRowSpan: number;
}

export const LAYOUT_MODULE_CATEGORIES: readonly { id: LayoutModuleCategory; label: string }[] = [
  { id: "workspace", label: "Workspace" },
  { id: "quotas", label: "Quotas" },
  { id: "operations", label: "Operations" },
  { id: "safety", label: "Safety" },
  { id: "team", label: "Team" },
];

export const LAYOUT_MODULE_CATALOG: readonly LayoutModuleSpec[] = [
  {
    id: "composer",
    label: "Prompt Composer",
    shortLabel: "Composer",
    category: "workspace",
    description: "Draft and route prompts across local and connected Fleet Watch agents.",
    defaultColSpan: 8,
    defaultRowSpan: 2,
    minColSpan: 4,
    minRowSpan: 1,
  },
  {
    id: "quotas",
    label: "Provider Quotas",
    shortLabel: "Quotas",
    category: "quotas",
    description: "Live provider session and weekly utilization bars with reset countdowns.",
    defaultColSpan: 4,
    defaultRowSpan: 2,
    minColSpan: 3,
    minRowSpan: 1,
  },
  {
    id: "orbit",
    label: "Visualizer",
    shortLabel: "Visualizer",
    category: "workspace",
    description: "Interactive fleet topology showing active nodes, routes, and live handoffs.",
    defaultColSpan: 6,
    defaultRowSpan: 3,
    minColSpan: 4,
    minRowSpan: 2,
  },
  {
    id: "timeline",
    label: "Work Timeline",
    shortLabel: "Timeline",
    category: "operations",
    description: "Agent swimlanes, prioritization board, and reset markers across time.",
    defaultColSpan: 6,
    defaultRowSpan: 3,
    minColSpan: 4,
    minRowSpan: 2,
  },
  {
    id: "gate-queue",
    label: "Gate Queue",
    shortLabel: "Gate Queue",
    category: "operations",
    description: "Verification queue state, active checks, and queued branch validations.",
    defaultColSpan: 4,
    defaultRowSpan: 2,
    minColSpan: 3,
    minRowSpan: 1,
  },
  {
    id: "open-prs",
    label: "Open PRs",
    shortLabel: "Open PRs",
    category: "operations",
    description: "Pull request review readiness, merge status, and conflict alerts.",
    defaultColSpan: 4,
    defaultRowSpan: 2,
    minColSpan: 3,
    minRowSpan: 1,
  },
  {
    id: "backlog",
    label: "Work Backlog",
    shortLabel: "Backlog",
    category: "operations",
    description: "Prioritized task queue and saved bookmarks ready for dispatch.",
    defaultColSpan: 4,
    defaultRowSpan: 2,
    minColSpan: 3,
    minRowSpan: 1,
  },
  {
    id: "hooks",
    label: "Safety Hooks",
    shortLabel: "Hooks",
    category: "safety",
    description: "Pre-tool guards, redaction hooks, and pacing protections.",
    defaultColSpan: 6,
    defaultRowSpan: 2,
    minColSpan: 4,
    minRowSpan: 1,
  },
  {
    id: "agent-brain",
    label: "Agent Brain",
    shortLabel: "Agent Brain",
    category: "workspace",
    description: "Context window pressure, auto-compact thresholds, and handoff state.",
    defaultColSpan: 6,
    defaultRowSpan: 2,
    minColSpan: 4,
    minRowSpan: 1,
  },
  {
    id: "layer3-meter",
    label: "Layer-3 Resource Meter",
    shortLabel: "Layer-3 Meter",
    category: "quotas",
    description: "Per-turn RAM, cache-hit ratio, latency, and spend receipts.",
    defaultColSpan: 4,
    defaultRowSpan: 2,
    minColSpan: 3,
    minRowSpan: 1,
  },
  {
    id: "hardware-gates",
    label: "Hardware Gates",
    shortLabel: "Hardware Gates",
    category: "safety",
    description: "RAM, CPU, disk headroom, and parallel run concurrency limits.",
    defaultColSpan: 6,
    defaultRowSpan: 2,
    minColSpan: 4,
    minRowSpan: 1,
  },
  {
    id: "maximize-token",
    label: "Maximize Token Headroom",
    shortLabel: "Maximize Token",
    category: "quotas",
    description: "Adaptive pacing levers to utilize quota smoothly before window resets.",
    defaultColSpan: 4,
    defaultRowSpan: 2,
    minColSpan: 3,
    minRowSpan: 1,
  },
  {
    id: "team-cloud",
    label: "Team & Linked Hosts",
    shortLabel: "Team Cloud",
    category: "team",
    description: "Connected local peers, linked workstations, and roster availability.",
    defaultColSpan: 6,
    defaultRowSpan: 2,
    minColSpan: 4,
    minRowSpan: 1,
  },
];

export const LAYOUT_MODULE_MAP: Readonly<Record<LayoutModuleId, LayoutModuleSpec>> =
  LAYOUT_MODULE_CATALOG.reduce(
    (acc, spec) => {
      acc[spec.id] = spec;
      return acc;
    },
    {} as Record<LayoutModuleId, LayoutModuleSpec>,
  );

export interface LayoutTile {
  id: string;
  moduleId: LayoutModuleId;
  colSpan: number;
  rowSpan: number;
  order: number;
  minimized?: boolean;
}

export interface LayoutChildElement {
  id: string;
  label: string;
  /** Original parent container tile ID so the element can cleanly return/reset. */
  originTileId: string;
  /** Current parent container tile ID, or null when detached onto the main layout grid. */
  parentTileId: string | null;
  colSpan?: number;
  rowSpan?: number;
}

export interface LayoutCanvasState {
  version: number;
  preset: LayoutPresetId;
  tiles: LayoutTile[];
  elements?: LayoutChildElement[];
}

export interface SavedLayout {
  name: string;
  state: LayoutCanvasState;
}

interface SavedLayoutsCollection {
  version: number;
  layouts: SavedLayout[];
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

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

export function isLayoutModuleId(value: unknown): value is LayoutModuleId {
  return typeof value === "string" && Object.prototype.hasOwnProperty.call(LAYOUT_MODULE_MAP, value);
}

export function isLayoutPresetId(value: unknown): value is LayoutPresetId {
  return typeof value === "string" && (LAYOUT_PRESET_IDS as readonly string[]).includes(value);
}

export function getModuleSpec(moduleId: LayoutModuleId): LayoutModuleSpec {
  return LAYOUT_MODULE_MAP[moduleId];
}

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

export function filterModuleCatalog(
  query: string,
  category: LayoutModuleCategory | "all" = "all",
): LayoutModuleSpec[] {
  const needle = query.trim().toLowerCase();
  return LAYOUT_MODULE_CATALOG.filter((spec) => {
    if (category !== "all" && spec.category !== category) return false;
    if (!needle) return true;
    return (
      spec.label.toLowerCase().includes(needle) ||
      spec.shortLabel.toLowerCase().includes(needle) ||
      spec.id.toLowerCase().includes(needle) ||
      spec.description.toLowerCase().includes(needle) ||
      spec.category.toLowerCase().includes(needle)
    );
  });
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
