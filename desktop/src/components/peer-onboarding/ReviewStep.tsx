// Step 3: the daemon's exact plan. Apply stays off until every consent is ticked by hand.
import type { OnboardingPlan } from "../../generated/v1-contract";
import { noticeKey, noticeText, roleLabel, sectionText, type ApplyFailure } from "./onboardingText";
import { requiredConsents } from "./setupDraft";
import { Check, StepHeading } from "./setupParts";

const VERBS = { set: "Set", add: "Add", remove: "Remove" } as const;
const PROJECT_VERBS = { create: "Create project", reuse: "Use project", tag: "Tag project" } as const;

export interface ReviewStepProps {
  plan: OnboardingPlan;
  consents: ReadonlySet<string>;
  busy: boolean;
  failure: ApplyFailure | null;
  onConsent: (key: string, on: boolean) => void;
}

/** Same rule for the button and the request, so neither can drift from what is on screen. */
export function canApply(plan: OnboardingPlan, consents: ReadonlySet<string>): boolean {
  return !plan.blockers.length && requiredConsents(plan).every((notice) => consents.has(noticeKey(notice)));
}

export function ReviewStep({ plan, consents, busy, failure, onConsent }: ReviewStepProps) {
  const removals = plan.changes.filter((change) => change.action === "remove");
  const others = plan.changes.filter((change) => change.action !== "remove");
  const required = requiredConsents(plan);
  // The daemon's audience also names computers that lose access, so it never says who may send work.
  const { incoming } = plan.desired;
  const trusted = incoming?.allow ? (incoming.senders ?? []) : [];
  return (
    <div className="po-stack">
      <StepHeading>Step 3 of 3: Review changes on {plan.host}</StepHeading>
      <p className="fms-note">
        Role: {roleLabel(plan.desired.role)}. {trusted.length
          ? `Computers that can send work after you apply: ${trusted.join(", ")}.`
          : "No computer can send work here after you apply."}
      </p>
      {plan.audience.length > 0 && <p className="fms-note">Computers affected by this change: {plan.audience.join(", ")}.</p>}
      {plan.unchanged && <p className="banner">This matches the saved setup. Applying it changes nothing.</p>}
      {plan.blockers.length > 0 && (
        <div className="banner error" role="alert">
          <strong>Fix these before you apply:</strong>
          <ul className="po-list">{plan.blockers.map((notice) => <li key={noticeKey(notice)}>{noticeText(notice)}</li>)}</ul>
        </div>
      )}
      {removals.length > 0 && (
        <section aria-label="Removals">
          <h5 className="ob-section-title po-remove">Will be removed</h5>
          <ul className="po-list">
            {removals.map(({ section, value }) => <li key={`${section}:${value}`}>{sectionText(section)}: {value}</li>)}
          </ul>
        </section>
      )}
      {(others.length > 0 || plan.projects.length > 0) && (
        <section aria-label="Changes">
          <h5 className="ob-section-title">Will be set or added</h5>
          <ul className="po-list">
            {others.map(({ action, section, value }) => (
              <li key={`${action}:${section}:${value}`}>{VERBS[action]} {sectionText(section).toLowerCase()}: {value}</li>
            ))}
            {plan.projects.map((project) => (
              <li key={project.root}>{PROJECT_VERBS[project.action]} {project.id} for {project.root} ({project.repo})</li>
            ))}
          </ul>
        </section>
      )}
      {required.length > 0 && (
        <fieldset className="po-group">
          <legend>Your permission</legend>
          <p className="fms-note">Nothing is ticked for you. Each item needs its own answer.</p>
          {required.map((notice) => {
            const key = noticeKey(notice);
            return (
              <Check key={key} label={noticeText(notice)} checked={consents.has(key)} disabled={busy}
                onChange={(on) => onConsent(key, on)} />
            );
          })}
        </fieldset>
      )}
      {failure && (
        <div className="banner error" role="alert">
          {failure.message}
          {failure.blockers.length > 0 && <ul className="po-list">{failure.blockers.map((text) => <li key={text}>{text}</li>)}</ul>}
        </div>
      )}
    </div>
  );
}
