// Step 2: providers, folders and, for roles that receive work, exactly who may use what.
import { receives } from "./onboardingText";
import { ProviderChoices, type ChoiceProps, type ProviderChoicesProps } from "./ProviderChoices";
import { toggleItem, type ListField } from "./setupDraft";
import { Check, Reasons, StepHeading } from "./setupParts";

function FolderChoices({ discovery, draft, onChange }: ChoiceProps) {
  const projects = new Map(discovery.projects.map((project) => [project.id, project]));
  return (
    <fieldset className="po-group">
      <legend>Approved folders and projects</legend>
      {!discovery.roots.length && <p className="fms-note">No approved folders. Add a project folder in Projects, then check again.</p>}
      {discovery.roots.map((root) => {
        const project = root.project_id ? projects.get(root.project_id) : undefined;
        const facts = [
          root.repo ?? "No GitHub repository",
          project ? `Project ${project.name}${project.shared ? ", shared" : ""}` : "No project yet",
          ...(root.linked_worktree ? ["Linked worktree"] : []),
        ].join(". ");
        const chosen = draft.roots.includes(root.name);
        return (
          <Check key={root.name} label={root.name} checked={chosen} disabled={!root.repo && !chosen}
            onChange={(on) => onChange(toggleItem(draft, "roots", root.name, on))}
            detail={<>{facts}. <Reasons codes={root.reasons} /></>} />
        );
      })}
    </fieldset>
  );
}

function IncomingChoices({ discovery, draft, onChange }: ChoiceProps) {
  const set = (field: ListField, value: string) => (on: boolean) => onChange(toggleItem(draft, field, value, on));
  const remote = discovery.providers.filter((entry) => entry.provider in draft.runners);
  return (
    <section className="po-stack" aria-label="Incoming read-only work">
      <h5 className="ob-section-title">Incoming read-only work</h5>
      <p className="fms-note">These choices only prepare the review. You give permission separately in step 3.</p>
      <fieldset className="po-group">
        <legend>Computers that may send work</legend>
        {!discovery.identities.length && <p className="fms-note">No linked computers. Link one under Devices &amp; Mesh first.</p>}
        {discovery.identities.map((peer) => (
          <Check key={peer.node_id} label={peer.node_id} checked={draft.senders.includes(peer.node_id)}
            onChange={set("senders", peer.node_id)}
            detail={peer.reasons.length ? <Reasons codes={peer.reasons} /> : "Linked, key pinned, service sharing on"} />
        ))}
      </fieldset>
      <fieldset className="po-group">
        <legend>Providers they may use</legend>
        {!remote.length && <p className="fms-note">Choose a provider above first.</p>}
        {remote.map((entry) => (
          <Check key={entry.provider} label={entry.provider} checked={draft.providers.includes(entry.provider)}
            onChange={set("providers", entry.provider)}
            detail={entry.remote_eligible ? undefined : <>Not ready for work from others. <Reasons codes={entry.reasons} /></>} />
        ))}
      </fieldset>
      <fieldset className="po-group">
        <legend>What they may work on</legend>
        {draft.roots.map((root) => (
          <Check key={root} label={`Read ${root}`} checked={draft.incomingRoots.includes(root)} onChange={set("incomingRoots", root)} />
        ))}
        <Check label="Work without a project" checked={draft.portable} onChange={(portable) => onChange({ ...draft, portable })} />
        <Check label="Scheduled work and failover" checked={draft.schedules} onChange={(schedules) => onChange({ ...draft, schedules })} />
      </fieldset>
    </section>
  );
}

export function AccessStep(props: ProviderChoicesProps) {
  const { discovery, draft } = props;
  return (
    <div className="po-stack">
      <StepHeading>Step 2 of 3: Providers, models and folders</StepHeading>
      {discovery.state !== "unconfigured" && (
        <p className="banner warn">
          Saved models and folders are not listed here. Choose everything you want to keep. The review shows what would be removed.
        </p>
      )}
      <Reasons codes={discovery.reasons} />
      <ProviderChoices {...props} />
      <FolderChoices {...props} />
      {receives(draft.role) && <IncomingChoices {...props} />}
    </div>
  );
}
