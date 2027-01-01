import { CollapsibleCard } from "../CollapsibleCard";
import { countActiveHooks, PRO_HOOK_DEFS, type ProOperatorEnvelope } from "../shellState";

export function SafetyEnvelopeCard({
  envelope,
  minimized,
  onToggleMinimize,
}: {
  envelope: ProOperatorEnvelope;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
}) {
  const configuredCount = countActiveHooks(envelope.hooks);
  return (
    <CollapsibleCard
      id="safety-envelope"
      title="Safety Hooks & Resource Gates"
      summary={`${configuredCount}/${PRO_HOOK_DEFS.length} hooks · RAM ${envelope.ramGatePct}%`}
      headerExtra={<span className="chip ok mono">{configuredCount}/{PRO_HOOK_DEFS.length} Configured (local preferences)</span>}
      minimized={minimized}
      onToggleMinimize={onToggleMinimize}
    >
      <dl className="facts">
        <dt>RAM Gate</dt><dd className="mono">{envelope.ramGatePct}%</dd>
        <dt>CPU Gate</dt><dd className="mono">{envelope.cpuGatePct === "off" ? "Off" : `${envelope.cpuGatePct}%`}</dd>
        <dt>Storage Free Gate</dt><dd className="mono">{envelope.diskFreeGb === "auto" ? "Auto" : `${envelope.diskFreeGb} GB min`}</dd>
      </dl>
      <div className="ob-hook-list">
        {PRO_HOOK_DEFS.map((h) => (
          <div key={h.key} className="ob-hook-item">
            <div className="ob-hook-main">
              <div className="ob-option-name">{h.label}</div>
              <div className="ob-hook-involves">
                <span className="ob-hook-involves-lbl">Involves:</span> {h.involves}
              </div>
            </div>
            <span className={`chip mono${envelope.hooks[h.key] ? " ok" : ""}`}>
              {envelope.hooks[h.key] ? "Configured" : "Off"}
            </span>
          </div>
        ))}
      </div>
    </CollapsibleCard>
  );
}

export function FleetEnvelopeCard({
  envelope,
  minimized,
  onToggleMinimize,
}: {
  envelope: ProOperatorEnvelope;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
}) {
  return (
    <CollapsibleCard
      id="fleet-envelope"
      title="Fleet Parallel Caps & Tailscale Envs"
      summary={`Runs: ${envelope.maxParallelRuns} · PR Cap: ${envelope.openPrQueueCap}`}
      headerExtra={
        <span className={`chip mono${envelope.tailscaleEnabled ? " ok" : ""}`}>
          {envelope.tailscaleEnabled ? "Tailscale Configured (local preferences)" : "Tailscale Off"}
        </span>
      }
      minimized={minimized}
      onToggleMinimize={onToggleMinimize}
    >
      <dl className="facts">
        <dt>Max Parallel Test &amp; Build Runs</dt>
        <dd className="mono">{envelope.maxParallelRuns === "auto" ? "Auto" : `${envelope.maxParallelRuns} runs`}</dd>
        <dt>Open PR / Queue Cap</dt>
        <dd className="mono">{envelope.openPrQueueCap === "unlimited" ? "Unlimited" : `${envelope.openPrQueueCap} PRs`}</dd>
        <dt>Tailscale Mesh</dt>
        <dd className="mono">{envelope.tailscaleEnabled ? "Configured" : "Off"}</dd>
        <dt>Tailnet Hosts</dt>
        <dd className="mono wrap">{envelope.tailscaleHosts || "Not configured"}</dd>
        <dt>Private Phone HTTPS Bridge</dt>
        <dd className="mono">{envelope.tailscalePhoneBridge ? "Configured" : "Off"}</dd>
      </dl>
    </CollapsibleCard>
  );
}
