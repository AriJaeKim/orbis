// Schema-v1 registry/pacing sanitizer: everything that crosses IPC goes through sanitizeView, so only whitelisted
// fields survive (a stray credential-looking property never reaches component state) and an unknown schema
// version fails closed. Unit-tested in providersPacing.test.ts.

import { PACING_MODE_CATALOG } from "./generated/pacing-modes";
import {
  PROVIDERS_SCHEMA_VERSION,
  type BurnModelPolicy,
  type NormalizedProviderV1,
  type PacingMode,
  type ProviderCapsV1,
  type ProviderPacing,
  type ProviderRegistryEnvelopeV1,
  type ProvidersPacingView,
  type RegistryAuthMode,
  type RegistryProtocol,
  type ShellError,
  type ValidationErrorV1,
} from "./types";

export const PACING_MODES: PacingMode[] = PACING_MODE_CATALOG.map((mode) => mode.wire);
const aliasGroups = [["claude", "anthropic"], ["codex", "openai"], ["gemini", "antigravity", "agy"]];
export function pacingAliases(id: string): readonly string[] {
  return aliasGroups.find(group => group.includes(id)) ?? [id];
}

const AUTH_MODES: RegistryAuthMode[] = ["subscription", "api_key", "local"];
const PROTOCOLS: RegistryProtocol[] = ["anthropic", "openai", "gemini", "cli", "custom"];
const BURN_MODEL_POLICIES: BurnModelPolicy[] = ["task_aligned", "higher_effort", "highest"];
/// Same rule as the registry's `api_key_env`: anything else is never displayed.
export const ENV_NAME = /^[A-Z][A-Z0-9_]{1,127}$/;

/// The fixed message Rust sends for this code (contract.rs `ShellError::new`).
export const SCHEMA_MISMATCH: ShellError = {
  code: "schema_mismatch",
  message: "This window does not match the installed Fleet Watch version.",
};

// ---------------------------------------------------------------------------------------------- sanitizing

type Raw = Record<string, unknown>;

function isObject(v: unknown): v is Raw {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function oneOf<T extends string>(v: unknown, allowed: readonly T[]): T {
  if (typeof v === "string" && (allowed as readonly string[]).includes(v)) return v as T;
  throw SCHEMA_MISMATCH;
}

function bool(v: unknown): boolean {
  if (typeof v === "boolean") return v;
  throw SCHEMA_MISMATCH;
}

function str(v: unknown): string {
  if (typeof v === "string") return v;
  throw SCHEMA_MISMATCH;
}

function optStr(v: unknown): string | null {
  return v === null || v === undefined ? null : str(v);
}

function optNum(v: unknown): number | null {
  if (v === null || v === undefined) return null;
  if (typeof v === "number" && Number.isFinite(v)) return v;
  throw SCHEMA_MISMATCH;
}

function caps(v: unknown): ProviderCapsV1 {
  if (!isObject(v)) throw SCHEMA_MISMATCH;
  return { weekly_pct: optNum(v.weekly_pct), five_hour_pct: optNum(v.five_hour_pct), monthly_usd: optNum(v.monthly_usd) };
}

function provider(id: string, v: unknown): NormalizedProviderV1 {
  if (!isObject(v) || v.id !== id || v.schema_version !== PROVIDERS_SCHEMA_VERSION || !Array.isArray(v.models)) {
    throw SCHEMA_MISMATCH;
  }
  const envName = optStr(v.api_key_env);
  return {
    id,
    schema_version: PROVIDERS_SCHEMA_VERSION,
    enabled: bool(v.enabled),
    display_name: optStr(v.display_name),
    auth_mode: oneOf(v.auth_mode, AUTH_MODES),
    protocol: oneOf(v.protocol, PROTOCOLS),
    base_url: optStr(v.base_url),
    // A name that is not an env-var name is dropped rather than shown.
    api_key_env: envName !== null && ENV_NAME.test(envName) ? envName : null,
    api_key_present: bool(v.api_key_present),
    unmetered: bool(v.unmetered),
    models: v.models.map(str),
    burn_mode: bool(v.burn_mode),
    burn_model_policy: oneOf(v.burn_model_policy, BURN_MODEL_POLICIES),
    caps: caps(v.caps),
  };
}

function validationError(v: unknown): ValidationErrorV1 {
  if (!isObject(v)) throw SCHEMA_MISMATCH;
  return { code: str(v.code), path: str(v.path), message: str(v.message) };
}

export function sanitizeRegistry(v: unknown): ProviderRegistryEnvelopeV1 {
  if (!isObject(v) || v.schema_version !== PROVIDERS_SCHEMA_VERSION || !isObject(v.providers) || !Array.isArray(v.errors)) {
    throw SCHEMA_MISMATCH;
  }
  const ok = bool(v.ok);
  const providers: Record<string, NormalizedProviderV1> = {};
  // A blocked registry is an empty set, whatever else arrived (contract rule: ok === false is fail-closed).
  if (ok) {
    for (const [id, entry] of Object.entries(v.providers)) providers[id] = provider(id, entry);
  }
  return { schema_version: PROVIDERS_SCHEMA_VERSION, ok, source: optStr(v.source), providers, errors: v.errors.map(validationError) };
}

function pacingRow(v: unknown, registry: ProviderRegistryEnvelopeV1): ProviderPacing {
  if (!isObject(v)) throw SCHEMA_MISMATCH;
  const id = str(v.provider_id);
  if (!Object.prototype.hasOwnProperty.call(registry.providers, id)) throw SCHEMA_MISMATCH;
  const configured = oneOf(v.configured_mode, PACING_MODES);
  const mode = oneOf(v.mode, PACING_MODES);
  return {
    provider_id: id,
    configured_mode: configured,
    mode,
    session_override: mode !== configured,
    meter_source: optStr(v.meter_source),
    unmetered: bool(v.unmetered),
  };
}

/// The view as the window keeps it; throws SCHEMA_MISMATCH for anything that is not schema v1.
export function sanitizeView(v: unknown): ProvidersPacingView {
  if (!isObject(v) || !Array.isArray(v.pacing)) throw SCHEMA_MISMATCH;
  const registry = sanitizeRegistry(v.registry);
  const pacing = registry.ok ? v.pacing.map((row) => pacingRow(row, registry)) : [];
  const persisted: Record<string, PacingMode> = {};
  if (isObject(v.persisted_modes)) {
    for (const id of [...aliasGroups.flat(), "bonsai", "ollama"]) {
      const mode = v.persisted_modes[id];
      if (typeof mode === "string" && PACING_MODES.includes(mode as PacingMode)) persisted[id] = mode as PacingMode;
    }
  }
  return {
    ...(Object.keys(persisted).length ? { persisted_modes: persisted } : {}),
    registry, pacing, overrides_persisted: v.overrides_persisted === true,
    ...(v.effective_verified === false ? { effective_verified: false } : {}),
  };
}
