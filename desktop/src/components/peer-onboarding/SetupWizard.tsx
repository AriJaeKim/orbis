import { useState } from "react";
import { AccessStep } from "./AccessStep";
import { receives } from "./onboardingText";
import { ReviewStep, canApply } from "./ReviewStep";
import { RoleHealthStep } from "./RoleHealthStep";
import { desiredFrom, draftProblems, type SetupDraft } from "./setupDraft";
import type { PeerOnboarding } from "./usePeerOnboarding";

export interface SetupWizardProps {
  setup: PeerOnboarding;
  draft: SetupDraft;
  /** Null starts again from the saved setup. */
  onDraft: (draft: SetupDraft | null) => void;
  /** Leaves the wizard. The draft and an unfinished plan stay in memory until the page closes. */
  onClose: () => void;
  onApplied: () => void;
}

const NONE: ReadonlySet<string> = new Set();

export function SetupWizard({ setup, draft, onDraft, onClose, onApplied }: SetupWizardProps) {
  const { discovery, plan, failure, busy } = setup;
  const [step, setStep] = useState<"role" | "access">("role");
  const [problems, setProblems] = useState<string[]>([]);
  // Consent belongs to one exact plan, so a new plan always starts with nothing ticked.
  const [given, setGiven] = useState<{ hash: string; keys: ReadonlySet<string> }>({ hash: "", keys: NONE });
  if (!discovery) return null;
  const consents = plan && given.hash === plan.plan_hash ? given.keys : NONE;

  const change = (next: SetupDraft) => { setProblems([]); onDraft(next); };
  const review = () => {
    const found = draftProblems(draft, discovery);
    setProblems(found);
    if (!found.length) {
      setGiven({ hash: "", keys: NONE });
      void setup.review(desiredFrom(draft, discovery));
    }
  };
  const consent = (key: string, on: boolean) => {
    if (!plan) return;
    const keys = new Set(consents);
    if (on) keys.add(key);
    else keys.delete(key);
    setGiven({ hash: plan.plan_hash, keys });
  };
  // An unfinished apply changed the daemon's state, so what was read before it is out of date.
  const refresh = () => { if (failure?.unfinished) void setup.load(); };
  const back = () => {
    if (plan) setup.discardPlan();
    else setStep("role");
    setGiven({ hash: "", keys: NONE });
    setProblems([]);
    refresh();
  };
  const close = () => { onClose(); refresh(); };
  // The same desired setup is planned again. If that fails, the draft still holds the same choices.
  const replan = () => { setGiven({ hash: "", keys: NONE }); if (plan) void setup.review(plan.desired); };
  const apply = async () => {
    if (!plan || !canApply(plan, consents)) return;
    const outcome = await setup.apply();
    if (outcome === "applied") onApplied();
    if (outcome !== "superseded") return;
    // Old choices must not reopen access over the newer setup. A choice to receive nothing is safe to keep.
    onDraft(receives(draft.role) ? null : {
      ...draft, senders: [], providers: [], incomingRoots: [], portable: false, schedules: false,
    });
    setGiven({ hash: "", keys: NONE });
    setStep("role");
  };

  const working = busy !== null;
  return (
    <div className="po-stack" role="group" aria-label={`Set up ${discovery.host}`}>
      {plan
        ? <ReviewStep plan={plan} consents={consents} busy={working} failure={failure} onConsent={consent} />
        : <fieldset disabled={busy === "plan"} style={{ display: "contents" }}>
          {step === "role"
          ? <RoleHealthStep discovery={discovery} readiness={setup.readiness} sync={setup.sync} draft={draft} onChange={change} />
          : <AccessStep discovery={discovery} draft={draft} busy={working} nowMs={Date.now()} onChange={change}
              onRecheck={() => void setup.load()} onRefreshModels={(provider, model) => void setup.refreshModels(provider, model)} />}
        </fieldset>}
      {problems.length > 0 && (
        <div className="banner warn" role="alert">
          <ul className="po-list">{problems.map((problem) => <li key={problem}>{problem}</li>)}</ul>
        </div>
      )}
      <div className="po-actions">
        {(plan || step === "access") && <button type="button" className="btn" disabled={busy === "apply" || busy === "plan"} onClick={back}>Back</button>}
        {!plan && step === "role" && <button type="button" className="btn primary" onClick={() => setStep("access")}>Next</button>}
        {!plan && step === "access" && (
          <button type="button" className="btn primary" disabled={working} onClick={review}>
            {busy === "plan" ? "Preparing review…" : "Review changes"}
          </button>
        )}
        {plan && (failure?.replan ? (
          <button type="button" className="btn primary" disabled={working} onClick={replan}>Review changes again</button>
        ) : (
          <button type="button" className="btn primary" disabled={working || !canApply(plan, consents)} onClick={() => void apply()}>
            {busy === "apply" ? "Applying…" : failure?.unfinished ? "Finish setup" : failure ? "Try again" : `Apply to ${plan.host}`}
          </button>
        ))}
        <button type="button" className="btn" disabled={busy === "apply"} onClick={close}>
          {failure?.unfinished ? "Close and finish later" : "Skip for now"}
        </button>
      </div>
    </div>
  );
}
