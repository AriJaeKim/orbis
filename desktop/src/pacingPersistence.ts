// Persisted per-provider pacing for a browser-hosted Desktop page. The Tauri window persists through the native
// `set_provider_pacing_mode` command; a page served by fw-daemon talks to the same daemon routes Web uses:
//   write  POST /v1/providers/pacing-mode  { provider_id, mode }
//   read   GET  /v1/status -> status.provider_pacing_modes  (config.json + toggles, a persisted hold wins)
// so a change made here, in Web, or by the daemon shows identically everywhere. This module must not import `api.ts`.

import { browserDaemonFetchJson } from "./browserDaemonTransport";
import { PACING_MODES, pacingAliases } from "./registry";
import type { PacingMode, ProvidersPacingView, ShellError } from "./types";

export const ROUTE_PACING_MODE = "/v1/providers/pacing-mode";
export const ROUTE_STATUS = "/v1/status";
export const PACING_UNCONFIRMED: ShellError = {
  code: "pacing_unconfirmed",
  message: "The pacing change is unconfirmed. Refresh to check the active mode.",
};

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** Persisted modes from a daemon `provider_pacing_modes` object; entries with an unknown mode are skipped. */
export function parsePacingModes(value: unknown): Record<string, PacingMode> {
  const out: Record<string, PacingMode> = {};
  if (!isObj(value)) return out;
  for (const [id, mode] of Object.entries(value)) {
    if ((PACING_MODES as readonly unknown[]).includes(mode)) out[id] = mode as PacingMode;
  }
  return out;
}

function persistedMode(modes: Record<string, PacingMode>, id: string): PacingMode | undefined {
  return pacingAliases(id).some(alias => modes[alias] === "hold") ? "hold" : modes[id];
}

/** Read the requested provider before sanitizeView removes custom IDs from the persisted map. */
export function nativePersistedMode(reply: unknown, providerId: string): PacingMode | undefined {
  return isObj(reply) ? persistedMode(parsePacingModes(reply.persisted_modes), providerId) : undefined;
}

/** Registry rows with the daemon's effective modes laid over the configured ones; the view is now persisted. */
export function withPersistedModes(view: ProvidersPacingView, modes: Record<string, PacingMode>): ProvidersPacingView {
  return {
    ...view,
    overrides_persisted: true,
    persisted_modes: modes,
    pacing: view.pacing.map((row) => {
      const mode = persistedMode(modes, row.provider_id) ?? row.configured_mode;
      return { ...row, mode, session_override: mode !== row.configured_mode };
    }),
  };
}

let statusModesInFlight: Promise<Record<string, unknown>> | null = null;

function fetchStatusModes(): Promise<Record<string, unknown>> {
  if (statusModesInFlight !== null) return statusModesInFlight;
  const run = browserDaemonFetchJson({
    method: "GET",
    path: ROUTE_STATUS,
    requireSchemaVersion: true,
  }).finally(() => {
    if (statusModesInFlight === run) statusModesInFlight = null;
  });
  statusModesInFlight = run;
  return run;
}

export async function browserPersistedModes(requiredProvider?: string): Promise<Record<string, PacingMode>> {
  const reply = requiredProvider
    ? await browserDaemonFetchJson({ method: "GET", path: ROUTE_STATUS, requireSchemaVersion: true })
    : await fetchStatusModes();
  const modes = parsePacingModes(isObj(reply.status) ? reply.status.provider_pacing_modes : undefined);
  // A registry default may match the request even when status has no evidence of the write.
  if (requiredProvider && !persistedMode(modes, requiredProvider)) throw PACING_UNCONFIRMED;
  return modes;
}

/** Resolves only once the daemon has written the mode; rejects with the daemon's real reason otherwise. */
export async function browserSetPacingMode(providerId: string, mode: PacingMode): Promise<void> {
  statusModesInFlight = null;
  const reply = await browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_PACING_MODE,
    body: { provider_id: providerId, mode },
    requireSchemaVersion: false,
  });
  if (!isObj(reply.provider_pacing_modes)) throw PACING_UNCONFIRMED;
}
