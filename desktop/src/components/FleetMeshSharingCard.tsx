import { useOnReshow } from "../KeepAlive";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { CollapsibleCard } from "../CollapsibleCard";
import {
  createDefaultFleetSharingConfig,
  fetchFleetPeers,
  patchFleetSharing,
  type FleetCapability,
  type FleetPeer,
  type FleetPeersResponse,
  type FleetSharingConfig,
  type FleetSharingPatch,
  type PeerSharingOverrides,
} from "../daemonApi";
import "./fleetMeshSharing.css";

export const FLEET_MESH_SHARING_CARD_ID = "fleet-mesh-sharing";

export interface CapabilityColumn {
  key: FleetCapability;
  label: string;
}

export const CAPABILITY_COLUMNS: readonly CapabilityColumn[] = [
  { key: "local_llms", label: "Local LLMs" },
  { key: "rag", label: "RAG" },
  { key: "skills", label: "Skills" },
  { key: "services", label: "Services" },
  { key: "schedules", label: "Schedules" },
  { key: "updates", label: "Updates" },
] as const;

const TOTAL_CAPABILITY_COUNT = CAPABILITY_COLUMNS.length;
const CGNAT_OCTET_FIRST = 100;
const CGNAT_OCTET_SECOND_MIN = 64;
const CGNAT_OCTET_SECOND_MAX = 127;
const IPV4_PART_COUNT = 4;

export interface FleetMeshSharingCardProps {
  minimized?: boolean;
  onToggleMinimize?: (id: string) => void;
  initialData?: FleetPeersResponse;
  loadPeers?: () => Promise<FleetPeersResponse>;
  saveSharing?: (patch: FleetSharingPatch) => Promise<FleetSharingConfig>;
}

function isTailscaleCgnatIp(ip: string): boolean {
  const parts = ip.split(".");
  if (parts.length !== IPV4_PART_COUNT) return false;
  const first = Number(parts[0]);
  const second = Number(parts[1]);
  return (
    Number.isInteger(first) &&
    Number.isInteger(second) &&
    first === CGNAT_OCTET_FIRST &&
    second >= CGNAT_OCTET_SECOND_MIN &&
    second <= CGNAT_OCTET_SECOND_MAX
  );
}

function firstCgnatIp(peer: FleetPeer): string | null {
  for (const ip of peer.tailscale_ips) {
    if (isTailscaleCgnatIp(ip)) return ip;
  }
  if (peer.ip && isTailscaleCgnatIp(peer.ip)) return peer.ip;
  return null;
}

export function normalizePeerKey(raw: string): string {
  return raw.trim().replace(/\.+$/, "").toLowerCase();
}

export function resolvePeerKey(peer: FleetPeer): string {
  const candidate = peer.dns_name ?? peer.dns ?? peer.host;
  return normalizePeerKey(candidate);
}

function findPeerOverrides(config: FleetSharingConfig, peer: FleetPeer): { key: string; overrides: PeerSharingOverrides } {
  const primaryKey = resolvePeerKey(peer);
  if (Object.prototype.hasOwnProperty.call(config.peers, primaryKey)) {
    return { key: primaryKey, overrides: config.peers[primaryKey] ?? {} };
  }
  const hostKey = normalizePeerKey(peer.host);
  if (Object.prototype.hasOwnProperty.call(config.peers, hostKey)) {
    return { key: hostKey, overrides: config.peers[hostKey] ?? {} };
  }
  return { key: primaryKey, overrides: {} };
}

function countPeerOverrides(config: FleetSharingConfig): number {
  let count = 0;
  for (const overrides of Object.values(config.peers)) {
    for (const col of CAPABILITY_COLUMNS) {
      if (typeof overrides[col.key] === "boolean") {
        count += 1;
      }
    }
  }
  return count;
}

export function FleetMeshSharingCard(props: FleetMeshSharingCardProps) {
  const {
    minimized: controlledMinimized,
    onToggleMinimize,
    initialData,
    loadPeers = fetchFleetPeers,
    saveSharing = patchFleetSharing,
  } = props;

  const [uncontrolledMinimized, setUncontrolledMinimized] = useState(false);
  const minimized = controlledMinimized ?? uncontrolledMinimized;
  const handleToggleMinimize = useCallback(
    (id: string) => {
      if (onToggleMinimize) {
        onToggleMinimize(id);
      } else {
        setUncontrolledMinimized((prev) => !prev);
      }
    },
    [onToggleMinimize],
  );

  const [confirmed, setConfig] = useState<FleetSharingConfig>(() =>
    initialData ? initialData.fleet_sharing : createDefaultFleetSharingConfig(true),
  );
  const [peers, setPeers] = useState<FleetPeer[]>(() => (initialData ? initialData.peers : []));
  const [legacyResponse, setLegacyResponse] = useState<boolean>(() => Boolean(initialData?.legacy));
  const [loading, setLoading] = useState<boolean>(() => !initialData);
  const [pending, setPending] = useState<FleetSharingConfig | null>(null);
  const config = pending ?? confirmed;
  const saving = pending !== null;
  const saveRevision = useRef(0);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialData) return;
    let active = true;
    const revision = saveRevision.current;
    setLoading(true);
    setError(null);
    async function refresh() {
      try {
        const res = await loadPeers();
        if (!active) return;
        // A PATCH replaces the sharing config only. The peer inventory is still useful.
        if (revision === saveRevision.current) setConfig(res.fleet_sharing);
        setPeers(res.peers);
        setLegacyResponse(res.legacy);
      } catch (err) {
        if (active && revision === saveRevision.current) {
          setError((current) => current ?? (err instanceof Error ? err.message : "Failed to load fleet peers."));
        }
      } finally {
        if (active) setLoading(false);
      }
    }
    void refresh();
    return () => { active = false; };
  }, [initialData, loadPeers]);

  useOnReshow(() => {
    if (initialData) return;
    const revision = saveRevision.current;
    void loadPeers().then((res) => {
      if (revision === saveRevision.current) setConfig(res.fleet_sharing);
      setPeers(res.peers);
      setLegacyResponse(res.legacy);
    }).catch(() => undefined);
  });

  const applyOptimisticPatch = useCallback(
    async (nextConfig: FleetSharingConfig, patch: FleetSharingPatch) => {
      setPending(nextConfig);
      setError(null);
      try {
        const updated = await saveSharing(patch);
        saveRevision.current += 1;
        setConfig(updated);
        setError(null);
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to save fleet sharing setting.");
      } finally {
        setPending(null);
      }
    },
    [saveSharing],
  );

  const handleToggleGlobal = (cap: FleetCapability, nextValue: boolean) => {
    const nextConfig: FleetSharingConfig = {
      ...config,
      [cap]: nextValue,
    };
    const patch: FleetSharingPatch = { [cap]: nextValue };
    void applyOptimisticPatch(nextConfig, patch);
  };

  const handleTogglePeer = (peerKey: string, cap: FleetCapability, nextValue: boolean) => {
    const existing = config.peers[peerKey] ?? {};
    const nextConfig: FleetSharingConfig = {
      ...config,
      peers: {
        ...config.peers,
        [peerKey]: {
          ...existing,
          [cap]: nextValue,
        },
      },
    };
    const patch: FleetSharingPatch = {
      peers: {
        [peerKey]: {
          [cap]: nextValue,
        },
      },
    };
    void applyOptimisticPatch(nextConfig, patch);
  };

  const handleResetPeerCell = (peerKey: string, cap: FleetCapability) => {
    const existing = { ...(config.peers[peerKey] ?? {}) };
    delete existing[cap];
    const nextPeers = { ...config.peers };
    if (Object.keys(existing).length === 0) {
      delete nextPeers[peerKey];
    } else {
      nextPeers[peerKey] = existing;
    }
    const nextConfig: FleetSharingConfig = {
      ...config,
      peers: nextPeers,
    };
    const patch: FleetSharingPatch = {
      peers: {
        [peerKey]: {
          [cap]: null,
        },
      },
    };
    void applyOptimisticPatch(nextConfig, patch);
  };

  const enabledDefaultsCount = useMemo(
    () => CAPABILITY_COLUMNS.filter((col) => config[col.key]).length,
    [config],
  );
  const overrideCount = useMemo(() => countPeerOverrides(config), [config]);
  const summaryText = `${enabledDefaultsCount}/${TOTAL_CAPABILITY_COUNT} defaults ON${
    overrideCount > 0 ? ` · ${overrideCount} custom ${overrideCount === 1 ? "override" : "overrides"}` : ""
  }`;

  return (
    <CollapsibleCard
      id={FLEET_MESH_SHARING_CARD_ID}
      title="Fleet Mesh Sharing"
      summary={summaryText}
      headerExtra={
        <div className="fms-header-pills">
          <span className={`fms-pill${enabledDefaultsCount === TOTAL_CAPABILITY_COUNT ? " fms-pill-ok" : ""}`}>
            {enabledDefaultsCount}/{TOTAL_CAPABILITY_COUNT} defaults ON
          </span>
          {overrideCount > 0 && (
            <span className="fms-pill fms-pill-override">
              {overrideCount} custom {overrideCount === 1 ? "peer override" : "peer overrides"}
            </span>
          )}
        </div>
      }
      minimized={minimized}
      onToggleMinimize={handleToggleMinimize}
    >
      <div className="fms-card-body">
        {error && (
          <div className="banner error" role="alert">
            {error}
          </div>
        )}

        <div className="fms-matrix-wrap">
          <table className="fms-matrix" aria-label="Tailscale Fleet Mesh Sharing Matrix">
            <thead>
              <tr>
                <th scope="col" className="fms-col-machine">
                  Machine
                </th>
                {CAPABILITY_COLUMNS.map((col) => (
                  <th key={col.key} scope="col">
                    {col.label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              <tr className="fms-row-defaults">
                <td className="fms-col-machine">
                  <div className="fms-machine-head">
                    <span className="fms-machine-name">All Peers (Default)</span>
                  </div>
                </td>
                {CAPABILITY_COLUMNS.map((col) => (
                  <td key={col.key} className="fms-cell">
                    <input
                      type="checkbox"
                      className="fms-toggle"
                      aria-label={`Default ${col.label}`}
                      checked={config[col.key]}
                      disabled={saving}
                      onChange={(e) => handleToggleGlobal(col.key, e.target.checked)}
                    />
                  </td>
                ))}
              </tr>

              {peers.map((peer) => {
                const { key: peerKey, overrides } = findPeerOverrides(config, peer);
                const cgnatIp = firstCgnatIp(peer);
                const tooltip = peer.dns_name ?? peer.dns ?? peer.host;

                return (
                  <tr key={peerKey}>
                    <td className="fms-col-machine">
                      <div className="fms-machine-head">
                        <span
                          className={`fms-led ${peer.online ? "fms-led-ok" : "fms-led-muted"}`}
                          aria-label={peer.online ? `${peer.host} online` : `${peer.host} offline`}
                        />
                        <span className="fms-machine-name" title={tooltip}>
                          {peer.host}
                        </span>
                        {peer.is_self && <span className="fms-badge fms-badge-self">self</span>}
                      </div>
                      <div className="fms-machine-meta">
                        <span className="fms-badge mono">{peer.os}</span>
                        {cgnatIp && <span className="fms-badge mono">{cgnatIp}</span>}
                        {peer.local_llms.map((llm) => (
                          <span
                            key={`${llm.kind}-${llm.port}`}
                            className={`fms-badge mono ${llm.reachable ? "fms-badge-llm-ok" : "fms-badge-llm-muted"}`}
                            title={llm.endpoint}
                          >
                            {llm.kind}:{llm.port}
                          </span>
                        ))}
                      </div>
                    </td>
                    {CAPABILITY_COLUMNS.map((col) => {
                      const overrideValue = overrides[col.key];
                      const isOverridden = typeof overrideValue === "boolean";
                      const effective = isOverridden ? overrideValue : config[col.key];

                      return (
                        <td
                          key={col.key}
                          className={`fms-cell${isOverridden ? " fms-cell-overridden" : ""}`}
                          onDoubleClick={() => {
                            if (isOverridden && !saving) {
                              handleResetPeerCell(peerKey, col.key);
                            }
                          }}
                        >
                          <div className="fms-cell-inner">
                            <input
                              type="checkbox"
                              className="fms-toggle"
                              aria-label={`Toggle ${col.label} for ${peer.host}`}
                              checked={effective}
                              disabled={saving}
                              onChange={(e) => handleTogglePeer(peerKey, col.key, e.target.checked)}
                            />
                            {isOverridden && (
                              <button
                                type="button"
                                className="fms-reset-btn"
                                aria-label={`Reset ${col.label} override for ${peer.host}`}
                                disabled={saving}
                                onClick={() => handleResetPeerCell(peerKey, col.key)}
                              >
                                reset
                              </button>
                            )}
                          </div>
                        </td>
                      );
                    })}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>

        {loading && <p className="fms-note">Loading Tailscale fleet peers…</p>}
        {!loading && peers.length === 0 && (
          <div className="fms-empty">
            No Tailscale peers discovered yet. Global defaults still apply when peers join.
          </div>
        )}
        {legacyResponse && (
          <p className="fms-note">
            Legacy daemon response detected: defaults are synced with share_tailscale_local_llms.
          </p>
        )}
      </div>
    </CollapsibleCard>
  );
}
