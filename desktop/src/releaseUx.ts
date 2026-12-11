// Shared public branding and release UX policies for Orbis - Fleet Watch.
// Centralizes mode classification, plain-language priority labels, orchestrator locking,
// and prominent Default-mode sizing constants (zero magic numbers).

import type { ExperienceMode } from "./shellState";
import type { LayoutPresetId } from "./components/layout-canvas/layoutCanvasState";

/** Public-facing UI brand title across desktop/web chrome. */
export const PUBLIC_BRAND_TITLE = "Orbis";

/** Canonical identifier and display label for Automatic orchestrator routing. */
export const AUTOMATIC_ORCHESTRATOR_ID = "automatic";
export const AUTOMATIC_ORCHESTRATOR_LABEL = "Automatic";

/** Bounds for technical P1-P9 priority levels in Engineer/Complex modes. */
export const MIN_TECHNICAL_PRIORITY_LEVEL = 1;
export const MAX_TECHNICAL_PRIORITY_LEVEL = 9;
export const DEFAULT_HUMAN_PRIORITY_CODE = "p4" as const;
export const DEFAULT_TECHNICAL_PRIORITY_CODE = "p2" as const;

/** Input validation bounds for New Project drafts. */
export const MAX_PROJECT_NAME_LENGTH = 80;
export const MAX_PROJECT_GOAL_LENGTH = 500;

/** Named UI sizing constants (px) for prominent Default-mode New Project controls. */
export const PROMINENT_NEW_PROJECT_MIN_HEIGHT_PX = 48;
export const PROMINENT_NEW_PROJECT_FONT_SIZE_PX = 16;

export type UiComplexityMode =
  | ExperienceMode
  | LayoutPresetId
  | "default"
  | "creative"
  | "engineer"
  | "complex";

export type TechnicalPriorityCode =
  | "p0"
  | "p1"
  | "p2"
  | "p3"
  | "p4"
  | "p5"
  | "p6"
  | "p7"
  | "p8"
  | "p9";

export type HumanPriorityLabel = "Top Priority" | "High" | "Normal" | "Low" | "Later";

export interface PriorityOption {
  readonly value: TechnicalPriorityCode;
  readonly label: string;
}

export interface OrchestratorOption {
  readonly id: string;
  readonly label: string;
}

const SIMPLIFIED_MODE_SET: ReadonlySet<string> = new Set([
  "new",
  "vibe",
  "default",
  "creative",
]);

const DEFAULT_MODE_SET: ReadonlySet<string> = new Set([
  "new",
  "default",
]);

/** Plain human priority labels mapped across technical P0-P9 priority codes. */
export const HUMAN_PRIORITY_BY_CODE: Readonly<Record<TechnicalPriorityCode, HumanPriorityLabel>> = {
  p0: "Top Priority",
  p1: "Top Priority",
  p2: "High",
  p3: "Normal",
  p4: "Normal",
  p5: "Normal",
  p6: "Low",
  p7: "Low",
  p8: "Later",
  p9: "Later",
};

/** Technical uppercase priority labels for Engineer/Complex/Pro modes. */
export const TECHNICAL_PRIORITY_BY_CODE: Readonly<Record<TechnicalPriorityCode, string>> = {
  p0: "P0",
  p1: "P1",
  p2: "P2",
  p3: "P3",
  p4: "P4",
  p5: "P5",
  p6: "P6",
  p7: "P7",
  p8: "P8",
  p9: "P9",
};

/** Plain human priority selector options shown in Default and Creative/Vibe modes. */
export const HUMAN_PRIORITY_OPTIONS: readonly PriorityOption[] = [
  { value: "p1", label: "Top Priority" },
  { value: "p2", label: "High" },
  { value: "p4", label: "Normal" },
  { value: "p6", label: "Low" },
  { value: "p8", label: "Later" },
];

/** Technical P1-P9 priority selector options preserved in Engineer/Complex/Pro modes. */
export const TECHNICAL_PRIORITY_OPTIONS: readonly PriorityOption[] = [
  { value: "p1", label: "P1" },
  { value: "p2", label: "P2" },
  { value: "p3", label: "P3" },
  { value: "p4", label: "P4" },
  { value: "p5", label: "P5" },
  { value: "p6", label: "P6" },
  { value: "p7", label: "P7" },
  { value: "p8", label: "P8" },
  { value: "p9", label: "P9" },
];

/** Orchestrator options available in Engineer/Complex/Pro modes (Automatic is always first). */
export const ORCHESTRATOR_OPTIONS: readonly OrchestratorOption[] = [
  { id: AUTOMATIC_ORCHESTRATOR_ID, label: AUTOMATIC_ORCHESTRATOR_LABEL },
  { id: "claude", label: "Claude" },
  { id: "codex", label: "Codex" },
  { id: "gemini", label: "Gemini" },
  { id: "local", label: "Local" },
];

const TECHNICAL_PRIORITY_RE = /^p([0-9])$/i;

/** Normalize a mode string to determine whether Default or Creative/Vibe simplifications apply. */
export function isSimplifiedUiMode(mode: UiComplexityMode | null | undefined): boolean {
  if (!mode) return true;
  return SIMPLIFIED_MODE_SET.has(mode.trim().toLowerCase());
}

/** True when Default/New mode is active (used for prominently sized starter CTAs). */
export function isDefaultUiMode(mode: UiComplexityMode | null | undefined): boolean {
  if (!mode) return true;
  return DEFAULT_MODE_SET.has(mode.trim().toLowerCase());
}

/** Model picker is hidden in Default mode and visible in Creative (vibe) through Complex. */
export function isModelPickerVisibleInComposer(mode: UiComplexityMode | null | undefined): boolean {
  if (!mode) return true;
  return !isDefaultUiMode(mode);
}

/** True when Orchestrator selection must default and lock to Automatic. */
export function isOrchestratorLockedAutomatic(mode: UiComplexityMode | null | undefined): boolean {
  return isSimplifiedUiMode(mode);
}

/** Normalize raw priority input (e.g. "P2", "p4", 2) to a canonical TechnicalPriorityCode. */
export function normalizePriorityCode(
  priority: TechnicalPriorityCode | number | string,
): TechnicalPriorityCode {
  if (typeof priority === "number" && Number.isInteger(priority)) {
    if (priority >= 0 && priority <= MAX_TECHNICAL_PRIORITY_LEVEL) {
      return `p${priority}` as TechnicalPriorityCode;
    }
    return DEFAULT_HUMAN_PRIORITY_CODE;
  }
  const trimmed = String(priority).trim();
  const match = TECHNICAL_PRIORITY_RE.exec(trimmed);
  if (match) {
    return `p${match[1]}` as TechnicalPriorityCode;
  }
  const lowered = trimmed.toLowerCase();
  if (lowered === "top priority") return "p1";
  if (lowered === "high") return "p2";
  if (lowered === "normal") return "p4";
  if (lowered === "low") return "p6";
  if (lowered === "later") return "p8";
  return DEFAULT_HUMAN_PRIORITY_CODE;
}

/**
 * Format a priority value for display according to the active UI mode:
 * - Default & Creative/Vibe modes: plain human labels ("Top Priority", "High", "Normal", "Low", "Later")
 * - Engineer/Complex/Pro modes: technical labels ("P0" / "P1"-"P9")
 */
export function formatPriorityLabel(
  priority: TechnicalPriorityCode | number | string,
  mode: UiComplexityMode,
): string {
  const code = normalizePriorityCode(priority);
  if (isSimplifiedUiMode(mode)) {
    return HUMAN_PRIORITY_BY_CODE[code];
  }
  return TECHNICAL_PRIORITY_BY_CODE[code];
}

/** Return the mode-appropriate priority choices for dropdowns and pickers. */
export function getPriorityOptionsForMode(mode: UiComplexityMode): readonly PriorityOption[] {
  return isSimplifiedUiMode(mode) ? HUMAN_PRIORITY_OPTIONS : TECHNICAL_PRIORITY_OPTIONS;
}

/** Return the default priority code for newly created projects in the active mode. */
export function getDefaultPriorityForMode(mode: UiComplexityMode): TechnicalPriorityCode {
  return isSimplifiedUiMode(mode) ? DEFAULT_HUMAN_PRIORITY_CODE : DEFAULT_TECHNICAL_PRIORITY_CODE;
}

/** Resolve the effective orchestrator ID, locking to Automatic in Default & Creative/Vibe modes. */
export function resolveOrchestratorChoice(
  mode: UiComplexityMode,
  selectedOrchestrator?: string | null,
): string {
  if (isOrchestratorLockedAutomatic(mode)) {
    return AUTOMATIC_ORCHESTRATOR_ID;
  }
  const cleaned = typeof selectedOrchestrator === "string" ? selectedOrchestrator.trim() : "";
  if (!cleaned) return AUTOMATIC_ORCHESTRATOR_ID;
  const known = ORCHESTRATOR_OPTIONS.some((opt) => opt.id === cleaned);
  return known ? cleaned : AUTOMATIC_ORCHESTRATOR_ID;
}

/** Human-readable label for a resolved orchestrator ID. */
export function formatOrchestratorLabel(orchestratorId: string): string {
  const match = ORCHESTRATOR_OPTIONS.find((opt) => opt.id === orchestratorId);
  return match ? match.label : AUTOMATIC_ORCHESTRATOR_LABEL;
}
