// Linked computers. What each could run now is kept apart from what it ran before.
import type { PeerReadinessView } from "../../generated/v1-contract";
import { capacityText } from "./RoleHealthStep";

const STATUS: Record<string, string> = { online: "Online", offline: "Offline", login_required: "Sign-in needed" };

export function PeerReadinessList({ readiness }: { readiness: PeerReadinessView | null }) {
  if (!readiness) return <p className="fms-note">Linked computers: unknown. Orbis did not report them.</p>;
  if (!readiness.peers.length) return <p className="fms-note">No linked computers.</p>;
  return (
    <section className="po-stack" aria-label="Linked computers">
      <h4 className="ob-section-title">Linked computers</h4>
      {readiness.peers.map((peer) => (
        <article key={peer.node_id} className="po-group" aria-label={peer.node_id}>
          <div className="ob-section-head">
            <strong>{peer.node_id}</strong>
            <span className={`fms-pill${peer.status === "online" ? " fms-pill-ok" : ""}`}>{STATUS[peer.status] ?? peer.status}</span>
          </div>
          <p className="fms-note">Capacity: {capacityText(peer.capacity)}</p>
          <h5 className="ob-section-title">Available runners</h5>
          {peer.agents.length ? (
            <ul className="po-list" aria-label={`Available runners on ${peer.node_id}`}>
              {peer.agents.map((agent) => <li key={agent.provider}>{agent.provider}: {agent.models.join(", ") || "no models listed"}</li>)}
            </ul>
          ) : <p className="fms-note">None reported.</p>}
          <h5 className="ob-section-title">Recent workers</h5>
          {peer.runs.length ? (
            <ul className="po-list" aria-label={`Recent workers on ${peer.node_id}`}>
              {peer.runs.map((run) => <li key={run.id}>{run.provider} / {run.model}: {run.state}, {run.updated_at}</li>)}
            </ul>
          ) : <p className="fms-note">None reported.</p>}
        </article>
      ))}
    </section>
  );
}
