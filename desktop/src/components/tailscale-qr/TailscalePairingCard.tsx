import { useOnReshow } from "../../KeepAlive";
import { useCallback, useEffect, useMemo, useState } from "react";
import { CollapsibleCard } from "../../CollapsibleCard";
import { fetchFleetPeers, type FleetPeer, type FleetPeersResponse } from "../../daemonApi";
import { TailscaleQrCard } from "./TailscaleQrCard";
import { validateTailscalePairingUrl } from "./tailscaleQrModel";
import "./tailscaleQr.css";

export const TAILSCALE_PAIRING_CARD_ID = "fleet-tailscale-pairing";

const HTTPS_SCHEME_PREFIX = "https://";

export type LocalTailscaleStatus = "connected" | "offline" | "configured" | "unconfigured";

export interface TailscalePairingInfo {
  status: LocalTailscaleStatus;
  pairingUrl: string;
  deviceLabel: string | undefined;
  selfIp: string | null;
  peerCount: number;
  onlinePeerCount: number;
}

export interface TailscalePairingCardProps {
  minimized?: boolean;
  onToggleMinimize?: (id: string) => void;
  /** Optional comma/whitespace-separated MagicDNS host list from local preferences. */
  configuredHosts?: string;
  /** Optional preloaded fleet peers response (skips initial fetch when provided). */
  initialData?: FleetPeersResponse;
  /** Injectable peers loader (defaults to `fetchFleetPeers`). */
  loadPeers?: () => Promise<FleetPeersResponse>;
}

function candidateToPairingUrl(raw: string): string | null {
  const cleaned = raw.trim().replace(/\.+$/, "");
  if (!cleaned) return null;
  const candidate = cleaned.includes("://") ? cleaned : `${HTTPS_SCHEME_PREFIX}${cleaned}`;
  const check = validateTailscalePairingUrl(candidate);
  return check.valid ? check.parsed.normalizedUrl : null;
}

function extractConfiguredPairingUrl(configuredHosts: string | undefined): string {
  if (!configuredHosts) return "";
  for (const token of configuredHosts.split(/[\s,;]+/)) {
    const valid = candidateToPairingUrl(token);
    if (valid) return valid;
  }
  return "";
}

function selfPeerIp(peer: FleetPeer | undefined): string | null {
  if (!peer) return null;
  if (peer.tailscale_ips.length > 0) return peer.tailscale_ips[0] ?? null;
  return peer.ip;
}

/**
 * Pure helper: derive local Tailscale status and HTTPS MagicDNS pairing URL
 * from live fleet peer telemetry and optional local preferences.
 */
export function deriveTailscalePairingInfo(
  response: FleetPeersResponse | null,
  configuredHosts?: string,
): TailscalePairingInfo {
  const peers = response?.peers ?? [];
  const selfPeer = peers.find((p) => p.is_self);
  const onlinePeerCount = peers.filter((p) => p.online).length;

  const selfDnsCandidate = selfPeer?.dns_name ?? selfPeer?.dns ?? "";
  const selfUrl = candidateToPairingUrl(selfDnsCandidate);
  const fallbackUrl = extractConfiguredPairingUrl(configuredHosts);
  const pairingUrl = selfUrl ?? fallbackUrl;

  let status: LocalTailscaleStatus = "unconfigured";
  if (selfPeer) {
    status = selfPeer.online && pairingUrl.length > 0 ? "connected" : "offline";
  } else if (pairingUrl.length > 0) {
    status = "configured";
  }

  return {
    status,
    pairingUrl,
    deviceLabel: selfPeer?.host,
    selfIp: selfPeerIp(selfPeer),
    peerCount: peers.length,
    onlinePeerCount,
  };
}

const STATUS_LABEL: Record<LocalTailscaleStatus, string> = {
  connected: "Tailscale Connected",
  offline: "Tailscale Offline",
  configured: "MagicDNS Configured",
  unconfigured: "Not Detected",
};

export function TailscalePairingCard(props: TailscalePairingCardProps) {
  const {
    minimized: controlledMinimized,
    onToggleMinimize,
    configuredHosts,
    initialData,
    loadPeers = fetchFleetPeers,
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

  const [peersData, setPeersData] = useState<FleetPeersResponse | null>(() => initialData ?? null);
  const [loading, setLoading] = useState<boolean>(() => !initialData);
  const [customUrl, setCustomUrl] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const next = await loadPeers();
      setPeersData(next);
    } catch {
      setPeersData(null);
    } finally {
      setLoading(false);
    }
  }, [loadPeers]);

  // eslint-disable-next-line no-restricted-syntax -- read Tailscale peers from the daemon on mount.
  useEffect(() => {
    if (!initialData) {
      void refresh();
    }
  }, [initialData, refresh]);
  useOnReshow(() => { if (!initialData) void refresh(); });

  const info = useMemo(
    () => deriveTailscalePairingInfo(peersData, configuredHosts),
    [peersData, configuredHosts],
  );

  const effectiveUrl = customUrl ?? info.pairingUrl;
  const summaryText = info.deviceLabel
    ? `${STATUS_LABEL[info.status]} · ${info.deviceLabel} · ${info.onlinePeerCount}/${info.peerCount} peers online`
    : STATUS_LABEL[info.status];

  return (
    <CollapsibleCard
      id={TAILSCALE_PAIRING_CARD_ID}
      title="Tailscale Status & Mobile Pairing"
      summary={summaryText}
      headerExtra={
        <span
          className={`tsqr-pill ${info.status === "connected" ? "tsqr-pill-ok" : "tsqr-pill-muted"}`}
          data-testid="tailscale-pairing-status"
        >
          {STATUS_LABEL[info.status]}
        </span>
      }
      minimized={minimized}
      onToggleMinimize={handleToggleMinimize}
    >
      <div className="stack" data-testid="tailscale-pairing-section">
        <div className="tsqr-status-bar">
          <div className="tsqr-status-facts">
            <span>
              <strong>Local node:</strong> {info.deviceLabel ?? "Not detected"}
            </span>
            {info.selfIp && (
              <span>
                <strong>Tailscale IP:</strong> <code>{info.selfIp}</code>
              </span>
            )}
            <span>
              <strong>Peers:</strong> {info.onlinePeerCount}/{info.peerCount} online
            </span>
          </div>
          <button
            type="button"
            className="tsqr-btn"
            disabled={loading}
            onClick={() => void refresh()}
            data-testid="tailscale-pairing-refresh-btn"
          >
            {loading ? "Checking…" : "Refresh status"}
          </button>
        </div>

        <TailscaleQrCard
          pairingUrl={effectiveUrl}
          deviceLabel={info.deviceLabel}
          editable
          onPairingUrlChange={setCustomUrl}
        />
      </div>
    </CollapsibleCard>
  );
}
