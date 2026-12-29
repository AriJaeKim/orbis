// "Set up this computer": the entry, resume, review and revoke actions around the setup wizard.
// The daemon on this computer keeps the setup. This card never saves a role or a permission in the browser.
import { useCallback, useId, useRef, useState, type KeyboardEvent } from "react";
import { CollapsibleCard } from "../../CollapsibleCard";
import type { OnboardingReceipt, OnboardingState } from "../../generated/v1-contract";
import "../fleetMeshSharing.css";
import { noticeKey, noticeText, roleLabel, sends, setupIsActive, STATE_TEXT } from "./onboardingText";
import "./peerOnboarding.css";
import { peerOnboardingClient, type PeerOnboardingClient } from "./peerOnboardingClient";
import { PeerReadinessList } from "./PeerReadinessList";
import { HealthFacts } from "./RoleHealthStep";
import { desiredFrom, draftFrom, loadOptOut, revokeDraft, saveOptOut } from "./setupDraft";
import { focusOnMount } from "./setupParts";
import { SetupWizard } from "./SetupWizard";
import { usePeerOnboarding, type PeerOnboarding } from "./usePeerOnboarding";
import { VerifyHandoff } from "./VerifyHandoff";

export const PEER_SETUP_CARD_ID = "peer-onboarding";
const TITLE = "Set up this computer";

function Receipt({ receipt }: { receipt: OnboardingReceipt }) {
  if (!setupIsActive(receipt)) return null;
  return (
    <div className="banner" role="status">
      <strong tabIndex={-1} ref={focusOnMount}>
        {receipt.status === "unchanged" ? `${receipt.host} already had this setup.` : `Setup applied on ${receipt.host}.`}
      </strong>
      <div>Role: {roleLabel(receipt.role)}. {receipt.sender_verification_pending
        && "On the sending computer, check a handoff to confirm that it works."}</div>
      {receipt.drift.length > 0 && (
        <>
          <div>These no longer match the setup:</div>
          <ul className="po-list">{receipt.drift.map((notice) => <li key={noticeKey(notice)}>{noticeText(notice)}</li>)}</ul>
        </>
      )}
    </div>
  );
}

interface SetupBodyProps {
  setup: PeerOnboarding;
  client: PeerOnboardingClient;
  /** Settings also shows health, linked computers and the handoff check. */
  full: boolean;
  onOptOut?: () => void;
}

function SetupBody({ setup, client, full, onOptOut }: SetupBodyProps) {
  const { discovery, plan, receipt, error, busy, draft, setDraft } = setup;
  const [open, setOpen] = useState(false);
  const returning = useRef(false);
  const entry = useCallback((button: HTMLButtonElement | null) => {
    if (button && returning.current) {
      returning.current = false;
      button.focus();
    }
  }, []);

  const replacementWarning = setup.superseded && (
    <div className="banner warn" role="alert">
      A newer setup replaced this one, so it is not in effect. Check the current settings and review your changes again.
    </div>
  );
  if (!discovery) {
    return error
      ? (
        <div className="po-stack">
          {replacementWarning}
          <div className="banner error" role="alert">{error}.</div>
          <div className="po-actions">
            <button type="button" className="btn" onClick={() => void setup.load()}>Retry</button>
            {onOptOut && <button type="button" className="btn" onClick={onOptOut}>Don&apos;t ask again</button>}
          </div>
        </div>
      )
      : <p className="fms-note" role="status">Checking this computer…</p>;
  }
  const { host, state, role, incoming } = discovery;
  const close = () => { returning.current = true; setOpen(false); };
  // The draft is set first and the wizard opens even if the plan is refused, so Back or a new review
  // starts from "receive nothing" and not from the access being stopped.
  const revoke = async () => {
    const next = revokeDraft(role);
    setDraft(next);
    await setup.review(desiredFrom(next, discovery));
    setOpen(true);
  };
  const label = plan || state === "denied" ? "Resume setup" : state === "unconfigured" ? TITLE : "Review changes";
  return (
    <div className="po-stack">
      <p className="ob-mode-desc">Computer: <strong>{host}</strong>. {STATE_TEXT[state]} {role && `Role: ${roleLabel(role)}.`}</p>
      {receipt && !open && <Receipt receipt={receipt} />}
      {replacementWarning}
      {error && (
        <div className="banner error" role="alert">
          {error} <button type="button" className="btn" disabled={busy !== null} onClick={() => void setup.load()}>Check again</button>
        </div>
      )}
      {open ? (
        <SetupWizard setup={setup} draft={draft ?? draftFrom(discovery)} onDraft={setDraft} onClose={close}
          onApplied={() => { setDraft(null); setOpen(false); }} />
      ) : (
        <>
          {full && <HealthFacts discovery={discovery} readiness={setup.readiness} sync={setup.sync} />}
          <div className="po-actions">
            <button type="button" className="btn primary" ref={entry} disabled={busy === "plan" || busy === "apply"} onClick={() => setOpen(true)}>{label}</button>
            {state === "active" && incoming?.allow && (
              <button type="button" className="btn" disabled={busy !== null} onClick={() => void revoke()}>Stop incoming work</button>
            )}
            {onOptOut && <button type="button" className="btn" onClick={onOptOut}>Don&apos;t ask again</button>}
          </div>
          {state === "active" && incoming?.allow && (
            <p className="fms-note">Stopping refuses new work at once. Work already accepted continues, and projects stay.</p>
          )}
          {full && <PeerReadinessList readiness={setup.readiness} />}
          {full && (!role || sends(role)) && <VerifyHandoff client={client} readiness={setup.readiness} />}
        </>
      )}
    </div>
  );
}

export interface PeerSetupSettingsCardProps {
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
  client?: PeerOnboardingClient;
}

export function PeerSetupSettingsCard({ minimized, onToggleMinimize, client = peerOnboardingClient }: PeerSetupSettingsCardProps) {
  const setup = usePeerOnboarding(client, !minimized);
  return (
    <CollapsibleCard id={PEER_SETUP_CARD_ID} title={TITLE} summary={setup.discovery?.host} minimized={minimized} onToggleMinimize={onToggleMinimize}>
      <SetupBody setup={setup} client={client} full />
    </CollapsibleCard>
  );
}

/** Enter in a wizard field must not submit the first-run form around it. */
const keepEnterInside = (event: KeyboardEvent) => {
  if (event.key === "Enter" && event.target instanceof HTMLInputElement) event.preventDefault();
};

export function FirstRunSetupCard({ client = peerOnboardingClient }: { client?: PeerOnboardingClient }) {
  const titleId = useId();
  const [hidden, setHidden] = useState(loadOptOut);
  const setup = usePeerOnboarding(client, !hidden);
  const choose = (next: boolean) => { saveOptOut(next); setHidden(next); };
  // Only the first answer counts, so a setup finished in this card still shows its result.
  const [firstState, setFirstState] = useState<OnboardingState | null>(null);
  if (setup.discovery && firstState === null) setFirstState(setup.discovery.state);
  // Already set up: nothing to offer. Settings keeps the full card. An unfinished setup reports "denied".
  if (firstState === "active") return null;
  return (
    <section className="ob-section" aria-labelledby={titleId} onKeyDown={keepEnterInside} data-testid="first-run-setup-card">
      <h3 className="ob-section-title" id={titleId}>{TITLE}</h3>
      {hidden ? (
        <div className="po-actions">
          <span className="ob-mode-desc">You chose not to be asked. You can also do this later in Settings, under Devices &amp; Mesh.</span>
          <button type="button" className="btn" onClick={() => choose(false)}>Show setup</button>
        </div>
      ) : (
        <>
          <p className="ob-mode-desc">Optional. Choose whether this computer shares work with your other computers.</p>
          <SetupBody setup={setup} client={client} full={false} onOptOut={() => choose(true)} />
        </>
      )}
    </section>
  );
}
