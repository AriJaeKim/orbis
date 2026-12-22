/**
 * Pure model, validation, and state helpers for per-model `burn_mode` overrides
 * matching `burn_mode_models: Record<string, boolean>` in `fw-daemon/src/toggles.rs`.
 */

import type { BurnModeModelsMap, BurnModeModelsPatch } from "../../daemonApi";

export const BURN_MODE_MODELS_CARD_ID = "providers-burn-mode-models";

/** Minimum length of a validated model override key. */
export const MIN_MODEL_KEY_LEN = 1;
/** Maximum length of a validated model override key (matches `toggles.rs` `MAX_SCHEDULE_MODEL_LEN`). */
export const MAX_MODEL_KEY_LEN = 128;
/** Maximum number of per-model `burn_mode` overrides retained at once. */
export const MAX_BURN_MODE_MODELS = 64;
/** Lowest printable ASCII code point (0x21 = '!', excludes control chars and space). */
const MIN_PRINTABLE_ASCII_CODE = 0x21;
/** Highest printable ASCII code point (0x7e = '~'). */
const MAX_PRINTABLE_ASCII_CODE = 0x7e;

export interface BurnModeModelPreset {
  model: string;
  label: string;
  defaultEnabled: boolean;
}

/** Suggested quick-add model presets for one-click per-model burn overrides. */
export const SUGGESTED_BURN_MODE_MODELS: readonly BurnModeModelPreset[] = [
  { model: "gemini-4-neon", label: "Gemini 4 Neon", defaultEnabled: true },
  { model: "gemini-4-carbon", label: "Gemini 4 Carbon", defaultEnabled: true },
  { model: "gemini-helium", label: "Gemini Helium", defaultEnabled: false },
  { model: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen", defaultEnabled: true },
  { model: "claude-opus-5-6", label: "Claude Opus 5.6", defaultEnabled: false },
  { model: "claude-sonnet-5-6", label: "Claude Sonnet 5.6", defaultEnabled: false },
  { model: "claude-opus-5-5", label: "Claude Opus 5.5", defaultEnabled: false },
  { model: "claude-sonnet-4-6", label: "Claude Sonnet 4.6", defaultEnabled: false },
  { model: "gpt-5.4", label: "GPT-5.4", defaultEnabled: false },
] as const;

export type ModelKeyErrorCode =
  | "empty"
  | "too_long"
  | "invalid_chars"
  | "duplicate"
  | "limit_reached";

export type ModelKeyValidation =
  | { valid: true; normalizedKey: string; errorCode: null; error: null }
  | { valid: false; normalizedKey: null; errorCode: ModelKeyErrorCode; error: string };

export interface BurnModeMutationResult {
  ok: boolean;
  next: BurnModeModelsMap;
  patch: BurnModeModelsPatch | null;
  errorCode: ModelKeyErrorCode | "not_found" | null;
  error: string | null;
}

export interface BurnModeModelRow {
  model: string;
  enabled: boolean;
}

export interface BurnModeModelsSummary {
  total: number;
  enabledCount: number;
  disabledCount: number;
  text: string;
}

/** Normalize user-entered model key by trimming outer whitespace. */
export function normalizeModelKey(raw: string): string {
  return raw.trim();
}

/**
 * Validate a model key against printable ASCII rules matching `toggles.rs`:
 * `1..=MAX_MODEL_KEY_LEN` bytes, no whitespace, no control chars, no `..`, no `/` or `\`.
 */
export function validateModelKey(raw: string): ModelKeyValidation {
  const key = normalizeModelKey(raw);
  if (key.length < MIN_MODEL_KEY_LEN) {
    return {
      valid: false,
      normalizedKey: null,
      errorCode: "empty",
      error: "Enter a model ID such as gemini-4-neon or claude-opus-5-5.",
    };
  }
  if (key.length > MAX_MODEL_KEY_LEN) {
    return {
      valid: false,
      normalizedKey: null,
      errorCode: "too_long",
      error: `Model ID must be at most ${MAX_MODEL_KEY_LEN} characters.`,
    };
  }
  if (key.includes("..")) {
    return {
      valid: false,
      normalizedKey: null,
      errorCode: "invalid_chars",
      error: 'Model ID cannot contain "..".',
    };
  }
  for (let i = 0; i < key.length; i += 1) {
    const code = key.charCodeAt(i);
    if (
      code < MIN_PRINTABLE_ASCII_CODE ||
      code > MAX_PRINTABLE_ASCII_CODE ||
      key[i] === "/" ||
      key[i] === "\\"
    ) {
      return {
        valid: false,
        normalizedKey: null,
        errorCode: "invalid_chars",
        error: "Model ID must use printable ASCII with no spaces or path separators (/ or \\).",
      };
    }
  }
  return { valid: true, normalizedKey: key, errorCode: null, error: null };
}

/** Sanitize an untrusted `burn_mode_models` map from storage or daemon responses. */
export function normalizeBurnModeModels(raw: unknown): BurnModeModelsMap {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return {};
  }
  const out: BurnModeModelsMap = {};
  let count = 0;
  for (const [rawKey, value] of Object.entries(raw as Record<string, unknown>)) {
    if (count >= MAX_BURN_MODE_MODELS) break;
    if (typeof value !== "boolean") continue;
    const check = validateModelKey(rawKey);
    if (!check.valid) continue;
    if (!Object.prototype.hasOwnProperty.call(out, check.normalizedKey)) {
      count += 1;
    }
    out[check.normalizedKey] = value;
  }
  return out;
}

/** Return deterministic sorted rows for rendering. */
export function sortedBurnModeModelRows(models: BurnModeModelsMap): BurnModeModelRow[] {
  return Object.keys(models)
    .sort((a, b) => (a < b ? -1 : a > b ? 1 : 0))
    .map((model) => ({ model, enabled: Boolean(models[model]) }));
}

/** Compute counts and human-readable summary for the card header. */
export function summarizeBurnModeModels(models: BurnModeModelsMap): BurnModeModelsSummary {
  const rows = sortedBurnModeModelRows(models);
  const enabledCount = rows.filter((r) => r.enabled).length;
  const disabledCount = rows.length - enabledCount;
  const text =
    rows.length === 0
      ? "No model overrides"
      : `${enabledCount} ON · ${disabledCount} OFF`;
  return { total: rows.length, enabledCount, disabledCount, text };
}

/** Add a new per-model `burn_mode` override with validation, duplicate check, and cap check. */
export function addBurnModeModel(
  current: BurnModeModelsMap,
  rawModel: string,
  enabled: boolean,
): BurnModeMutationResult {
  const check = validateModelKey(rawModel);
  if (!check.valid) {
    return {
      ok: false,
      next: current,
      patch: null,
      errorCode: check.errorCode,
      error: check.error,
    };
  }
  const key = check.normalizedKey;
  if (Object.prototype.hasOwnProperty.call(current, key)) {
    return {
      ok: false,
      next: current,
      patch: null,
      errorCode: "duplicate",
      error: `Model "${key}" already has a burn_mode override.`,
    };
  }
  if (Object.keys(current).length >= MAX_BURN_MODE_MODELS) {
    return {
      ok: false,
      next: current,
      patch: null,
      errorCode: "limit_reached",
      error: `At most ${MAX_BURN_MODE_MODELS} per-model burn_mode overrides are supported.`,
    };
  }
  const next: BurnModeModelsMap = { ...current, [key]: enabled };
  return {
    ok: true,
    next,
    patch: { [key]: enabled },
    errorCode: null,
    error: null,
  };
}

/** Toggle or set an existing per-model `burn_mode` override. */
export function setBurnModeModel(
  current: BurnModeModelsMap,
  model: string,
  enabled: boolean,
): BurnModeMutationResult {
  if (!Object.prototype.hasOwnProperty.call(current, model)) {
    return {
      ok: false,
      next: current,
      patch: null,
      errorCode: "not_found",
      error: `Model "${model}" is not in burn_mode_models.`,
    };
  }
  const next: BurnModeModelsMap = { ...current, [model]: enabled };
  return {
    ok: true,
    next,
    patch: { [model]: enabled },
    errorCode: null,
    error: null,
  };
}

/** Remove an existing per-model `burn_mode` override (sends `null` in PATCH payload). */
export function removeBurnModeModel(
  current: BurnModeModelsMap,
  model: string,
): BurnModeMutationResult {
  if (!Object.prototype.hasOwnProperty.call(current, model)) {
    return {
      ok: false,
      next: current,
      patch: null,
      errorCode: "not_found",
      error: `Model "${model}" is not in burn_mode_models.`,
    };
  }
  const next: BurnModeModelsMap = { ...current };
  delete next[model];
  return {
    ok: true,
    next,
    patch: { [model]: null },
    errorCode: null,
    error: null,
  };
}

/** Apply a `BurnModeModelsPatch` locally (for offline/demo fallback when daemon is unreachable). */
export function applyBurnModeModelsPatchLocal(
  current: BurnModeModelsMap,
  patch: BurnModeModelsPatch,
): BurnModeModelsMap {
  const next: BurnModeModelsMap = { ...current };
  for (const [key, value] of Object.entries(patch)) {
    if (value === null) {
      delete next[key];
    } else if (typeof value === "boolean") {
      const check = validateModelKey(key);
      if (check.valid) {
        next[check.normalizedKey] = value;
      }
    }
  }
  return next;
}
