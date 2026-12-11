/** Wide settings shell model: pure, DOM-free state for the multi-column Mode Comparison settings view. */

export type SettingValue = boolean | string;
export type SettingKind = "toggle" | "choice";
export type SettingsView = "comparison" | "focus";

export interface ShellMode {
  id: string;
  label: string;
  summary?: string;
}

export interface ShellSetting {
  id: string;
  label: string;
  group: string;
  kind: SettingKind;
  /** Choice settings only: the allowed values, in display order. */
  options?: readonly string[];
  hint?: string;
}

/** modeId -> settingId -> value. */
export type ModeValues = Record<string, Record<string, SettingValue>>;

export interface SettingsShellState {
  baseline: ModeValues;
  draft: ModeValues;
  view: SettingsView;
  /** The mode shown when `view` is "focus". */
  focusMode: string;
}

export type SettingsShellAction =
  | { type: "set"; mode: string; setting: string; value: SettingValue }
  | { type: "setView"; view: SettingsView }
  | { type: "setFocusMode"; mode: string }
  | { type: "apply" }
  | { type: "discard" };

export interface PendingChange {
  mode: string;
  setting: string;
  from: SettingValue | undefined;
  to: SettingValue | undefined;
}

/** The shell opens in the side-by-side comparison; no separate tier picker is needed. */
export const DEFAULT_VIEW: SettingsView = "comparison";
export const MIN_COLUMNS = 2;
export const MAX_COLUMNS = 3;
/** Viewport widths (px) where the CSS grid steps up to 2 and then 3 columns (mirrored in settingsShell.css). */
export const TWO_COLUMN_MIN_WIDTH = 880;
export const THREE_COLUMN_MIN_WIDTH = 1360;

export function cloneValues(values: ModeValues): ModeValues {
  const out: ModeValues = {};
  for (const [mode, settings] of Object.entries(values)) out[mode] = { ...settings };
  return out;
}

/** Distinct group names in first-seen order. */
export function groupSettings(settings: readonly ShellSetting[]): { group: string; settings: ShellSetting[] }[] {
  const groups: { group: string; settings: ShellSetting[] }[] = [];
  for (const setting of settings) {
    let entry = groups.find((g) => g.group === setting.group);
    if (!entry) { entry = { group: setting.group, settings: [] }; groups.push(entry); }
    entry.settings.push(setting);
  }
  return groups;
}

/** Widest grid the shell asks for: never more columns than groups, clamped to the 2-3 desktop range. */
export function maxColumnsFor(groupCount: number): number {
  return Math.min(MAX_COLUMNS, Math.max(MIN_COLUMNS, Math.floor(groupCount)));
}

/** Column count the grid renders at a viewport width (matches the CSS breakpoints). */
export function columnCountForWidth(width: number, groupCount: number): number {
  const cap = maxColumnsFor(groupCount);
  const wanted = width >= THREE_COLUMN_MIN_WIDTH ? 3 : width >= TWO_COLUMN_MIN_WIDTH ? 2 : 1;
  return Math.min(cap, wanted);
}

export function createInitialState(values: ModeValues, modes: readonly ShellMode[], view: SettingsView = DEFAULT_VIEW): SettingsShellState {
  return { baseline: cloneValues(values), draft: cloneValues(values), view, focusMode: modes[0]?.id ?? "" };
}

export function getValue(values: ModeValues, mode: string, setting: string): SettingValue | undefined {
  return values[mode]?.[setting];
}

/** Every cell whose draft differs from the baseline, in mode then setting order. */
export function pendingChanges(state: Pick<SettingsShellState, "baseline" | "draft">): PendingChange[] {
  const out: PendingChange[] = [];
  const modes = new Set([...Object.keys(state.baseline), ...Object.keys(state.draft)]);
  for (const mode of modes) {
    const settings = new Set([...Object.keys(state.baseline[mode] ?? {}), ...Object.keys(state.draft[mode] ?? {})]);
    for (const setting of settings) {
      const from = state.baseline[mode]?.[setting];
      const to = state.draft[mode]?.[setting];
      if (from !== to) out.push({ mode, setting, from, to });
    }
  }
  return out;
}

/** True only while at least one cell differs from the baseline (editing a value back clears it). */
export function isDirty(state: Pick<SettingsShellState, "baseline" | "draft">): boolean {
  return pendingChanges(state).length > 0;
}

export function settingsShellReducer(state: SettingsShellState, action: SettingsShellAction): SettingsShellState {
  switch (action.type) {
    case "set":
      return { ...state, draft: { ...state.draft, [action.mode]: { ...state.draft[action.mode], [action.setting]: action.value } } };
    case "setView":
      return state.view === action.view ? state : { ...state, view: action.view };
    case "setFocusMode":
      return state.focusMode === action.mode ? state : { ...state, focusMode: action.mode };
    case "apply":
      return { ...state, baseline: cloneValues(state.draft) };
    case "discard":
      return { ...state, draft: cloneValues(state.baseline) };
  }
}

/** The modes a view shows as columns: all of them in comparison, only the focused one otherwise. */
export function visibleModes(state: Pick<SettingsShellState, "view" | "focusMode">, modes: readonly ShellMode[]): ShellMode[] {
  if (state.view === "comparison") return [...modes];
  return modes.filter((m) => m.id === state.focusMode);
}

export function pendingLabel(count: number): string {
  return count === 1 ? "1 pending change" : `${count} pending changes`;
}

export const SAMPLE_MODES: readonly ShellMode[] = [
  { id: "lite", label: "Lite", summary: "Minimal background work" },
  { id: "standard", label: "Standard", summary: "Balanced defaults" },
  { id: "pro", label: "Pro", summary: "Everything on" },
];

export const SAMPLE_SETTINGS: readonly ShellSetting[] = [
  { id: "notifications", label: "Desktop notifications", group: "Alerts", kind: "toggle" },
  { id: "pace-alerts", label: "Pace alerts", group: "Alerts", kind: "toggle" },
  { id: "refresh", label: "Refresh cadence", group: "Data", kind: "choice", options: ["1 min", "5 min", "15 min"] },
  { id: "history", label: "Keep usage history", group: "Data", kind: "toggle" },
  { id: "graph", label: "Fleet graph", group: "Panels", kind: "toggle" },
  { id: "threads", label: "Threads workspace", group: "Panels", kind: "toggle" },
];

export const SAMPLE_VALUES: ModeValues = {
  lite: { notifications: false, "pace-alerts": true, refresh: "15 min", history: false, graph: false, threads: false },
  standard: { notifications: true, "pace-alerts": true, refresh: "5 min", history: true, graph: true, threads: false },
  pro: { notifications: true, "pace-alerts": true, refresh: "1 min", history: true, graph: true, threads: true },
};
