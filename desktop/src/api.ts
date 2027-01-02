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
import {
  LICENSE_CUSTOMER_HIDDEN, parseExpiry, redactLicenseFields, type LicenseFields, type LicenseSnapshot,
  type LicenseVerification,
} from "./components/license/licenseModel";
import type { OrbisDependencyNode, OrbisFlowSnapshot } from "./components/orbis-flowchart/orbisFlowchartState";
import type { TokenEconomicsCardProps } from "./components/token-economics/TokenEconomicsCard";
import {
  browserPersistedModes, browserSetPacingMode, nativePersistedMode, PACING_UNCONFIRMED, withPersistedModes,
} from "./pacingPersistence";
import { isRecord } from "./lib/guardsAndStorage";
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

let liveViewInFlight: Promise<DaemonLiveView> | null = null;
let orbisSnapshotInFlight: Promise<unknown> | null = null;

function singleFlight<T>(
  get: () => Promise<T> | null,
  set: (next: Promise<T> | null) => void,
  load: () => Promise<T>,
): Promise<T> {
  const existing = get();
  if (existing !== null) return existing;
  const run = load().finally(() => {
    if (get() === run) set(null);
  });
  set(run);
  return run;
}

async function liveViewCall(): Promise<DaemonLiveView> {
  return singleFlight(
    () => liveViewInFlight,
    (next) => { liveViewInFlight = next; },
    async () => {
      if (isLiveTauri()) {
        return invoke<DaemonLiveView>("get_daemon_live_view");
      }
      if (isBrowserHostedOrigin() && await probeBrowserDaemon()) {
        return browserGetDaemonLiveView();
      }
      throw OFFLINE;
    },
  );
}

function orbisSnapshotCall(): Promise<unknown> {
  return singleFlight(
    () => orbisSnapshotInFlight,
    (next) => { orbisSnapshotInFlight = next; },
    () => call<unknown>("get_orbis_snapshot"),
  );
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

async function providersPacingCall(requiredProvider?: string): Promise<ProvidersPacingView> {
  if (isLiveTauri()) {
    return sanitizeView(await invoke<unknown>("get_providers_pacing"));
  }
  if (isBrowserDaemonActive()) {
    // The page is served by the daemon: lay the daemon's persisted modes (config.json + toggles) over the registry.
    const view = sanitizeView(await browserGetProvidersPacing());
    return sanitizeView(withPersistedModes(view, await browserPersistedModes(requiredProvider)));
  }
  throw OFFLINE;
}

/** Persist one mode through the daemon (Tauri command or the daemon's own route), then re-read the shared state. */
async function setPacingModeCall(providerId: string, mode: PacingMode): Promise<ProvidersPacingView> {
  const native = isLiveTauri();
  if (!native && !isBrowserDaemonActive()) throw OFFLINE;
  const reply = native
    ? await invoke<unknown>("set_provider_pacing_mode", { providerId, mode })
    : await browserSetPacingMode(providerId, mode);
  if (native && nativePersistedMode(reply, providerId) !== mode) throw PACING_UNCONFIRMED;
  let view: ProvidersPacingView;
  try {
    view = native ? sanitizeView(reply) : await providersPacingCall(providerId);
  } catch {
    // A refusal of the follow-up GET says nothing about the preceding POST.
    throw PACING_UNCONFIRMED;
  }
  const row = view.pacing.find(item => item.provider_id === providerId);
  if (!view.overrides_persisted || view.effective_verified === false || row?.mode !== mode) throw PACING_UNCONFIRMED;
  return view;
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
  /// Live license state from the daemon's v1/license (the reply object, unknown values kept as `null`).
  daemonLicense: () => call<unknown>("get_daemon_license_status"),
  /// Persist a pasted `license.json` through the daemon, which verifies the signature before keeping it.
  importLicense: (licenseJson: string) => call<unknown>("import_license_json", { licenseJson }),
  tokenEconomics: () => call<TokenEconomicsCardProps["payload"]>("get_token_economics"),
  /// The daemon's redacted v1/status object; map it with `orbisFromStatus` before display.
  orbisSnapshot: () => orbisSnapshotCall(),
};

/// Daemon v1/license statuses the card can show; anything else (e.g. `missing`) means no installed license.
const DAEMON_LICENSE_VERIFICATIONS: ReadonlySet<string> = new Set<LicenseVerification>(["valid", "expired", "invalid"]);
/// Schema of the signed license document the daemon verified.
const DAEMON_LICENSE_SCHEMA = 1;
/// The daemon never returns the customer name; the card shows this instead.
export const DAEMON_LICENSE_CUSTOMER_HIDDEN = LICENSE_CUSTOMER_HIDDEN;
/// Thrown by `importAndReloadLicense` when the daemon's import reply does not confirm a stored, signed license.
export const LICENSE_IMPORT_REFUSED: ShellError = {
  code: "license_import_refused", message: "The daemon did not confirm the license import.",
};
/// Keys of the daemon's v1/status object that the Orbis flowchart reads; anything else is dropped.
const ORBIS_STATUS_KEYS = [
  "generated_at", "backlog", "services", "providers", "open_prs", "gate_queue", "team_gate", "merged_recent", "merged",
] as const satisfies readonly (keyof OrbisFlowSnapshot)[];

/// Daemon license reply → the card's snapshot. Fail-closed: an unknown status or reply is "no license"
/// (Perpetual Fallback). The whole reply must be coherent or it is refused the same way: `valid` is `true`
/// exactly when `status` is "valid", `perpetual_fallback` is a boolean, a valid or expired license carries a
/// readable signed edition, seat count and expiry, and an invalid one carries none of them.
export function licenseFromDaemon(reply: unknown): LicenseSnapshot | null {
  if (!isRecord(reply) || typeof reply.status !== "string" || !DAEMON_LICENSE_VERIFICATIONS.has(reply.status)) return null;
  if (reply.valid !== (reply.status === "valid") || typeof reply.perpetual_fallback !== "boolean") return null;
  const { edition, seats, expiry } = reply;
  const expiryUnixSecs = typeof expiry === "string" ? parseExpiry(expiry) : null;
  const readable = typeof edition === "string" && edition.trim() !== "" && Number.isSafeInteger(seats)
    && (seats as number) >= 1 && expiryUnixSecs !== null;
  const blank = edition == null && seats == null && expiry == null;
  if (reply.status === "invalid" ? !blank : !readable) return null;
  return {
    verification: reply.status as LicenseVerification,
    fields: readable
      ? { schema: DAEMON_LICENSE_SCHEMA, customer: DAEMON_LICENSE_CUSTOMER_HIDDEN, edition, seats: seats as number,
          expiry: expiry as string, expiryUnixSecs }
      : null,
  };
}

/// Daemon v1/status object → the flowchart snapshot (only the sections it reads; unknown values stay `null`).
export function orbisFromStatus(reply: unknown): OrbisFlowSnapshot | null {
  if (!isRecord(reply)) return null;
  return Object.fromEntries(ORBIS_STATUS_KEYS.filter((key) => key in reply).map((key) => [key, reply[key]]));
}

/// Live token-economics payload as the card accepts it; `null` until a live source feeds one (renders Unknown).
export type TokenEconomicsPayload = TokenEconomicsCardProps["payload"];

/// Release panels the daemon can feed. A field is `undefined` when it was not asked for or its call failed.
export interface LiveReleasePanels {
  tokenEconomics?: TokenEconomicsPayload;
  license?: LicenseSnapshot | null;
  orbisSnapshot?: OrbisFlowSnapshot | null;
}

/// Host-fed data for the release panels. Every field is optional and fails closed when absent:
/// token economics reads Unknown (never 0), the license reads Perpetual Fallback (never Commercial),
/// and the flowchart reads "Snapshot unavailable". The shell loads each missing live field from the daemon.
export interface ReleasePanelsInput extends LiveReleasePanels {
  orbisDependencies?: readonly OrbisDependencyNode[];
}

/// A pasted license has passed only the local screen, not the Rust verifier: it stays "unverified",
/// so the card can never show Commercial Active from an import alone. Its customer is never kept.
export function importedLicenseSnapshot(fields: LicenseFields): LicenseSnapshot {
  return { fields: redactLicenseFields(fields), verification: "unverified" };
}

/// Load the release panels the host left out of `given`. Each call settles on its own, and a failed one reads
/// `undefined`, so its panel fails closed (Unknown, Perpetual Fallback, "Snapshot unavailable").
export async function loadReleasePanels(given: ReleasePanelsInput): Promise<LiveReleasePanels> {
  const settle = async <T>(key: keyof LiveReleasePanels, load: () => Promise<T>) =>
    given[key] === undefined ? load().catch(() => undefined) : undefined;
  const [tokenEconomics, license, orbisSnapshot] = await Promise.all([
    settle("tokenEconomics", () => api.tokenEconomics()),
    settle("license", async () => licenseFromDaemon(await api.daemonLicense())),
    settle("orbisSnapshot", async () => orbisFromStatus(await api.orbisSnapshot())),
  ]);
  return { tokenEconomics, license, orbisSnapshot };
}

/// `prev` when `next` holds the same values (e.g. every call offline), so a reload does not re-render the shell.
export function keepSamePanels(prev: LiveReleasePanels, next: LiveReleasePanels): LiveReleasePanels {
  const keys = new Set([...Object.keys(prev), ...Object.keys(next)] as (keyof LiveReleasePanels)[]);
  return [...keys].every((key) => prev[key] === next[key]) ? prev : next;
}

/// Persist a pasted license through the daemon, then re-read what the daemon now holds. Rejects when the
/// daemon refuses the file or cannot be reached, and with `LICENSE_IMPORT_REFUSED` when its reply does not
/// confirm the import: a stored signed license answers with a coherent "valid" or "expired" license view.
export async function importAndReloadLicense(licenseJson: string): Promise<LicenseSnapshot | null> {
  const imported = licenseFromDaemon(await api.importLicense(licenseJson));
  if (imported === null || imported.verification === "invalid") throw LICENSE_IMPORT_REFUSED;
  return licenseFromDaemon(await api.daemonLicense());
}
