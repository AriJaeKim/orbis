// Module catalog, built-in preset metadata, grid constants and shared layout types.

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

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export function isLayoutModuleId(value: unknown): value is LayoutModuleId {
  return typeof value === "string" && Object.prototype.hasOwnProperty.call(LAYOUT_MODULE_MAP, value);
}

export function isLayoutPresetId(value: unknown): value is LayoutPresetId {
  return typeof value === "string" && (LAYOUT_PRESET_IDS as readonly string[]).includes(value);
}

export function getModuleSpec(moduleId: LayoutModuleId): LayoutModuleSpec {
  return LAYOUT_MODULE_MAP[moduleId];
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
