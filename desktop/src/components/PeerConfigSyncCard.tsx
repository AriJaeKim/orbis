import { useCallback, useEffect, useRef, useState } from "react";
import { CollapsibleCard } from "../CollapsibleCard";
import { useViewActive } from "../KeepAlive";
import {
  changePeerConfigSync,
  fetchPeerConfigSync,
  peerRole,
  type PeerConfigSync,
  type PeerConfigSyncAction,
  type PeerRole,
} from "../peerConfigSyncApi";
import "./fleetMeshSharing.css";

export const PEER_CONFIG_SYNC_CARD_ID = "peer-config-sync";
const REFRESH_MS = 10_000;

const ROLE_LABELS: Record<PeerRole, string> = { main: "Main", backup: "Backup", worker: "Worker" };
const ROLES = Object.keys(ROLE_LABELS) as PeerRole[];
const STATUS_LABELS: Record<string, string> = {
  in_sync: "In Sync",
  fallback_active: "Fallback Active",
  stale: "Stale",
  unconfigured: "Not set up",
  unknown: "Not checked",
  offline: "Offline",
  refused: "Refused",
};
const ERROR_TEXT: Record<string, string> = {
  main_not_selected: "Choose the Main computer.",
  main_not_linked: "Link the Main computer again.",
  main_refused: "Main refused this computer. Link it again on both computers.",
  main_not_ready: "Choose Main on that computer too.",
  main_offline: "Main is offline and no verified backup is available.",
  main_not_verified: "Main is offline. This computer must sync with Main once before it can use Backup.",
  main_and_backup_offline: "Main and Backup are offline. This computer keeps its last verified settings.",
  another_main: "Another computer is also set as Main. Keep only one.",
};

export function statusLabel(status: string): string {
  return STATUS_LABELS[status] ?? "Unknown";
}

export interface PeerConfigSyncCardProps {
  minimized?: boolean;
  onToggleMinimize?: (id: string) => void;
  load?: () => Promise<PeerConfigSync>;
  save?: (payload: PeerConfigSyncAction) => Promise<PeerConfigSync>;
}

interface NodeRowProps {
  label: string;
  role: PeerRole;
  status: string;
  disabled: boolean;
  onRole: (role: PeerRole) => void;
}

function NodeRow({ label, role, status, disabled, onRole }: NodeRowProps) {
  return (
    <tr>
      <td className="fms-col-machine">
        <span className="fms-machine-name">{label}</span>
      </td>
      <td>
        <span className={`fms-badge${role === "worker" ? "" : " fms-badge-self"}`}>{ROLE_LABELS[role]}</span>
      </td>
      <td>
        <span className={`fms-pill${status === "in_sync" ? " fms-pill-ok" : ""}`}>{statusLabel(status)}</span>
      </td>
      <td>
        <select
          aria-label={`Config role for ${label}`}
          value={role}
          disabled={disabled}
          onChange={(event) => onRole(peerRole(event.target.value))}
        >
          {ROLES.map((value) => (
            <option key={value} value={value}>
              {ROLE_LABELS[value]}
            </option>
          ))}
        </select>
      </td>
    </tr>
  );
}

export function PeerConfigSyncCard({
  minimized: controlledMinimized,
  onToggleMinimize,
  load = fetchPeerConfigSync,
  save = changePeerConfigSync,
}: PeerConfigSyncCardProps) {
  const [ownMinimized, setOwnMinimized] = useState(false);
  const minimized = controlledMinimized ?? ownMinimized;
  const [data, setData] = useState<PeerConfigSync | null>(null);
  const [saving, setSaving] = useState(false);
  const [pollError, setPollError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const active = useViewActive();
  // Hiding the card retires polls, but a role change belongs to the mounted card.
  const pollVersion = useRef(0);
  const pendingSave = useRef<symbol | null>(null);
  const refreshInFlight = useRef(false);

  const refresh = useCallback(async () => {
    if (pendingSave.current || refreshInFlight.current) return;
    refreshInFlight.current = true;
    const current = ++pollVersion.current;
    try {
      const next = await load();
      if (current !== pollVersion.current) return;
      setData(next);
      setPollError(null);
    } catch {
      if (current !== pollVersion.current) return;
      setData(null);
      setPollError("Config sync status is unavailable.");
    } finally {
      refreshInFlight.current = false;
    }
  }, [load]);

  // eslint-disable-next-line no-restricted-syntax -- polls the daemon while the card is open and active
  useEffect(() => {
    if (minimized || !active) return;
    let disposed = false;
    let timer: number | undefined;

    const scheduleNext = () => {
      if (disposed || document.hidden) return;
      window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        void poll();
      }, REFRESH_MS);
    };

    const poll = async () => {
      if (disposed || document.hidden) return;
      await refresh();
      scheduleNext();
    };

    const onVisibilityChange = () => {
      if (document.hidden) {
        window.clearTimeout(timer);
        timer = undefined;
      } else {
        void poll();
      }
    };

    if (!document.hidden) void poll();
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      pollVersion.current += 1;
    };
  }, [active, minimized, refresh]);

  // eslint-disable-next-line no-restricted-syntax -- ignore daemon save responses after unmount.
  useEffect(() => () => { pendingSave.current = null; }, []);

  const change = async (payload: PeerConfigSyncAction) => {
    if (pendingSave.current) return;
    const current = Symbol();
    pendingSave.current = current;
    pollVersion.current += 1;
    setSaving(true);
    setSaveError(null);
    try {
      const next = await save(payload);
      if (current === pendingSave.current) setData(next);
    } catch {
      if (current === pendingSave.current) {
        setSaveError("Could not update config sync. Check that the computers are linked and online.");
      }
    } finally {
      if (current === pendingSave.current) {
        pendingSave.current = null;
        setSaving(false);
      }
    }
  };

  const config = data?.config;
  const error = [saveError, pollError].filter(Boolean).join(" ");
  const summary = config ? `${ROLE_LABELS[config.local_role]} · ${statusLabel(config.status)}` : "Status unavailable";

  return (
    <CollapsibleCard
      id={PEER_CONFIG_SYNC_CARD_ID}
      title="Main / Backup Config Sync"
      summary={summary}
      minimized={minimized}
      onToggleMinimize={onToggleMinimize ?? (() => setOwnMinimized((value) => !value))}
    >
      <div className="fms-card-body">
        {error && (
          <div className="banner error" role="alert">
            {error}
          </div>
        )}
        {!data && !error && <p className="fms-note">Loading config sync…</p>}
        {config && (
          <>
            <p className="fms-note" role="status">
              {statusLabel(config.status)} · Revision {config.config_revision} · Last sync{" "}
              {config.last_sync_at_ms ? new Date(config.last_sync_at_ms).toLocaleString() : "never"}
            </p>
            {config.error && (
              <p className="fms-note">
                {ERROR_TEXT[config.error] ?? `Config sync needs attention: ${config.error}`}
              </p>
            )}
            <div className="fms-matrix-wrap">
              <table className="fms-matrix" aria-label="Config sync roles">
                <thead>
                  <tr>
                    <th scope="col" className="fms-col-machine">
                      Computer
                    </th>
                    <th scope="col">Role</th>
                    <th scope="col">Status</th>
                    <th scope="col">Change role</th>
                  </tr>
                </thead>
                <tbody>
                  <NodeRow
                    label="This computer"
                    role={config.local_role}
                    status={config.status}
                    disabled={saving}
                    onRole={(role) => void change({ action: "set_role", role })}
                  />
                  {data.peers.map((peer) => (
                    <NodeRow
                      key={peer.node_id}
                      label={peer.node_id}
                      role={peer.role}
                      status={peer.sync_status}
                      disabled={saving}
                      onRole={(role) => void change({ action: "set_role", role, node_id: peer.node_id })}
                    />
                  ))}
                </tbody>
              </table>
            </div>
            <div>
              <button type="button" disabled={saving} onClick={() => void change({ action: "sync_config" })}>
                {saving ? "Syncing…" : "Sync Now"}
              </button>
            </div>
          </>
        )}
      </div>
    </CollapsibleCard>
  );
}
