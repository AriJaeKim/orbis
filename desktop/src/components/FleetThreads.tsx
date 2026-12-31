import { shareSnapshot } from "../pollSnapshot";
import { memo, useEffect, useState } from "react";
import { V1_CLIENT } from "../generated/v1-client";
import { HostBadge } from "../HostBadge";
import { useViewActive } from "../KeepAlive";
import { apiJson } from "../panelWorkbench/panelFeeds";
import { usePageHidden } from "../useIdlePreload";
import "./fleetMeshSharing.css";

const POLL_MS = 5000;

export type Activity = {
  thread_id: string;
  source: string;
  title: string;
  status: string;
  model: string | null;
  provider: string | null;
  current_activity: string | null;
};
export type Computer = {
  host_id: string;
  peer_id?: string;
  host_name: string;
  is_local: boolean;
  status: string;
  partial?: boolean;
  threads: Activity[] | null;
  recent?: Activity[];
};
type Network = { hosts: Computer[]; links_available: boolean };

const nullableText = (value: unknown) => value === null || typeof value === "string";

async function loadActivity(): Promise<Network> {
  const data = await V1_CLIENT.getFleetThreads(apiJson);
  const hosts = data.hosts;
  if (!Array.isArray(hosts) || !hosts.length || !hosts.every((h: Computer) =>
    h && typeof h.host_id === "string" && (h.peer_id === undefined || h.peer_id === h.host_id) && typeof h.host_name === "string" && typeof h.status === "string" &&
    (h.status === "online" ? Array.isArray(h.threads) && (h.recent === undefined || Array.isArray(h.recent)) && [...h.threads, ...(h.recent ?? [])].every((t: Activity) =>
      t && typeof t.thread_id === "string" && typeof t.title === "string" && typeof t.status === "string" &&
      typeof t.source === "string" && nullableText(t.model) && nullableText(t.provider) && nullableText(t.current_activity))
      : h.threads === null))) throw new Error("Invalid fleet activity");
  return { hosts, links_available: data.links_available !== false };
}

export function useFleetActivity() {
  const active = useViewActive();
  const hidden = usePageHidden();
  const visible = active && !hidden;
  const [network, setNetwork] = useState<Network | null | undefined>();
  const [stale, setStale] = useState(false);
  // eslint-disable-next-line no-restricted-syntax -- Subscribe to daemon activity only while Fleet is open.
  useEffect(() => {
    if (!visible) {
      setStale(true);
      return;
    }
    let last: Network | null | undefined;
    let disposed = false;
    let busy = false;
    async function refresh() {
      if (busy) return;
      busy = true;
      const result = await loadActivity().catch(() => null);
      if (disposed) return;
      busy = false;
      const next = shareSnapshot(last, result);
      if (last === next) return;
      last = next;
      setNetwork(next);
      setStale(false);
    }
    void refresh();
    const timer = window.setInterval(refresh, POLL_MS);
    return () => { disposed = true; window.clearInterval(timer); };
  }, [visible]);
  return { network, stale };
}

export const FleetThreads = memo(function FleetThreads() {
  const { network, stale } = useFleetActivity();
  if (!network) return <p className="muted">{network === null ? "Network activity unavailable." : "Loading live threads..."}</p>;
  return <div className="fms-card-body">
    {stale && <p className="muted" role="status">Refreshing network activity. Showing previous results.</p>}
    {network.hosts.map(host => (
      <section key={host.host_id} aria-label={host.host_name}>
        <div className="fms-header-pills">
          <HostBadge name={host.host_name} className="fms-pill" />
          <span className={host.threads && !stale ? "fms-pill fms-pill-ok" : "fms-pill"}>{host.status}</span>
          {host.is_local && <span className="muted">This computer</span>}
          {host.threads && !stale && <span className="muted">{host.partial ? "Partial results" : host.threads.length + " active"}</span>}
        </div>
        {host.threads?.map(row => (
          <div className="fleet-activity-row" key={row.source + ":" + row.thread_id}>
            <span className="fms-pill">{row.status}</span>
            <strong>{row.title || row.thread_id}</strong>
            <span className="muted">{row.model || row.provider || "Model unknown"}</span>
            {row.current_activity && row.current_activity !== row.title && <div className="muted">{row.current_activity}</div>}
          </div>
        ))}
      </section>
    ))}
    {!network.links_available && <p className="muted">Linked computers unavailable.</p>}
  </div>;
});
