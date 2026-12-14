// The only bridge to the Rust commands. Outside the Tauri window (a plain browser preview) every call reports
// "offline" so the views fall back to clearly marked demo data.

import { invoke, isTauri } from "@tauri-apps/api/core";
import {
  browserGetDaemonLiveView,
  browserGetProviderConfig,
  browserGetProvidersPacing,
  isBrowserDaemonActive,
  isBrowserHostedOrigin,
  probeBrowserDaemon,
} from "./browserDaemonTransport";
import type { DaemonLiveView } from "./daemonApi";
import { browserPersistedModes, browserSetPacingMode, withPersistedModes } from "./pacingPersistence";
import { sanitizeView } from "./registry";
import type {
  DashboardSnapshot, DiagnosticsExport, LicenseStatus, PacingMode, ProviderConfig, ProvidersPacingView, ShellError,
} from "./types";

export const OFFLINE: ShellError = { code: "offline", message: "Not running inside the Fleet Watch window." };

export function isOfflineError(error: unknown): boolean {
  const e = error as Partial<ShellError> | null;
  return Boolean(e && e.code === OFFLINE.code);
}

export function isLiveTauri(): boolean {
  try {
    return typeof isTauri === "function" ? isTauri() : false;
  } catch {
    return false;
  }
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isLiveTauri()) throw OFFLINE;
  return args === undefined ? invoke<T>(command) : invoke<T>(command, args);
}

async function liveViewCall(): Promise<DaemonLiveView> {
  if (isLiveTauri()) {
    return invoke<DaemonLiveView>("get_daemon_live_view");
  }
  if (isBrowserHostedOrigin() && await probeBrowserDaemon()) {
    return browserGetDaemonLiveView();
  }
  throw OFFLINE;
}

async function providersCall(): Promise<ProviderConfig> {
  if (isLiveTauri()) {
    return invoke<ProviderConfig>("get_provider_config");
  }
  if (isBrowserDaemonActive()) {
    return browserGetProviderConfig();
  }
  throw OFFLINE;
}

async function providersPacingCall(): Promise<ProvidersPacingView> {
  if (isLiveTauri()) {
    return sanitizeView(await invoke<unknown>("get_providers_pacing"));
  }
  if (isBrowserDaemonActive()) {
    // The page is served by the daemon: lay the daemon's persisted modes (config.json + toggles) over the registry.
    const view = sanitizeView(await browserGetProvidersPacing());
    return sanitizeView(withPersistedModes(view, await browserPersistedModes()));
  }
  throw OFFLINE;
}

/** Persist one mode through the daemon (Tauri command or the daemon's own route), then re-read the shared state. */
async function setPacingModeCall(providerId: string, mode: PacingMode): Promise<ProvidersPacingView> {
  if (isLiveTauri()) return sanitizeView(await invoke<unknown>("set_provider_pacing_mode", { providerId, mode }));
  if (isBrowserDaemonActive()) {
    await browserSetPacingMode(providerId, mode);
    return providersPacingCall();
  }
  throw OFFLINE;
}

export const api = {
  dashboard: () => call<DashboardSnapshot>("get_dashboard_snapshot"),
  /// Live daemon view with snapshot fallback (Step 9); uses same-origin fw-daemon HTTP when hosted in browser.
  liveView: () => liveViewCall(),
  providers: () => providersCall(),
  /// Provider registry v1 + pacing, whitelisted by sanitizeView before anything keeps it.
  providersPacing: () => providersPacingCall(),
  /// Persisted to the daemon (config.json `provider_pacing_modes`); rejects with the daemon's reason if the write
  /// fails. Rust takes `provider_id` as `providerId` (Tauri's camelCase argument names).
  setPacingMode: (providerId: string, mode: PacingMode): Promise<ProvidersPacingView> => setPacingModeCall(providerId, mode),
  license: () => call<LicenseStatus>("get_license_status"),
  exportDiagnostics: () => call<DiagnosticsExport>("export_diagnostics_bundle"),
};
