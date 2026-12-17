// Persisted per-provider pacing for a browser-hosted Desktop page. The Tauri window persists through the native
// `set_provider_pacing_mode` command; a page served by fw-daemon talks to the same daemon routes Web uses:
//   write  POST /v1/providers/pacing-mode  { provider_id, mode }
//   read   GET  /v1/status -> status.provider_pacing_modes  (config.json + toggles, a persisted hold wins)
// so a change made here, in Web, or by the daemon shows identically everywhere. This module must not import `api.ts`.

import { browserDaemonFetchJson } from "./browserDaemonTransport";
import { PACING_MODES } from "./registry";
import type { PacingMode, ProvidersPacingView } from "./types";

export const ROUTE_PACING_MODE = "/v1/providers/pacing-mode";
export const ROUTE_STATUS = "/v1/status";

const aliasGroups = [["claude", "anthropic"], ["codex", "openai"], ["gemini", "antigravity", "agy"]];
export function pacingAliases(id: string): readonly string[] {
  return aliasGroups.find(group => group.includes(id)) ?? [id];
}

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

/** Registry rows with the daemon's effective modes laid over the configured ones; the view is now persisted. */
export function withPersistedModes(view: ProvidersPacingView, modes: Record<string, PacingMode>): ProvidersPacingView {
  return {
    ...view,
    overrides_persisted: true,
    pacing: view.pacing.map((row) => {
      const mode = pacingAliases(row.provider_id).some(id => modes[id] === "hold")
        ? "hold" : modes[row.provider_id] ?? row.configured_mode;
      return { ...row, mode, session_override: mode !== row.configured_mode };
    }),
  };
}

export async function browserPersistedModes(): Promise<Record<string, PacingMode>> {
  const reply = await browserDaemonFetchJson({ method: "GET", path: ROUTE_STATUS, requireSchemaVersion: true });
  return parsePacingModes(isObj(reply.status) ? reply.status.provider_pacing_modes : undefined);
}

/** Resolves only once the daemon has written the mode; rejects with the daemon's real reason otherwise. */
export async function browserSetPacingMode(providerId: string, mode: PacingMode): Promise<void> {
  await browserDaemonFetchJson({
    method: "POST",
    path: ROUTE_PACING_MODE,
    body: { provider_id: providerId, mode },
    requireSchemaVersion: false,
  });
}
