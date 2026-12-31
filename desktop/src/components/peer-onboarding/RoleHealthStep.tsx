// Step 1: what this computer is for, beside four separate health facts. None of them implies another.
import { useId } from "react";
import type { OnboardingDiscovery, PeerCapacity, PeerReadinessView } from "../../generated/v1-contract";
import { statusLabel } from "../PeerConfigSyncCard";
import { ROLES } from "./onboardingText";
import type { SetupDraft } from "./setupDraft";
import { StepHeading } from "./setupParts";

const percent = (value: number | null | undefined) => (value == null ? "unknown" : `${Math.round(value)}%`);

export function capacityText(capacity: PeerCapacity | null | undefined): string {
  if (!capacity) return "Unknown";
  return `CPU ${percent(capacity.cpu_pct)}, memory ${percent(capacity.ram_pct)}, heavy jobs ${capacity.active_heavy_jobs ?? "unknown"}`;
}

function consentText({ state, incoming }: OnboardingDiscovery): string {
  if (state === "unconfigured") return "No setup saved. Current sharing settings apply";
  if (state !== "active") return "Closed until setup is finished";
  return incoming?.allow ? `Read-only work from ${(incoming.senders ?? []).join(", ") || "no computer"}` : "Off";
}

export interface HealthFactsProps {
  discovery: OnboardingDiscovery;
  readiness: PeerReadinessView | null;
  sync: string | null;
}

export function HealthFacts({ discovery, readiness, sync }: HealthFactsProps) {
  const peers = readiness?.peers;
  const online = peers?.filter((peer) => peer.status === "online").length;
  return (
    <dl className="po-facts" aria-label="Health">
      <dt>Connection</dt>
      <dd>{!peers ? "Unknown" : peers.length ? `${online} of ${peers.length} linked computers online` : "No linked computers"}</dd>
      <dt>Settings sync</dt>
      <dd>{sync === null ? "Unknown" : statusLabel(sync)}</dd>
      <dt>Incoming work</dt>
      <dd>{consentText(discovery)}</dd>
      <dt>Capacity</dt>
      <dd>{peers?.length ? peers.map((peer) => `${peer.node_id}: ${capacityText(peer.capacity)}`).join("; ") : "Unknown"}</dd>
    </dl>
  );
}

export interface RoleHealthStepProps extends HealthFactsProps {
  draft: SetupDraft;
  onChange: (draft: SetupDraft) => void;
}

export function RoleHealthStep({ draft, onChange, ...health }: RoleHealthStepProps) {
  const name = useId();
  return (
    <div className="po-stack">
      <StepHeading>Step 1 of 3: Role and health</StepHeading>
      <HealthFacts {...health} />
      <fieldset className="po-group">
        <legend>What should this computer do?</legend>
        {ROLES.map(({ id, label, detail }) => (
          <label key={id} className="po-choice">
            <input type="radio" name={name} value={id} checked={draft.role === id} onChange={() => onChange({ ...draft, role: id })} />
            <span>{label}<small>{detail}</small></span>
          </label>
        ))}
      </fieldset>
      <p className="fms-note">Choosing a role changes nothing yet. You review and approve every change in step 3.</p>
    </div>
  );
}
