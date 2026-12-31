/**
 * Engine Refill Hook & Min Active Streams Floor model.
 *
 * Pure types, validation, structural dirty detection, and draft/commit
 * lifecycle for `slot_refill` desktop settings. No I/O, no React.
 */

import type { HostGuard, ProjectPool } from "../../generated/v1-contract";

export const MIN_ACTIVE_STREAMS_MIN = 1;
export const MIN_ACTIVE_STREAMS_MAX = 64;
export const DEFAULT_MIN_ACTIVE_STREAMS = 4;

export const MAX_ACTIVE_STREAMS_MIN = 1;
export const MAX_ACTIVE_STREAMS_MAX = 100_000;
export const DEFAULT_MAX_ACTIVE_STREAMS: number | null = null;
export const UNLIMITED_LABEL = "∞ Unlimited";

export const RAM_CEILING_MIN = 10;
export const RAM_CEILING_MAX = 95;
export const DEFAULT_RAM_CEILING_PCT = 90;

export interface RefillHookConfig {
  /** Maps to `slot_refill.enabled` (off by default for new installs). */
  enabled: boolean;
  /** Minimum active streams floor (1..64, default 4). */
  minActiveStreams: number;
  /** Maximum active streams cap (`null` = ∞ Unlimited, default `null`). */
  maxActiveStreams: number | null;
  /** Stream floor for a burn-mode provider (`null` = configured default). */
  burnMinStreams: number | null;
  /** RAM ceiling percentage (10..95, default 90). Refill pauses at/above this %. */
  ramCeilingPct: number;
}

/** Wire/config shape matching `slot_refill` in Fleet Watch config. */
export interface SlotRefillWireConfig {
  enabled: boolean;
  min_active_streams: number;
  max_active_streams: number | null;
  max_ram_pct: number;
  burn_min_streams?: number | null;
  project_pools?: ProjectPool[];
  host_guards?: HostGuard[];
}

export const DEFAULT_REFILL_HOOK_CONFIG: Readonly<RefillHookConfig> = Object.freeze({
  enabled: false,
  minActiveStreams: DEFAULT_MIN_ACTIVE_STREAMS,
  maxActiveStreams: DEFAULT_MAX_ACTIVE_STREAMS,
  burnMinStreams: null,
  ramCeilingPct: DEFAULT_RAM_CEILING_PCT,
});

export interface RefillHookState {
  committed: RefillHookConfig;
  draft: RefillHookConfig;
}

export type FieldValidation<T> =
  | { valid: true; value: T; error: null }
  | { valid: false; value: null; error: string };

export interface RefillHookFieldErrors {
  minActiveStreams: string | null;
  maxActiveStreams: string | null;
  burnMinStreams: string | null;
  ramCeilingPct: string | null;
}

export interface RefillHookValidation {
  valid: boolean;
  errors: RefillHookFieldErrors;
}

export interface RefillHookRawInputs {
  minActiveStreams: string;
  maxActiveStreams: string;
  burnMinStreams: string;
  ramCeilingPct: string;
}

export interface RefillDecision {
  shouldRefill: boolean;
  streamsToSpawn: number;
  reason: string;
}

export const EMPTY_FIELD_ERRORS: Readonly<RefillHookFieldErrors> = Object.freeze({
  minActiveStreams: null,
  maxActiveStreams: null,
  burnMinStreams: null,
  ramCeilingPct: null,
});

// ------------------------------------------------------------------- cloning

export function cloneRefillHookConfig(config: RefillHookConfig): RefillHookConfig {
  return {
    enabled: Boolean(config.enabled),
    minActiveStreams: config.minActiveStreams,
    maxActiveStreams: config.maxActiveStreams,
    burnMinStreams: config.burnMinStreams,
    ramCeilingPct: config.ramCeilingPct,
  };
}

export function createDefaultRefillHookConfig(): RefillHookConfig {
  return cloneRefillHookConfig(DEFAULT_REFILL_HOOK_CONFIG);
}

export function createRefillHookState(initial?: Partial<RefillHookConfig>): RefillHookState {
  const base: RefillHookConfig = {
    enabled: initial?.enabled ?? DEFAULT_REFILL_HOOK_CONFIG.enabled,
    minActiveStreams: initial?.minActiveStreams ?? DEFAULT_REFILL_HOOK_CONFIG.minActiveStreams,
    maxActiveStreams:
      initial?.maxActiveStreams !== undefined
        ? initial.maxActiveStreams
        : DEFAULT_REFILL_HOOK_CONFIG.maxActiveStreams,
    burnMinStreams: initial?.burnMinStreams ?? null,
    ramCeilingPct: initial?.ramCeilingPct ?? DEFAULT_REFILL_HOOK_CONFIG.ramCeilingPct,
  };
  return {
    committed: cloneRefillHookConfig(base),
    draft: cloneRefillHookConfig(base),
  };
}

// ------------------------------------------------------------- wire adapters

export function toSlotRefillConfig(
  config: RefillHookConfig,
  existing?: Partial<SlotRefillWireConfig> | null,
): SlotRefillWireConfig {
  const wire: SlotRefillWireConfig = {
    ...(existing ?? {}),
    enabled: Boolean(config.enabled),
    min_active_streams: config.minActiveStreams,
    max_active_streams: config.maxActiveStreams,
    max_ram_pct: config.ramCeilingPct,
  };
  // The daemon reads an absent floor as "use the configured default".
  if (config.burnMinStreams === null) {
    delete wire.burn_min_streams;
  } else {
    wire.burn_min_streams = config.burnMinStreams;
  }
  return wire;
}

export function fromSlotRefillConfig(
  wire?: Partial<SlotRefillWireConfig> | null,
): RefillHookConfig {
  return {
    enabled: typeof wire?.enabled === "boolean" ? wire.enabled : DEFAULT_REFILL_HOOK_CONFIG.enabled,
    minActiveStreams:
      typeof wire?.min_active_streams === "number"
        ? wire.min_active_streams
        : DEFAULT_REFILL_HOOK_CONFIG.minActiveStreams,
    maxActiveStreams:
      wire?.max_active_streams === null || typeof wire?.max_active_streams === "number"
        ? wire.max_active_streams
        : DEFAULT_REFILL_HOOK_CONFIG.maxActiveStreams,
    burnMinStreams: typeof wire?.burn_min_streams === "number" ? wire.burn_min_streams : null,
    ramCeilingPct:
      typeof wire?.max_ram_pct === "number"
        ? wire.max_ram_pct
        : DEFAULT_REFILL_HOOK_CONFIG.ramCeilingPct,
  };
}

// ---------------------------------------------------------------- formatting

export function formatMaxActiveStreams(value: number | null): string {
  return value === null ? UNLIMITED_LABEL : String(value);
}

export function configToRawInputs(config: RefillHookConfig): RefillHookRawInputs {
  return {
    minActiveStreams: String(config.minActiveStreams),
    maxActiveStreams: config.maxActiveStreams === null ? "" : String(config.maxActiveStreams),
    burnMinStreams: config.burnMinStreams === null ? "" : String(config.burnMinStreams),
    ramCeilingPct: String(config.ramCeilingPct),
  };
}

// ---------------------------------------------------------------- validation

function parseStrictInteger(
  raw: string | number,
  label: string,
  min: number,
  max: number,
  suffix = "",
): FieldValidation<number> {
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) {
      return { valid: false, value: null, error: `${label} is required (${min}${suffix}–${max}${suffix}).` };
    }
    if (/^[+-]?\d+\.\d+$/.test(trimmed)) {
      return { valid: false, value: null, error: `${label} must be a whole integer.` };
    }
    if (!/^[+-]?\d+$/.test(trimmed)) {
      return { valid: false, value: null, error: `${label} must be an integer (${min}${suffix}–${max}${suffix}).` };
    }
    const parsed = Number(trimmed);
    if (!Number.isSafeInteger(parsed)) {
      return { valid: false, value: null, error: `${label} must be an integer (${min}${suffix}–${max}${suffix}).` };
    }
    if (parsed < min || parsed > max) {
      return { valid: false, value: null, error: `${label} must be between ${min}${suffix} and ${max}${suffix}.` };
    }
    return { valid: true, value: parsed, error: null };
  }

  if (typeof raw === "number") {
    if (!Number.isFinite(raw) || Number.isNaN(raw)) {
      return { valid: false, value: null, error: `${label} must be a finite integer (${min}${suffix}–${max}${suffix}).` };
    }
    if (!Number.isInteger(raw)) {
      return { valid: false, value: null, error: `${label} must be a whole integer.` };
    }
    if (raw < min || raw > max) {
      return { valid: false, value: null, error: `${label} must be between ${min}${suffix} and ${max}${suffix}.` };
    }
    return { valid: true, value: raw, error: null };
  }

  return { valid: false, value: null, error: `${label} must be an integer (${min}${suffix}–${max}${suffix}).` };
}

export function validateMinActiveStreams(raw: string | number): FieldValidation<number> {
  return parseStrictInteger(raw, "Min Active Streams", MIN_ACTIVE_STREAMS_MIN, MIN_ACTIVE_STREAMS_MAX);
}

export function validateMaxActiveStreams(
  raw: string | number | null | undefined,
  minActiveStreams?: number,
): FieldValidation<number | null> {
  if (raw === null || raw === undefined) {
    return { valid: true, value: null, error: null };
  }
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    const lowered = trimmed.toLowerCase();
    if (trimmed === "" || lowered === "unlimited" || lowered === "∞" || lowered === "∞ unlimited") {
      return { valid: true, value: null, error: null };
    }
  }
  const parsed = parseStrictInteger(
    raw,
    "Max Active Streams",
    MAX_ACTIVE_STREAMS_MIN,
    MAX_ACTIVE_STREAMS_MAX,
  );
  if (!parsed.valid) {
    return parsed;
  }
  if (minActiveStreams !== undefined && Number.isInteger(minActiveStreams) && parsed.value < minActiveStreams) {
    return {
      valid: false,
      value: null,
      error: `Max Active Streams cannot be less than Min Active Streams (${minActiveStreams}).`,
    };
  }
  return parsed;
}

/** Blank means the configured default; a set floor may not exceed the stream maximum. */
export function validateBurnMinStreams(
  raw: string | number | null,
  maxActiveStreams?: number | null,
): FieldValidation<number | null> {
  if (raw === null || (typeof raw === "string" && raw.trim() === "")) {
    return { valid: true, value: null, error: null };
  }
  const parsed = parseStrictInteger(
    raw,
    "Burn-mode minimum streams",
    MAX_ACTIVE_STREAMS_MIN,
    MAX_ACTIVE_STREAMS_MAX,
  );
  if (parsed.valid && typeof maxActiveStreams === "number" && parsed.value > maxActiveStreams) {
    return {
      valid: false,
      value: null,
      error: `Burn-mode minimum streams cannot exceed Max Active Streams (${maxActiveStreams}).`,
    };
  }
  return parsed;
}

export function validateRamCeilingPct(raw: string | number): FieldValidation<number> {
  return parseStrictInteger(raw, "RAM Ceiling", RAM_CEILING_MIN, RAM_CEILING_MAX, "%");
}

export function validateRefillHookConfig(config: RefillHookConfig): RefillHookValidation {
  const minRes = validateMinActiveStreams(config.minActiveStreams);
  const maxRes = validateMaxActiveStreams(
    config.maxActiveStreams,
    minRes.valid ? minRes.value : undefined,
  );
  const burnRes = validateBurnMinStreams(
    config.burnMinStreams,
    maxRes.valid ? maxRes.value : undefined,
  );
  const ramRes = validateRamCeilingPct(config.ramCeilingPct);
  const errors: RefillHookFieldErrors = {
    minActiveStreams: minRes.error,
    maxActiveStreams: maxRes.error,
    burnMinStreams: burnRes.error,
    ramCeilingPct: ramRes.error,
  };
  return {
    valid: minRes.valid && maxRes.valid && burnRes.valid && ramRes.valid,
    errors,
  };
}

// ------------------------------------------------------ structural isDirty

export function configsEqual(a: RefillHookConfig, b: RefillHookConfig): boolean {
  return (
    a.enabled === b.enabled &&
    a.minActiveStreams === b.minActiveStreams &&
    a.maxActiveStreams === b.maxActiveStreams &&
    a.burnMinStreams === b.burnMinStreams &&
    a.ramCeilingPct === b.ramCeilingPct
  );
}

/** Structural comparison independent of object key order. */
export function isDirty(draft: RefillHookConfig, committed: RefillHookConfig): boolean {
  return !configsEqual(draft, committed);
}

// --------------------------------------------------------- draft lifecycle

export function applyDraft(state: RefillHookState): {
  next: RefillHookState;
  applied: boolean;
  validation: RefillHookValidation;
} {
  const validation = validateRefillHookConfig(state.draft);
  if (!validation.valid) {
    return { next: state, applied: false, validation };
  }
  const snapshot = cloneRefillHookConfig(state.draft);
  return {
    next: {
      committed: cloneRefillHookConfig(snapshot),
      draft: cloneRefillHookConfig(snapshot),
    },
    applied: true,
    validation,
  };
}

export function resetDraft(state: RefillHookState): RefillHookState {
  return {
    committed: cloneRefillHookConfig(state.committed),
    draft: cloneRefillHookConfig(state.committed),
  };
}

export function restoreDefaults(state: RefillHookState): RefillHookState {
  return {
    committed: cloneRefillHookConfig(state.committed),
    draft: createDefaultRefillHookConfig(),
  };
}

// ------------------------------------------------------------ refill preview

/**
 * Pure policy evaluation for the current draft settings against live stream
 * count and RAM usage. Fails closed when RAM is unknown or at/above ceiling.
 */
export function evaluateRefillPreview(
  config: RefillHookConfig,
  activeStreams: number,
  ramPct: number | null,
): RefillDecision {
  if (!config.enabled) {
    return {
      shouldRefill: false,
      streamsToSpawn: 0,
      reason: "Refill hook is disabled (slot_refill.enabled = false).",
    };
  }
  const validation = validateRefillHookConfig(config);
  if (!validation.valid) {
    return {
      shouldRefill: false,
      streamsToSpawn: 0,
      reason: "Refill paused until configuration errors are resolved.",
    };
  }
  if (ramPct === null || !Number.isFinite(ramPct) || ramPct < 0 || ramPct > 100) {
    return {
      shouldRefill: false,
      streamsToSpawn: 0,
      reason: "RAM usage unknown — refill paused (fail-closed).",
    };
  }
  if (ramPct >= config.ramCeilingPct) {
    return {
      shouldRefill: false,
      streamsToSpawn: 0,
      reason: `RAM at ${ramPct}% (ceiling ${config.ramCeilingPct}%) — refill paused.`,
    };
  }
  const current = Math.max(0, Math.floor(Number.isFinite(activeStreams) ? activeStreams : 0));
  const target =
    config.maxActiveStreams === null
      ? config.minActiveStreams
      : Math.min(config.minActiveStreams, config.maxActiveStreams);
  if (current < target) {
    const delta = target - current;
    return {
      shouldRefill: true,
      streamsToSpawn: delta,
      reason: `Refill will spawn ${delta} stream${delta === 1 ? "" : "s"} to reach floor ${target}.`,
    };
  }
  return {
    shouldRefill: false,
    streamsToSpawn: 0,
    reason: `Active streams (${current}) already at or above floor (${target}).`,
  };
}
