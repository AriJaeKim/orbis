import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import "./cloud-hud.css";
import {
  ROLE_APPROVAL_POLICIES,
  TAILSCALE_ONBOARDING_STEPS,
  TEAM_ROLES,
  applyInviteOutcome,
  applyRoleChangeOutcome,
  formatHonestCount,
  formatHonestQuotaPct,
  isValidHostAuthReceipt,
  loadTeamCloudState,
  saveTeamCloudState,
  setTeamCollabMode,
  syncTeamCloudPooledQuotas,
  toggleTailscaleStep,
  validateInviteDraft,
  type HostAuthReceipt,
  type HostInviteResult,
  type HostRoleChangeResult,
  type InviteDraft,
  type PooledProviderQuota,
  type PresenceStatus,
  type StorageLike,
  type TeamCloudState,
  type TeamCollabMode,
  type TeamRole,
} from "./cloudHudState";

export interface TeamCloudCollaborationPanelProps {
  /** Optional initial state override (defaults to localStorage fw_desktop_team_cloud_v1). */
  initialState?: TeamCloudState;
  /** Optional live pooled provider quotas synced on every update (honest Unknown when unverified). */
  pooledQuotas?: readonly PooledProviderQuota[];
  /** Optional authenticated host callback for sending teammate invitations. */
  onHostInviteTeammate?: (draft: InviteDraft) => Promise<HostInviteResult> | HostInviteResult;
  /** Optional authenticated host callback for applying approval-role changes. */
  onHostUpdateRole?: (
    teammateId: string,
    role: TeamRole,
  ) => Promise<HostRoleChangeResult> | HostRoleChangeResult;
  /** Optional initial host authentication receipt from an already-authenticated session. */
  initialHostAuthReceipt?: HostAuthReceipt | null;
  /** Optional storage adapter for deterministic tests. */
  storage?: StorageLike | null;
  /** Optional clipboard writer for copyable Tailscale commands. */
  copyText?: (text: string) => Promise<void> | void;
}

export interface TeamCloudCollaborationPanelViewProps {
  state: TeamCloudState;
  inviteDraft: InviteDraft;
  inviteError: string | null;
  inviteStatus: string | null;
  roleError?: string | null;
  roleStatus?: string | null;
  hasHostInviteCallback?: boolean;
  hasHostRoleCallback?: boolean;
  hostAuthReceipt?: HostAuthReceipt | null;
  copiedStepId: string | null;
  copyErrorStepId: string | null;
  onModeChange: (mode: TeamCollabMode) => void;
  onRoleChange: (teammateId: string, role: TeamRole) => void;
  onInviteDraftChange: (patch: Partial<InviteDraft>) => void;
  onInviteSubmit: (event: FormEvent<HTMLFormElement>) => void;
  onToggleTailscaleStep: (stepId: string) => void;
  onCopyCommand: (stepId: string, command: string) => void;
}

function presenceLabel(status: PresenceStatus): string {
  switch (status) {
    case "online":
      return "Online";
    case "away":
      return "Away";
    case "offline":
      return "Offline";
    case "unknown":
      return "Unknown";
  }
}

export function TeamCloudCollaborationPanelView({
  state,
  inviteDraft,
  inviteError,
  inviteStatus,
  roleError = null,
  roleStatus = null,
  hasHostInviteCallback = false,
  hasHostRoleCallback = false,
  hostAuthReceipt = null,
  copiedStepId,
  copyErrorStepId,
  onModeChange,
  onRoleChange,
  onInviteDraftChange,
  onInviteSubmit,
  onToggleTailscaleStep,
  onCopyCommand,
}: TeamCloudCollaborationPanelViewProps) {
  const baseId = useId();
  const completedCount = state.completedTailscaleSteps.length;
  const totalSteps = TAILSCALE_ONBOARDING_STEPS.length;
  const hostAuthenticated = isValidHostAuthReceipt(hostAuthReceipt);

  return (
    <section
      className="cloud-hud-panel"
      aria-labelledby={`${baseId}-heading`}
      data-component="team-cloud-collaboration-panel"
      data-mode={state.mode}
    >
      <header className="cloud-hud-header">
        <div className="cloud-hud-title-row">
          <h2 id={`${baseId}-heading`}>Team Collaboration &amp; Private Tailnet</h2>
          <p className="cloud-hud-subtitle">
            Switch between hosted Fleet Watch Cloud Team workspaces and self-managed private Tailscale Tailnet access.
          </p>
        </div>

        <div
          className="cloud-hud-seg"
          role="tablist"
          aria-label="Team collaboration mode"
        >
          <button
            type="button"
            role="tab"
            id={`${baseId}-tab-cloud`}
            aria-selected={state.mode === "cloud_team"}
            aria-controls={`${baseId}-panel-cloud`}
            className={`cloud-hud-seg-btn${state.mode === "cloud_team" ? " active" : ""}`}
            onClick={() => onModeChange("cloud_team")}
          >
            <span>Fleet Watch Cloud Team</span>
            <span className="cloud-hud-tag">{state.roster.length} seats</span>
          </button>
          <button
            type="button"
            role="tab"
            id={`${baseId}-tab-tailscale`}
            aria-selected={state.mode === "tailscale_team"}
            aria-controls={`${baseId}-panel-tailscale`}
            className={`cloud-hud-seg-btn${state.mode === "tailscale_team" ? " active" : ""}`}
            onClick={() => onModeChange("tailscale_team")}
          >
            <span>Guided Tailscale Team</span>
            <span className="cloud-hud-tag">
              {completedCount}/{totalSteps} operator steps
            </span>
          </button>
        </div>
      </header>

      {state.mode === "cloud_team" ? (
        <div
          id={`${baseId}-panel-cloud`}
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-cloud`}
          className="cloud-hud-stack"
        >
          {/* Shared workspace roster & live presence */}
          <article className="cloud-hud-card" aria-labelledby={`${baseId}-roster-h`}>
            <div className="cloud-hud-card-head">
              <h3 id={`${baseId}-roster-h`}>{state.workspaceName} Roster</h3>
              <div className="cloud-hud-policy-tags">
                <span
                  className={`cloud-hud-tag ${hasHostRoleCallback ? "allowed" : "restricted"}`}
                  data-testid="team-roster-mode-badge"
                >
                  {hasHostRoleCallback ? "Host Callback Connected" : "Demo / Draft Preview"}
                </span>
                {hasHostRoleCallback ? (
                  <span
                    className={`cloud-hud-tag ${hostAuthenticated ? "allowed" : "restricted"}`}
                    data-testid="team-roster-auth-badge"
                  >
                    {hostAuthenticated ? "Host Authenticated" : "Auth Unverified"}
                  </span>
                ) : null}
                <span className="cloud-hud-tag">{state.roster.length} teammates</span>
              </div>
            </div>

            {!hasHostRoleCallback ? (
              <p className="cloud-hud-subtitle" data-testid="team-roster-preview-note">
                Demo / Draft Preview: approval-role changes stay local until an authenticated host callback confirms them.
              </p>
            ) : !hostAuthenticated ? (
              <p className="cloud-hud-subtitle" data-testid="team-roster-auth-note">
                Host callback connected — approval-role changes require an authenticated host receipt before taking effect.
              </p>
            ) : null}

            {roleError ? (
              <p className="cloud-hud-error-msg" role="alert" data-testid="team-role-error">
                {roleError}
              </p>
            ) : null}
            {roleStatus ? (
              <p className="cloud-hud-status-msg" role="status" aria-live="polite" data-testid="team-role-status">
                {roleStatus}
              </p>
            ) : null}

            <ul className="cloud-hud-roster">
              {state.roster.map((member) => {
                const selectId = `${baseId}-role-${member.id}`;
                return (
                  <li
                    key={member.id}
                    className="cloud-hud-roster-row"
                    data-teammate-id={member.id}
                  >
                    <div className="cloud-hud-member-meta">
                      <div className="cloud-hud-member-name-row">
                        <span className="cloud-hud-member-name">{member.name}</span>
                        <span
                          className={`cloud-hud-presence presence-${member.presence}`}
                          data-presence={member.presence}
                        >
                          {presenceLabel(member.presence)}
                        </span>
                        {member.syncStatus !== "host_effective" ? (
                          <span className="cloud-hud-tag restricted" data-testid={`member-draft-${member.id}`}>
                            Demo / Draft Preview
                          </span>
                        ) : null}
                      </div>
                      <span className="cloud-hud-member-handle">
                        {member.handle} · {member.lastSeenLabel}
                      </span>
                    </div>

                    <div className="cloud-hud-role-control">
                      <label htmlFor={selectId}>Approval role</label>
                      <select
                        id={selectId}
                        value={member.role}
                        aria-label={`Role for ${member.name}`}
                        onChange={(e) => onRoleChange(member.id, e.target.value as TeamRole)}
                      >
                        {TEAM_ROLES.map((role) => (
                          <option key={role} value={role}>
                            {role}
                          </option>
                        ))}
                      </select>
                    </div>
                  </li>
                );
              })}
            </ul>
          </article>

          {/* Role-based human-in-the-loop approval policies */}
          <article className="cloud-hud-card" aria-labelledby={`${baseId}-policy-h`}>
            <div className="cloud-hud-card-head">
              <h3 id={`${baseId}-policy-h`}>Role-Based Approval Policies</h3>
              <span className="cloud-hud-tag restricted">Human-in-the-loop sign-off</span>
            </div>

            <div className="cloud-hud-policy-list">
              {TEAM_ROLES.map((role) => {
                const policy = ROLE_APPROVAL_POLICIES[role];
                return (
                  <div key={role} className="cloud-hud-policy-item" data-policy-role={role}>
                    <div className="cloud-hud-policy-head">
                      <strong>{policy.role}</strong>
                      <div className="cloud-hud-policy-tags">
                        <span className={`cloud-hud-tag ${policy.canApproveProdDeploy ? "allowed" : "restricted"}`}>
                          {policy.canApproveProdDeploy ? "Prod deploy sign-off" : "No prod deploy"}
                        </span>
                        <span className={`cloud-hud-tag ${policy.canApproveSecrets ? "allowed" : "restricted"}`}>
                          {policy.canApproveSecrets ? "Secrets sign-off" : "No secrets access"}
                        </span>
                      </div>
                    </div>
                    <span className="cloud-hud-subtitle">{policy.summary}</span>
                  </div>
                );
              })}
            </div>
          </article>

          {/* Pooled provider quota view (honest Unknown — never 0%) */}
          <article className="cloud-hud-card" aria-labelledby={`${baseId}-quota-h`}>
            <div className="cloud-hud-card-head">
              <h3 id={`${baseId}-quota-h`}>Pooled Provider Quotas</h3>
              <span className="cloud-hud-tag">Unverified reads show Unknown</span>
            </div>

            <div className="cloud-hud-quota-list">
              {state.pooledQuotas.map((quota) => {
                const label = formatHonestQuotaPct(quota.usedPct, quota.verified);
                const isKnown = label !== "Unknown";
                const seats = formatHonestCount(quota.seatCount, " seats");
                return (
                  <div key={quota.id} className="cloud-hud-quota-row" data-provider-quota={quota.id}>
                    <div className="cloud-hud-quota-head">
                      <strong>{quota.provider}</strong>
                      <span className={`cloud-hud-quota-value${isKnown ? "" : " unknown"}`}>
                        {label}
                      </span>
                    </div>
                    <div
                      className={`cloud-hud-quota-bar${isKnown ? "" : " unknown"}`}
                      aria-hidden="true"
                    >
                      {isKnown && quota.usedPct !== null ? (
                        <div style={{ width: `${Math.max(0, Math.min(100, Math.round(quota.usedPct)))}%` }} />
                      ) : null}
                    </div>
                    <span className="cloud-hud-subtitle">
                      Pool: {seats} · {quota.resetLabel ?? "Reset window Unknown"}
                    </span>
                  </div>
                );
              })}
            </div>
          </article>

          {/* Invite teammate flow */}
          <article className="cloud-hud-card" aria-labelledby={`${baseId}-invite-h`}>
            <div className="cloud-hud-card-head">
              <h3 id={`${baseId}-invite-h`}>Invite Teammate</h3>
              <div className="cloud-hud-policy-tags">
                <span
                  className={`cloud-hud-tag ${hasHostInviteCallback ? "allowed" : "restricted"}`}
                  data-testid="team-invite-mode-badge"
                >
                  {hasHostInviteCallback ? "Host Callback Connected" : "Demo / Draft Preview"}
                </span>
                {hasHostInviteCallback ? (
                  <span
                    className={`cloud-hud-tag ${hostAuthenticated ? "allowed" : "restricted"}`}
                    data-testid="team-invite-auth-badge"
                  >
                    {hostAuthenticated ? "Host Authenticated" : "Auth Unverified"}
                  </span>
                ) : null}
              </div>
            </div>

            {!hasHostInviteCallback ? (
              <p className="cloud-hud-subtitle" data-testid="team-invite-preview-note">
                Demo / Draft Preview: no authenticated host callback connected; entries are draft previews only and no invitation is sent.
              </p>
            ) : !hostAuthenticated ? (
              <p className="cloud-hud-subtitle" data-testid="team-invite-auth-note">
                Host callback connected — invitations require an authenticated host receipt before they are sent.
              </p>
            ) : null}

            <form className="cloud-hud-form" onSubmit={onInviteSubmit} noValidate>
              <div className="cloud-hud-field">
                <label htmlFor={`${baseId}-invite-name`}>Name</label>
                <input
                  id={`${baseId}-invite-name`}
                  type="text"
                  value={inviteDraft.name}
                  placeholder="Alex Rivera"
                  onChange={(e) => onInviteDraftChange({ name: e.target.value })}
                />
              </div>

              <div className="cloud-hud-field">
                <label htmlFor={`${baseId}-invite-handle`}>Email or Tailscale handle</label>
                <input
                  id={`${baseId}-invite-handle`}
                  type="text"
                  value={inviteDraft.handle}
                  placeholder="alex@fleet-watch.team"
                  onChange={(e) => onInviteDraftChange({ handle: e.target.value })}
                />
              </div>

              <div className="cloud-hud-field">
                <label htmlFor={`${baseId}-invite-role`}>Initial approval role</label>
                <select
                  id={`${baseId}-invite-role`}
                  value={inviteDraft.role}
                  onChange={(e) => onInviteDraftChange({ role: e.target.value as TeamRole })}
                >
                  {TEAM_ROLES.map((role) => (
                    <option key={role} value={role}>
                      {role}
                    </option>
                  ))}
                </select>
              </div>

              {inviteError ? (
                <p className="cloud-hud-error-msg" role="alert">
                  {inviteError}
                </p>
              ) : null}
              {inviteStatus ? (
                <p className="cloud-hud-status-msg" role="status" aria-live="polite">
                  {inviteStatus}
                </p>
              ) : null}

              <div>
                <button type="submit" className="cloud-hud-btn primary">
                  {hasHostInviteCallback ? "Send Team Invite" : "Add Draft Invite (Demo / Draft Preview)"}
                </button>
              </div>
            </form>
          </article>
        </div>
      ) : (
        <div
          id={`${baseId}-panel-tailscale`}
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-tailscale`}
          className="cloud-hud-stack"
        >
          <article className="cloud-hud-card" aria-labelledby={`${baseId}-ts-h`}>
            <div className="cloud-hud-card-head">
              <h3 id={`${baseId}-ts-h`}>Guided Tailscale Team Path</h3>
              <div className="cloud-hud-policy-tags">
                <span className="cloud-hud-tag" data-testid="tailscale-guidance-badge">
                  Operator guidance
                </span>
                <span className="cloud-hud-tag allowed">
                  {completedCount} of {totalSteps} steps complete
                </span>
              </div>
            </div>
            <p className="cloud-hud-subtitle" data-testid="tailscale-guidance-note">
              Operator guidance only: manual self-reported checklist for collaborating privately over your team Tailnet with MagicDNS HTTPS and zero public internet exposure (does not probe or mutate live Tailscale daemon state).
            </p>

            <ol className="cloud-hud-steps">
              {TAILSCALE_ONBOARDING_STEPS.map((step) => {
                const checked = state.completedTailscaleSteps.includes(step.id);
                const checkId = `${baseId}-ts-${step.id}`;
                return (
                  <li
                    key={step.id}
                    className={`cloud-hud-step${checked ? " completed" : ""}`}
                    data-tailscale-step={step.id}
                    data-completed={checked ? "true" : "false"}
                  >
                    <label className="cloud-hud-step-check" htmlFor={checkId}>
                      <input
                        id={checkId}
                        type="checkbox"
                        checked={checked}
                        onChange={() => onToggleTailscaleStep(step.id)}
                      />
                      <span>
                        <strong>
                          {step.stepNumber}. {step.title}
                        </strong>
                        <br />
                        <span className="cloud-hud-subtitle">{step.detail}</span>
                      </span>
                    </label>

                    <div className="cloud-hud-cmd-row">
                      <code className="cloud-hud-cmd">{step.command}</code>
                      <button
                        type="button"
                        className="cloud-hud-btn"
                        aria-label={`Copy command for step ${step.stepNumber}`}
                        onClick={() => onCopyCommand(step.id, step.command)}
                      >
                        {copiedStepId === step.id ? "Copied" : "Copy"}
                      </button>
                    </div>
                    {copyErrorStepId === step.id ? (
                      <p className="cloud-hud-error-msg" role="alert">
                        Clipboard unavailable — copy the command manually.
                      </p>
                    ) : null}
                  </li>
                );
              })}
            </ol>
          </article>
        </div>
      )}
    </section>
  );
}

export function TeamCloudCollaborationPanel({
  initialState,
  pooledQuotas,
  onHostInviteTeammate,
  onHostUpdateRole,
  initialHostAuthReceipt = null,
  storage,
  copyText,
}: TeamCloudCollaborationPanelProps = {}) {
  const [state, setState] = useState<TeamCloudState>(
    () => initialState ?? loadTeamCloudState(storage),
  );
  const [hostAuthReceipt, setHostAuthReceipt] = useState<HostAuthReceipt | null>(() =>
    isValidHostAuthReceipt(initialHostAuthReceipt) ? initialHostAuthReceipt : null,
  );
  const stateRef = useRef(state);
  stateRef.current = state;

  const effectiveState = syncTeamCloudPooledQuotas(state, pooledQuotas);
  const hasHostInviteCallback = Boolean(onHostInviteTeammate);
  const hasHostRoleCallback = Boolean(onHostUpdateRole);

  const [inviteDraft, setInviteDraft] = useState<InviteDraft>({
    name: "",
    handle: "",
    role: "Reviewer",
  });
  const [inviteError, setInviteError] = useState<string | null>(null);
  const [inviteStatus, setInviteStatus] = useState<string | null>(null);
  const [roleError, setRoleError] = useState<string | null>(null);
  const [roleStatus, setRoleStatus] = useState<string | null>(null);
  const [copiedStepId, setCopiedStepId] = useState<string | null>(null);
  const [copyErrorStepId, setCopyErrorStepId] = useState<string | null>(null);

  // eslint-disable-next-line no-restricted-syntax -- write committed state to browser storage, including on mount.
  useEffect(() => {
    saveTeamCloudState(state, storage);
  }, [state, storage]);

  function handleModeChange(mode: TeamCollabMode) {
    setState((prev) => setTeamCollabMode(prev, mode));
  }

  function handleRoleChange(teammateId: string, role: TeamRole) {
    setRoleError(null);
    if (!onHostUpdateRole) {
      const outcome = applyRoleChangeOutcome(stateRef.current, teammateId, role);
      setState(outcome.state);
      setRoleError(outcome.error);
      setRoleStatus(outcome.status);
      return;
    }

    setRoleStatus("Submitting role change to authenticated host…");
    Promise.resolve(onHostUpdateRole(teammateId, role))
      .then((hostResult) => {
        const outcome = applyRoleChangeOutcome(stateRef.current, teammateId, role, hostResult);
        if (outcome.effective) {
          setState(outcome.state);
          if (isValidHostAuthReceipt(hostResult?.receipt)) {
            setHostAuthReceipt(hostResult.receipt);
          }
        } else if (!isValidHostAuthReceipt(hostResult?.receipt)) {
          setHostAuthReceipt(null);
        }
        setRoleError(outcome.error);
        setRoleStatus(outcome.status);
      })
      .catch(() => {
        setRoleStatus(null);
        setRoleError("Authenticated host request failed; approval role change was not applied.");
      });
  }

  function handleInviteDraftChange(patch: Partial<InviteDraft>) {
    setInviteDraft((prev) => ({ ...prev, ...patch }));
    if (inviteError) setInviteError(null);
  }

  function handleInviteSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const draftSnapshot: InviteDraft = { ...inviteDraft };
    const validation = validateInviteDraft(draftSnapshot, stateRef.current.roster);
    if (!validation.ok) {
      setInviteError(validation.error);
      setInviteStatus(null);
      return;
    }

    if (!onHostInviteTeammate) {
      const outcome = applyInviteOutcome(stateRef.current, draftSnapshot);
      setState(outcome.state);
      setInviteError(outcome.error);
      setInviteStatus(outcome.status);
      if (!outcome.error) {
        setInviteDraft({ name: "", handle: "", role: "Reviewer" });
      }
      return;
    }

    setInviteError(null);
    setInviteStatus("Submitting invitation to authenticated host…");
    Promise.resolve(onHostInviteTeammate(draftSnapshot))
      .then((hostResult) => {
        const outcome = applyInviteOutcome(stateRef.current, draftSnapshot, hostResult);
        if (outcome.effective) {
          setState(outcome.state);
          setInviteDraft({ name: "", handle: "", role: "Reviewer" });
          if (isValidHostAuthReceipt(hostResult?.receipt)) {
            setHostAuthReceipt(hostResult.receipt);
          }
        } else if (!isValidHostAuthReceipt(hostResult?.receipt)) {
          setHostAuthReceipt(null);
        }
        setInviteError(outcome.error);
        setInviteStatus(outcome.status);
      })
      .catch(() => {
        setInviteStatus(null);
        setInviteError("Authenticated host request failed; invitation was not sent.");
      });
  }

  function handleToggleTailscaleStep(stepId: string) {
    setState((prev) => toggleTailscaleStep(prev, stepId));
  }

  async function handleCopyCommand(stepId: string, command: string) {
    setCopyErrorStepId(null);
    try {
      if (copyText) {
        await copyText(command);
      } else if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(command);
      } else {
        throw new Error("clipboard_unavailable");
      }
      setCopiedStepId(stepId);
    } catch {
      setCopiedStepId(null);
      setCopyErrorStepId(stepId);
    }
  }

  return (
    <TeamCloudCollaborationPanelView
      state={effectiveState}
      inviteDraft={inviteDraft}
      inviteError={inviteError}
      inviteStatus={inviteStatus}
      roleError={roleError}
      roleStatus={roleStatus}
      hasHostInviteCallback={hasHostInviteCallback}
      hasHostRoleCallback={hasHostRoleCallback}
      hostAuthReceipt={hostAuthReceipt}
      copiedStepId={copiedStepId}
      copyErrorStepId={copyErrorStepId}
      onModeChange={handleModeChange}
      onRoleChange={handleRoleChange}
      onInviteDraftChange={handleInviteDraftChange}
      onInviteSubmit={handleInviteSubmit}
      onToggleTailscaleStep={handleToggleTailscaleStep}
      onCopyCommand={handleCopyCommand}
    />
  );
}
