import {
  buildFleetTelemetryModel,
  formatCount,
  formatMax,
  formatPct,
  type FleetTelemetryInput,
  type HostSummary,
  type RamLevel,
  type RefillState,
} from "./fleetTelemetryBarModel";
import "./fleetTelemetryBar.css";

export interface FleetTelemetryBarProps {
  telemetry?: FleetTelemetryInput | null;
}

const RAM_LABEL: Record<RamLevel, string> = {
  ok: "RAM",
  warn: "RAM warning",
  halt: "RAM halt",
  unknown: "RAM unknown",
};

const REFILL_LABEL: Record<RefillState, string> = {
  ok: "At or above floor",
  "below-floor": "Below floor: refilling",
  unknown: "Floor unknown",
};

function hostLinkText(host: HostSummary): string {
  if (host.kind === "local") return "local";
  if (host.linked === true) return "linked";
  if (host.linked === false) return "unlinked";
  return "link unknown";
}

export function FleetTelemetryBar({ telemetry }: FleetTelemetryBarProps) {
  const model = buildFleetTelemetryModel(telemetry);
  const { agents, streams, ram, burn } = model;
  const agentsText = formatCount(agents.count, agents.partial);

  return (
    <section className="ftb" role="status" aria-label="Active agents and fleet telemetry" data-testid="fleet-telemetry-bar">
      <div className="ftb-group ftb-agents" data-state={agents.count === null ? "unknown" : "known"}>
        <span className="ftb-label">Active agents</span>
        <span className="ftb-value" data-testid="ftb-agent-count">
          {agentsText}
        </span>
        <ul className="ftb-hosts" aria-label="Hosts">
          {model.hosts.length === 0 ? (
            <li className="ftb-host" data-state="unknown">
              No hosts reported
            </li>
          ) : (
            model.hosts.map((host) => (
              <li className="ftb-host" key={host.key} data-kind={host.kind} data-testid="ftb-host">
                <span className="ftb-host-name">{host.label}</span>
                <span className="ftb-host-link">{hostLinkText(host)}</span>
                <span className="ftb-host-count">{formatCount(host.activeAgents, host.unknownAgents > 0)}</span>
              </li>
            ))
          )}
        </ul>
      </div>

      <div className="ftb-group ftb-streams" data-refill={streams.refill}>
        <span className="ftb-label">Active streams</span>
        <span className="ftb-value" data-testid="ftb-streams">
          {formatCount(streams.active)}
        </span>
        <span className="ftb-sub">
          <span data-testid="ftb-min">Min {formatCount(streams.min)}</span>
          <span aria-hidden="true"> / </span>
          <span data-testid="ftb-max">Max {formatMax(streams.max)}</span>
        </span>
        <span className="ftb-refill" data-testid="ftb-refill" data-refill={streams.refill}>
          {REFILL_LABEL[streams.refill]}
        </span>
      </div>

      <div className="ftb-group ftb-ram" data-level={ram.level}>
        <span className="ftb-label">{RAM_LABEL[ram.level]}</span>
        <span className="ftb-badge" data-testid="ftb-ram" data-level={ram.level}>
          {formatPct(ram.pct)}
          {ram.partial && ram.pct !== null ? "+" : ""}
        </span>
      </div>

      <div className="ftb-group ftb-burn" data-burn={burn}>
        <span className="ftb-label">Burn Mode</span>
        <span className="ftb-pill" data-testid="ftb-burn" data-burn={burn}>
          {burn === "on" ? "On" : burn === "off" ? "Off" : formatCount(null)}
        </span>
      </div>
    </section>
  );
}
