import { useEffect, useState } from "react";
import { V1_CLIENT } from "../generated/v1-client";
import { HostBadge } from "../HostBadge";
import { useViewActive } from "../KeepAlive";
import { apiJson } from "../panelWorkbench/panelFeeds";
import { isPageHidden, startVisibleInterval } from "../useIdlePreload";
import "./fleetMeshSharing.css";

const POLL_MS = 5000;

type Activity = {
  thread_id: string;
  source: string;
  title: string;
  status: string;
  model: string | null;
  provider: string | null;
  current_activity: string | null;
};
type Computer = {
  host_id: string;
  host_name: string;
  is_local: boolean;
  status: string;
  partial?: boolean;
  threads: Activity[] | null;
};
type Network = { hosts: Computer[]; links_available: boolean };

const nullableText = (value: unknown) => value === null || typeof value === "string";

async function loadActivity(): Promise<Network> {
  const data = await V1_CLIENT.getFleetThreads(apiJson);
  const hosts = data.hosts;
  if (!Array.isArray(hosts) || !hosts.length || !hosts.every((h: Computer) =>
    h && typeof h.host_id === "string" && typeof h.host_name === "string" && typeof h.status === "string" &&
    (h.status === "online" ? Array.isArray(h.threads) && h.threads.every((t: Activity) =>
      t && typeof t.thread_id === "string" && typeof t.title === "string" && typeof t.status === "string" &&
      typeof t.source === "string" && nullableText(t.model) && nullableText(t.provider) && nullableText(t.current_activity))
      : h.threads === null))) throw new Error("Invalid fleet activity");
  return { hosts, links_available: data.links_available !== false };
}

export function FleetThreads() {
  const active = useViewActive();
  const [network, setNetwork] = useState<Network | null | undefined>();
  // eslint-disable-next-line no-restricted-syntax -- Subscribe to daemon activity only while Fleet is open.
  useEffect(() => {
    if (!active) return;
    let disposed = false;
    let busy = false;
    async function refresh() {
      if (isPageHidden() || busy) return;
      busy = true;
      const result = await loadActivity().catch(() => null);
      if (!disposed) setNetwork(result);
      busy = false;
    }
    void refresh();
    const stop = startVisibleInterval(refresh, POLL_MS);
    return () => { disposed = true; stop(); };
  }, [active]);
  if (!network) return <p className="muted">{network === null ? "Network activity unavailable." : "Loading live threads..."}</p>;
  return <div className="fms-card-body">
    {network.hosts.map(host => (
      <section key={host.host_id} aria-label={host.host_name}>
        <div className="fms-header-pills">
          <HostBadge name={host.host_name} className="fms-pill" />
          <span className={host.threads ? "fms-pill fms-pill-ok" : "fms-pill"}>{host.status}</span>
          {host.is_local && <span className="muted">This computer</span>}
          {host.threads && <span className="muted">{host.partial ? "Partial results" : host.threads.length + " active"}</span>}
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
}
