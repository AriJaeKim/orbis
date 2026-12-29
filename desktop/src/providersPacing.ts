// Provider pacing rules and readouts for the Providers & Pacing panel, unit-tested in providersPacing.test.ts.

import { api } from "./api";
import type { LoadState } from "./App";
import type { DaemonClientError } from "./daemonErrors";
import { PACING_UNCONFIRMED } from "./pacingPersistence";
import { PACING_MODE_CATALOG } from "./generated/pacing-modes";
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

const pacingText = (field: "label" | "hint") =>
  Object.fromEntries(PACING_MODE_CATALOG.map((mode) => [mode.wire, mode[field]])) as Record<PacingMode, string>;

export const PACING_LABEL = pacingText("label");

export const PACING_HINT = pacingText("hint");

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
  /// A rejection or an unconfirmed change keeps the last known view.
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
    // Losing the reply (including a timeout) can follow a successful commit.
    const error = e as Partial<DaemonClientError> | null;
    const code = error?.daemon_code ?? error?.code;
    // A 500 config_unavailable can follow a failed rollback. Only 503 rules out the write.
    const refused = code === "unknown_provider" || code === "invalid_pacing_mode" || code === "config_write_failed"
      || code === "invalid_input" || code === "unauthorized" || code === "daemon_rejected"
      || code === "absent" || code === "http_disabled" || code === "invalid_endpoint"
      || (error?.http_status === 503 && (code === "config_unavailable" || code === "endpoint_unavailable"));
    const actionError = refused ? `Pacing not changed. ${saveErrorText(e)}` : PACING_UNCONFIRMED.message;
    return { state: prev, actionError };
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
