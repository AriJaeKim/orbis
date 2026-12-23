import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import { V1_ROUTES } from "./generated/v1-client";

export type PeerRole = "main" | "backup" | "worker";

export interface ConfigSyncPeer {
  node_id: string;
  role: PeerRole;
  sync_status: string;
}

export interface ConfigSyncStatus {
  local_role: PeerRole;
  active_authority: string | null;
  config_revision: number;
  config_sha256: string | null;
  last_sync_at_ms: number | null;
  fallback_active: boolean;
  status: string;
  error: string | null;
}

export interface PeerConfigSync {
  config: ConfigSyncStatus;
  peers: ConfigSyncPeer[];
}

export type PeerConfigSyncAction =
  | { action: "set_role"; role: PeerRole; node_id?: string }
  | { action: "sync_config" };

function record(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function count(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

export function peerRole(value: unknown): PeerRole {
  return value === "main" || value === "backup" ? value : "worker";
}

/** Reads a linked-computers reply. Throws when the daemon does not report config sync, so it never looks healthy. */
export function parsePeerConfigSync(value: unknown): PeerConfigSync {
  const reply = record(value);
  const config = record(reply?.config_sync);
  if (!config) throw new Error("Config sync status is unavailable.");
  const rows = Array.isArray(reply?.peers) ? reply.peers : [];
  return {
    config: {
      local_role: peerRole(config.local_role),
      active_authority: text(config.active_authority),
      config_revision: count(config.config_revision) ?? 0,
      config_sha256: text(config.config_sha256),
      last_sync_at_ms: count(config.last_sync_at_ms),
      fallback_active: config.fallback_active === true,
      status: text(config.status) ?? "unknown",
      error: text(config.error),
    },
    peers: rows.flatMap((row): ConfigSyncPeer[] => {
      const peer = record(row);
      const node_id = text(peer?.node_id);
      return peer && node_id
        ? [{ node_id, role: peerRole(peer.role), sync_status: text(peer.sync_status) ?? "unknown" }]
        : [];
    }),
  };
}

async function browserRequest(url: string, init: RequestInit): Promise<unknown> {
  const response = await fetch(url, { credentials: "same-origin", cache: "no-store", ...init });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return response.json();
}

export async function fetchPeerConfigSync(): Promise<PeerConfigSync> {
  return parsePeerConfigSync(
    isLiveTauri()
      ? await invoke<unknown>("daemon_get_peers")
      : await browserRequest(V1_ROUTES.getPeers, { headers: { Accept: "application/json" } }),
  );
}

export async function changePeerConfigSync(payload: PeerConfigSyncAction): Promise<PeerConfigSync> {
  return parsePeerConfigSync(
    isLiveTauri()
      ? await invoke<unknown>("daemon_change_peer_config", { payload })
      : await browserRequest(V1_ROUTES.postPeers, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        }),
  );
}
