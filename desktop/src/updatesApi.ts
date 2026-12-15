// Local, signed manifest checks and independent daemon auto-updater controls.
import { apiJson } from "./panelWorkbench/panelFeeds";
import { V1_ROUTES } from "./generated/v1-client";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { isOfflineError, OFFLINE } from "./api";
import { errorCode, errorText } from "./format";

export type Verdict = "stay" | "update" | "warn" | "refused";
export type Reason =
  | "up_to_date"
  | "downgrade_refused"
  | "update_available"
  | "signature_invalid"
  | "key_unavailable"
  | "manifest_unreadable"
  | "manifest_malformed"
  | "installed_unknown"
  | "channel_mismatch"
  | "unsupported_reinstall"
  | "url_refused_airgap"
  | "url_not_supported"
  | "unc_refused_airgap"
  | "device_path_refused"
  | "path_invalid"
  | "path_not_absolute"
  | "not_json_file"
  | "file_missing"
  | "not_regular_file"
  | "too_large"
  | "channel_invalid";

export interface Artifact {
  kind: "patch" | "full";
  file: string;
  sha256: string;
  size: number;
}

export interface UpdateCheck {
  demo: boolean;
  verdict: Verdict;
  reason: Reason;
  airgap: boolean;
  selected_channel: string;
  signature_verified: boolean;
  installed: string | null;
  latest: string | null;
  min_supported: string | null;
  channel: string | null;
  required: boolean;
  rollback_sha: string | null;
  artifact: Artifact | null;
  published: string | null;
  notes_summary: string | null;
  update_command: string | null;
}

export interface BackupEntry {
  name: string;
  from_version: string | null;
}

export interface UpdateStatus {
  demo: boolean;
  installed: string | null;
  key_fingerprint: string | null;
  network_checks: boolean;
  last_check: string | null;
  last_status: string | null;
  backups: BackupEntry[];
  rollback_available: boolean;
  rollback_target: string | null;
  rollback_command: string;
}

export const CHANNELS = ["stable", "beta"] as const;
export type Channel = (typeof CHANNELS)[number];
export const DEFAULT_CHANNEL: Channel = "stable";
/// Airgap mode starts on: offline-safe until the user turns it off.
export const DEFAULT_AIRGAP = true;
/// Same limit as `updates::MAX_SOURCE_CHARS`.
export const MAX_SOURCE_CHARS = 1024;
export const UPDATE_COMMAND = "fleet-watch update --status";
export const ROLLBACK_COMMAND = "Restore the previous verified platform release";
const MANIFEST_EXTENSION = ".json";

export const VERDICT_LABEL: Record<Verdict, string> = {
  stay: "Stay",
  update: "Update available",
  warn: "Warning",
  refused: "Refused",
};

export const REASON_TEXT: Record<Reason, string> = {
  up_to_date: "The installed version is the latest signed release.",
  downgrade_refused: "The manifest names an older release. Fleet Watch never downgrades; use rollback to go back.",
  update_available: "A newer signed release is available.",
  signature_invalid: "The manifest signature does not match the packaged update key. Do not use this manifest.",
  key_unavailable: "The packaged update key could not be read, so the manifest cannot be trusted.",
  manifest_unreadable: "The manifest could not be read as JSON.",
  manifest_malformed: "The manifest is signed but its fields are not valid for a v1 release.",
  installed_unknown: "The installed version could not be read, so the manifest cannot be compared.",
  channel_mismatch: "The manifest is for a different release channel than the one selected.",
  unsupported_reinstall: "The installed version is below the release's minimum supported version. A fresh install is needed.",
  url_refused_airgap: "Airgap mode is on: URLs are refused. Choose a local manifest file.",
  url_not_supported: "This window never fetches over the network. Download the manifest yourself and choose the local file.",
  unc_refused_airgap: "Network share paths are refused in every mode. Copy the manifest to a local drive.",
  device_path_refused: "Device and verbatim paths are not accepted.",
  path_invalid: "Enter a manifest path.",
  path_not_absolute: "Enter the full path to the manifest file.",
  not_json_file: "The manifest must be a .json file.",
  file_missing: "No file exists at that path.",
  not_regular_file: "That path is not a regular file (folders and links are refused).",
  too_large: "The manifest is larger than 1 MiB.",
  channel_invalid: "Unknown release channel.",
};

function hasUrlScheme(s: string): boolean {
  if (s.includes("://")) return true;
  const colon = s.indexOf(":");
  if (colon < 2) return false; // a single letter before ':' is a Windows drive
  return /^[A-Za-z][A-Za-z0-9+.-]*$/.test(s.slice(0, colon));
}

function isDevicePath(s: string): boolean {
  const unified = s.replace(/\//g, "\\");
  return unified.startsWith("\\\\?\\") || unified.startsWith("\\\\.\\");
}

function isUncPath(s: string): boolean {
  return /^[\\/]{2}/.test(s);
}

function isAbsolutePath(s: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(s) || isUncPath(s) || s.startsWith("/");
}

// eslint-disable-next-line no-control-regex
const CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f]/;

/// Lexical pre-check mirroring `updates::classify_source`. Returns the refusal reason, or null to ask Rust.
export function classifySource(raw: string, airgap: boolean): Reason | null {
  const s = raw.trim();
  if (s.length === 0 || [...s].length > MAX_SOURCE_CHARS || CONTROL_CHARS.test(s)) return "path_invalid";
  if (hasUrlScheme(s)) return airgap ? "url_refused_airgap" : "url_not_supported";
  if (isDevicePath(s)) return "device_path_refused";
  if (isUncPath(s)) return "unc_refused_airgap"; // refused in every mode; the key name is the wire contract
  if (!isAbsolutePath(s)) return "path_not_absolute";
  if (!s.toLowerCase().endsWith(MANIFEST_EXTENSION)) return "not_json_file";
  return null;
}

function verdictOf(reason: Reason): Verdict {
  switch (reason) {
    case "up_to_date":
    case "downgrade_refused":
      return "stay";
    case "update_available":
      return "update";
    case "signature_invalid":
    case "key_unavailable":
    case "manifest_unreadable":
    case "manifest_malformed":
    case "installed_unknown":
    case "channel_mismatch":
    case "unsupported_reinstall":
      return "warn";
    default:
      return "refused";
  }
}

/// A refusal made without reading anything, in the same shape Rust returns.
export function refusedCheck(reason: Reason, channel: string, airgap: boolean, demo = false): UpdateCheck {
  return {
    demo,
    verdict: verdictOf(reason),
    reason,
    airgap,
    selected_channel: channel,
    signature_verified: false,
    installed: null,
    latest: null,
    min_supported: null,
    channel: null,
    required: false,
    rollback_sha: null,
    artifact: null,
    published: null,
    notes_summary: null,
    update_command: null,
  };
}

// ---------------------------------------------------------------------------------------------- demo data

const DEMO_INSTALLED = "0.4.2";
const DEMO_LATEST = "0.5.0";
const DEMO_SHA256 = "3f1c9a5e7b2d4f6081a3c5e7092b4d6f8a1c3e5f7092b4d6f8a1c3e5f7092b4d";

export function demoUpdateStatus(): UpdateStatus {
  return {
    demo: true,
    installed: DEMO_INSTALLED,
    key_fingerprint: "bba2bc9150f5100e",
    network_checks: false,
    last_check: null,
    last_status: null,
    backups: [{ name: "0.4.1-20261201-120000", from_version: "0.4.1" }],
    rollback_available: true,
    rollback_target: "0.4.1",
    rollback_command: ROLLBACK_COMMAND,
  };
}

/// Deterministic sample verdict for the browser preview; never shown inside the Tauri window.
export function demoUpdateCheck(channel: string, airgap: boolean): UpdateCheck {
  return {
    ...refusedCheck("update_available", channel, airgap, true),
    signature_verified: true,
    installed: DEMO_INSTALLED,
    latest: DEMO_LATEST,
    min_supported: "0.3.0",
    channel,
    artifact: { kind: "patch", file: `patch-${DEMO_INSTALLED}-to-${DEMO_LATEST}.zip`, sha256: DEMO_SHA256, size: 48_213 },
    published: "2026-12-01",
    notes_summary: "Sample release notes: faster meters and a new updates panel.",
    update_command: UPDATE_COMMAND,
  };
}

// ---------------------------------------------------------------------------------------------- loading

export const updatesApi = {
  status: async (): Promise<UpdateStatus> => {
    if (!isTauri()) throw OFFLINE;
    return invoke<UpdateStatus>("get_update_status");
  },
  check: async (path: string, channel: string, airgap: boolean): Promise<UpdateCheck> => {
    if (!isTauri()) throw OFFLINE;
    return invoke<UpdateCheck>("check_update_manifest", { path, channel, airgap });
  },
};

export interface StatusState {
  data: UpdateStatus | null;
  offline: string | null;
  error: string | null;
  errorCode: string | null;
}

/// Same rule as `applyLoadResult`: demo only when offline; a live error keeps the last live status.
export async function loadUpdateStatus(previous: StatusState | null, offlineEnv: boolean): Promise<StatusState> {
  try {
    return { data: await updatesApi.status(), offline: null, error: null, errorCode: null };
  } catch (err) {
    if (offlineEnv && isOfflineError(err)) {
      return { data: demoUpdateStatus(), offline: errorText(err), error: null, errorCode: null };
    }
    const kept = previous && previous.offline === null ? previous.data : null;
    return { data: kept, offline: null, error: errorText(err), errorCode: errorCode(err) };
  }
}

export interface CheckState {
  check: UpdateCheck | null;
  error: string | null;
  errorCode: string | null;
}

/// Refused input never reaches Rust. A real Tauri error is reported as an error with no verdict, never as demo data.
export async function runUpdateCheck(path: string, channel: string, airgap: boolean, offlineEnv: boolean): Promise<CheckState> {
  if (!(CHANNELS as readonly string[]).includes(channel)) {
    return { check: refusedCheck("channel_invalid", DEFAULT_CHANNEL, airgap), error: null, errorCode: null };
  }
  const refused = classifySource(path, airgap);
  if (refused) return { check: refusedCheck(refused, channel, airgap), error: null, errorCode: null };
  try {
    return { check: await updatesApi.check(path.trim(), channel, airgap), error: null, errorCode: null };
  } catch (err) {
    if (offlineEnv && isOfflineError(err)) {
      return { check: demoUpdateCheck(channel, airgap), error: null, errorCode: null };
    }
    return { check: null, error: errorText(err), errorCode: errorCode(err) };
  }
}

const UPDATER_STATUS = V1_ROUTES.getUpdaterStatus;
const UPDATER_ACTIONS = { remove: V1_ROUTES.postUpdaterRemove, restore: V1_ROUTES.postUpdaterRestore } as const;
export type UpdaterAction = keyof typeof UPDATER_ACTIONS;

export async function daemonUpdater(action?: UpdaterAction) {
  const reply = action
    ? await apiJson("POST", UPDATER_ACTIONS[action], {})
    : await apiJson("GET", UPDATER_STATUS);
  if (typeof reply.removed !== "boolean" || typeof reply.enabled !== "boolean" || (reply.removed && reply.enabled) ||
      (action && (reply.ok !== true || reply.removed !== (action === "remove")))) {
    throw new Error("Unconfirmed updater status");
  }
  return {
    enabled: reply.enabled,
    removed: reply.removed,
    rollbackSha: typeof reply.rollback_sha === "string" ? reply.rollback_sha : null,
    binarySha: typeof reply.rollback_binary_sha256 === "string" ? reply.rollback_binary_sha256 : null,
    cleared: typeof reply.cleared_schedules === "number" ? reply.cleared_schedules : null,
  };
}
