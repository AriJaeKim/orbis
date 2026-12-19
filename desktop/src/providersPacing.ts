// Provider pacing rules and readouts for the Providers & Pacing panel, unit-tested in providersPacing.test.ts.

import { api } from "./api";
import type { LoadState } from "./App";
import { BURN_LABEL, UNKNOWN, pct, saveErrorText } from "./format";
import { PACING_MODES } from "./registry";
import type {
  MeterRow,
  NormalizedProviderV1,
  PacingMode,
  ProviderRegistryEnvelopeV1,
  ProvidersPacingView,
  RegistryAuthMode,
  RegistryProtocol,
  ShellError,
} from "./types";

export { PACING_MODES };
/// Points of headroom at or under which a cap readout is flagged as near.
export const NEAR_CAP_PTS = 5;
/// Models listed on a provider card before the rest collapse into "+N more".
export const MODELS_SHOWN = 3;

/// The fixed message Rust sends for this code (contract.rs `ShellError::new`).
export const UNKNOWN_PROVIDER: ShellError = {
  code: "unknown_provider",
  message: "That provider is not in the provider registry.",
};

export const PACING_LABEL: Record<PacingMode, string> = {
  auto: "Auto",
  slow: "Slow",
  normal: "Normal",
  catch_up: "Catch-up",
  burn: "Burn",
  hold: "Hold",
  never_hold: "Never hold",
  never_hold_slow: "Never hold (slow)",
};

export const PACING_HINT: Record<PacingMode, string> = {
  auto: "Let the daemon choose the pace.",
  slow: "Reduce spending to conserve quota.",
  normal: "Follow even pace for the week.",
  catch_up: "Spend faster until usage is back on pace.",
  burn: "Ignore over-pace holds under the hard cap.",
  hold: "Hold new work on this provider.",
  never_hold_slow: "Skip pacing delays. Start one worker when the host is idle. Hard limits still apply.",
  never_hold: "Skip pacing delays. Explicit holds and hard limits still apply.",
};

export const REGISTRY_AUTH_LABEL: Record<RegistryAuthMode, string> = {
  subscription: "Subscription",
  api_key: "API key (env)",
  local: "Local",
};

export const PROTOCOL_LABEL: Record<RegistryProtocol, string> = {
  anthropic: "Anthropic API",
  openai: "OpenAI-compatible",
  gemini: "Gemini API",
  cli: "CLI",
  custom: "Custom",
};

// ---------------------------------------------------------------------------------------------- pacing rules

/// Rust `configured_mode`: schema v1 persists only `enabled` and `burn_mode`.
export function configuredMode(p: NormalizedProviderV1): PacingMode {
  if (!p.enabled) return "hold";
  return p.burn_mode ? "burn" : "normal";
}

/// Rust `pacing_view`, for the offline demo: one row per registry provider in id order.
export function buildPacingView(
  registry: ProviderRegistryEnvelopeV1,
  overrides: Partial<Record<string, PacingMode>>,
  meterFor: (id: string) => string | null,
): ProvidersPacingView {
  const pacing = registry.ok
    ? Object.keys(registry.providers).sort().map((id) => {
        const p = registry.providers[id];
        const configured = configuredMode(p);
        const mode = overrides[id] ?? configured;
        return { provider_id: id, configured_mode: configured, mode, session_override: mode !== configured,
          meter_source: meterFor(id), unmetered: p.unmetered };
      })
    : [];
  return { registry, pacing, overrides_persisted: false };
}

/// Rust `apply_override` on an already-loaded view (offline demo): choosing the configured mode clears the override.
export function applyPacingLocal(view: ProvidersPacingView, providerId: string, mode: PacingMode): ProvidersPacingView {
  if (!view.registry.ok || !view.pacing.some((r) => r.provider_id === providerId)) throw UNKNOWN_PROVIDER;
  return {
    ...view,
    pacing: view.pacing.map((r) => (r.provider_id === providerId ? { ...r, mode, session_override: mode !== r.configured_mode } : r)),
  };
}

export interface PacingChange {
  state: LoadState<ProvidersPacingView> | null;
  /// Why the change was refused; the loaded view is kept as it was.
  actionError: string | null;
}

/// Set a provider's mode: locally on demo data when offline, otherwise through `set_provider_pacing_mode`.
export async function changePacing(
  prev: LoadState<ProvidersPacingView> | null,
  providerId: string,
  mode: PacingMode,
  offlineEnv: boolean,
): Promise<PacingChange> {
  try {
    // Demo data is only ever changed locally, and only outside the window (the same rule as applyLoadResult).
    if (offlineEnv && prev !== null && prev.offline !== null && prev.data !== null) {
      return { state: { ...prev, data: applyPacingLocal(prev.data, providerId, mode) }, actionError: null };
    }
    const data = await api.setPacingMode(providerId, mode);
    return { state: { data, offline: null, error: null, errorCode: null }, actionError: null };
  } catch (e) {
    return { state: prev, actionError: saveErrorText(e) };
  }
}

// ---------------------------------------------------------------------------------------------- readouts

export type CapState = "none" | "unknown" | "ok" | "near" | "at_cap";

export interface CapReadout {
  state: CapState;
  text: string;
}

/// Usage against a percent cap. Unknown usage is never treated as 0.
export function capReadout(used: number | null | undefined, cap: number | null): CapReadout {
  if (cap === null) return { state: "none", text: "No cap" };
  if (typeof used !== "number" || !Number.isFinite(used)) return { state: "unknown", text: `Cap ${pct(cap)} · usage ${UNKNOWN}` };
  const headroom = cap - used;
  if (headroom <= 0) return { state: "at_cap", text: `${pct(used)} of ${pct(cap)} cap · at cap` };
  const state: CapState = headroom <= NEAR_CAP_PTS ? "near" : "ok";
  return { state, text: `${pct(used)} of ${pct(cap)} cap · ${pct(headroom)} headroom` };
}

/// The registry carries no spend data, so a monthly cap is shown as a limit only.
export function monthlyReadout(cap: number | null): CapReadout {
  if (cap === null) return { state: "none", text: "No monthly cap" };
  const dollars = cap.toLocaleString("en-US", { minimumFractionDigits: 0, maximumFractionDigits: 2 });
  return { state: "unknown", text: `$${dollars} monthly cap · spend not tracked` };
}

export function usageFor(meterSource: string | null, meters: MeterRow[] | null | undefined): MeterRow | null {
  if (!meterSource || !meters) return null;
  return meters.find((m) => m.source === meterSource) ?? null;
}

/// How a provider authenticates, by reference only: an env-var NAME and whether it is set, never a value.
export function keyRef(p: NormalizedProviderV1): string {
  if (p.auth_mode === "subscription") return "Subscription sign-in (no key)";
  if (p.api_key_env === null) return p.auth_mode === "local" ? "No key (local)" : UNKNOWN;
  return `$${p.api_key_env} · ${p.api_key_present ? "set" : "not set"}`;
}

export function modelsText(models: string[]): string {
  if (models.length === 0) return "Any (not listed)";
  const shown = models.slice(0, MODELS_SHOWN).join(", ");
  const rest = models.length - MODELS_SHOWN;
  return rest > 0 ? `${shown} +${rest} more` : shown;
}

export function burnPolicyText(p: NormalizedProviderV1): string {
  return BURN_LABEL[p.burn_model_policy];
}
