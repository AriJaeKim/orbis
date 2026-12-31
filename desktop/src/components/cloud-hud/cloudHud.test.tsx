import { readCss } from "../../__tests__/readCss";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import {
  onboardingSteps,
  ROLE_APPROVAL_POLICIES,
  TAILSCALE_ONBOARDING_STEPS,
  TEAM_CLOUD_STORAGE_KEY,
  XREAL_HUD_STORAGE_KEY,
  XREAL_SAFE_INSET_DEFAULT,
  XREAL_SAFE_INSET_MAX,
  XREAL_SAFE_INSET_MIN,
  applyInviteOutcome,
  applyRoleChangeOutcome,
  defaultTeamCloudState,
  defaultXrealHudState,
  defaultXrealHudTelemetry,
  formatHonestQuotaPct,
  inviteTeammate,
  isValidHostAuthReceipt,
  loadTeamCloudState,
  loadXrealHudState,
  saveTeamCloudState,
  saveXrealHudState,
  setTeamCollabMode,
  setXrealAspectPreset,
  setXrealCenterSafeInset,
  setXrealTransparentLens,
  syncTeamCloudPooledQuotas,
  toggleTailscaleStep,
  updateTeammateRole,
  type HostAuthReceipt,
  type PooledProviderQuota,
  type StorageLike,
  type TeamCloudState,
  type XrealHudState,
  type XrealHudTelemetry,
} from "./cloudHudState";
import {
  TeamCloudCollaborationPanel,
  TeamCloudCollaborationPanelView,
} from "./TeamCloudCollaborationPanel";
import {
  XrealGlassesHudPanel,
  XrealGlassesHudPanelView,
} from "./XrealGlassesHudPanel";

const VALID_AUTH_RECEIPT: HostAuthReceipt = {
  authenticated: true,
  actorId: "owner-example",
  confirmedAtIso: "2026-12-06T23:00:00Z",
  requestId: "req-auth-1",
};

class MemoryStorage implements StorageLike {
  private map = new Map<string, string>();

  getItem(key: string): string | null {
    return this.map.has(key) ? (this.map.get(key) ?? null) : null;
  }

  setItem(key: string, value: string): void {
    this.map.set(key, value);
  }
}

function renderTeamView(state: TeamCloudState, overrides: Partial<Parameters<typeof TeamCloudCollaborationPanelView>[0]> = {}) {
  return renderToStaticMarkup(
    <TeamCloudCollaborationPanelView
      state={state}
      inviteDraft={{ name: "", handle: "", role: "Reviewer" }}
      inviteError={null}
      inviteStatus={null}
      copiedStepId={null}
      copyErrorStepId={null}
      onModeChange={() => undefined}
      onRoleChange={() => undefined}
      onInviteDraftChange={() => undefined}
      onInviteSubmit={() => undefined}
      onToggleTailscaleStep={() => undefined}
      onCopyCommand={() => undefined}
      {...overrides}
    />,
  );
}

function renderXrealView(state: XrealHudState, telemetry: XrealHudTelemetry = defaultXrealHudTelemetry()) {
  return renderToStaticMarkup(
    <XrealGlassesHudPanelView
      state={state}
      telemetry={telemetry}
      onToggleTransparentLens={() => undefined}
      onAspectPresetChange={() => undefined}
      onSafeInsetChange={() => undefined}
    />,
  );
}

describe("TeamCloudCollaborationPanel — Cloud Team <-> Guided Tailscale Team", () => {
  it("switches between Fleet Watch Cloud Team and Guided Tailscale Team, labels Tailscale checklist as operator guidance, and persists mode", () => {
    const storage = new MemoryStorage();
    const initial = defaultTeamCloudState();
    expect(initial.mode).toBe("cloud_team");

    const cloudHtml = renderTeamView(initial);
    expect(cloudHtml).toContain('data-mode="cloud_team"');
    expect(cloudHtml).toContain("Fleet Watch Cloud Team");
    expect(cloudHtml).toContain("Guided Tailscale Team");
    expect(cloudHtml).toContain("Role-Based Approval Policies");
    expect(cloudHtml).toContain("Pooled Provider Quotas");
    expect(cloudHtml).toContain("Demo / Draft Preview");
    expect(cloudHtml).not.toContain("tailscale serve --https=8444");

    const switched = setTeamCollabMode(initial, "tailscale_team");
    saveTeamCloudState(switched, storage);
    const reloaded = loadTeamCloudState(storage);
    expect(reloaded.mode).toBe("tailscale_team");
    expect(storage.getItem(TEAM_CLOUD_STORAGE_KEY)).toContain('"mode":"tailscale_team"');

    const tailscaleHtml = renderTeamView(reloaded);
    expect(tailscaleHtml).toContain('data-mode="tailscale_team"');
    expect(tailscaleHtml).toContain("Guided Tailscale Team Path");
    expect(tailscaleHtml).toContain("Operator guidance");
    expect(tailscaleHtml).toContain("manual self-reported checklist");
    expect(tailscaleHtml).toContain("tailscale set --advertise-tags=tag:fleet-watch");
    expect(tailscaleHtml).toContain("tailscale serve --https=8444 http://127.0.0.1:39180");
    expect(tailscaleHtml).toContain("tailscale funnel status");
  });

  it("gates invites and approval-role changes behind an authenticated host callback and labels unwired edits as Demo / Draft Preview", () => {
    const initial = defaultTeamCloudState();

    // Without host callback: invite is Demo / Draft Preview only, never reported as "Invited"
    const draftInvite = applyInviteOutcome(
      initial,
      { name: "Alex Rivera", handle: "alex@fleet-watch.team", role: "Viewer" },
      undefined,
      () => "tm-alex-draft",
    );
    expect(draftInvite.effective).toBe(false);
    expect(draftInvite.mode).toBe("demo_draft_preview");
    expect(draftInvite.status).toContain("Demo / Draft Preview");
    expect(draftInvite.status).not.toContain("Invited Alex");
    expect(draftInvite.state.roster.find((m) => m.id === "tm-alex-draft")?.syncStatus).toBe(
      "demo_draft_preview",
    );

    // Without host callback: role edit is Demo / Draft Preview only, never reported as applied
    const draftRole = applyRoleChangeOutcome(initial, "tm-ops", "Reviewer");
    expect(draftRole.effective).toBe(false);
    expect(draftRole.mode).toBe("demo_draft_preview");
    expect(draftRole.status).toContain("Demo / Draft Preview");
    expect(draftRole.status).toContain("not applied");

    // Unauthenticated or missing host receipt: rejected, roster unchanged
    expect(isValidHostAuthReceipt({ ...VALID_AUTH_RECEIPT, authenticated: false })).toBe(false);
    expect(isValidHostAuthReceipt({ ...VALID_AUTH_RECEIPT, actorId: "   " })).toBe(false);
    const rejectedInvite = applyInviteOutcome(
      initial,
      { name: "Alex Rivera", handle: "alex@fleet-watch.team", role: "Viewer" },
      { ok: true, receipt: { ...VALID_AUTH_RECEIPT, authenticated: false } },
    );
    expect(rejectedInvite.effective).toBe(false);
    expect(rejectedInvite.error).toContain("Authenticated host confirmation");
    expect(rejectedInvite.state.roster).toHaveLength(initial.roster.length);

    const rejectedRole = applyRoleChangeOutcome(initial, "tm-ops", "Owner", {
      ok: false,
      error: "Owner approval required on host",
    });
    expect(rejectedRole.effective).toBe(false);
    expect(rejectedRole.error).toBe("Owner approval required on host");
    expect(rejectedRole.state.roster.find((m) => m.id === "tm-ops")?.role).toBe("Maintainer");

    // Authenticated host receipt: effective and reported as Invited / Applied
    const authInvite = applyInviteOutcome(
      initial,
      { name: "Alex Rivera", handle: "alex@fleet-watch.team", role: "Viewer" },
      { ok: true, receipt: VALID_AUTH_RECEIPT },
      () => "tm-alex-host",
    );
    expect(authInvite.effective).toBe(true);
    expect(authInvite.status).toContain("Invited Alex Rivera as Viewer");
    expect(authInvite.state.roster.find((m) => m.id === "tm-alex-host")?.syncStatus).toBe(
      "host_effective",
    );

    const authRole = applyRoleChangeOutcome(authInvite.state, "tm-alex-host", "Maintainer", {
      ok: true,
      receipt: VALID_AUTH_RECEIPT,
      role: "Maintainer",
    });
    expect(authRole.effective).toBe(true);
    expect(authRole.status).toContain("Applied: Alex Rivera approval role updated to Maintainer");
    expect(authRole.state.roster.find((m) => m.id === "tm-alex-host")?.role).toBe("Maintainer");

    // View explicitly shows Demo / Draft Preview when unwired, labels callback availability
    // separately from Host Authenticated, and shows Host Authenticated only with a valid receipt.
    const previewHtml = renderTeamView(draftInvite.state, {
      hasHostInviteCallback: false,
      hasHostRoleCallback: false,
      inviteStatus: draftInvite.status,
      roleStatus: draftRole.status,
    });
    expect(previewHtml).toContain("Demo / Draft Preview");
    expect(previewHtml).toContain("Add Draft Invite (Demo / Draft Preview)");
    expect(previewHtml).not.toContain("Host Authenticated");

    const callbackOnlyHtml = renderTeamView(authRole.state, {
      hasHostInviteCallback: true,
      hasHostRoleCallback: true,
      hostAuthReceipt: null,
      inviteStatus: authInvite.status,
      roleStatus: authRole.status,
    });
    expect(callbackOnlyHtml).toContain("Host Callback Connected");
    expect(callbackOnlyHtml).toContain("Auth Unverified");
    expect(callbackOnlyHtml).not.toContain("Host Authenticated");
    expect(callbackOnlyHtml).toContain("Send Team Invite");

    const authHtml = renderTeamView(authRole.state, {
      hasHostInviteCallback: true,
      hasHostRoleCallback: true,
      hostAuthReceipt: VALID_AUTH_RECEIPT,
      inviteStatus: authInvite.status,
      roleStatus: authRole.status,
    });
    expect(authHtml).toContain("Host Callback Connected");
    expect(authHtml).toContain("Host Authenticated");
    expect(authHtml).not.toContain("Auth Unverified");
    expect(authHtml).toContain("Send Team Invite");
  });

  it("loads legacy local roster/invite rows as Demo / Draft Preview until reconciled with the host", () => {
    const storage = new MemoryStorage();
    // Simulate legacy localStorage payload with no syncStatus field and a spoofed host_effective row
    storage.setItem(
      TEAM_CLOUD_STORAGE_KEY,
      JSON.stringify({
        mode: "cloud_team",
        workspaceName: "Legacy Workspace",
        roster: [
          {
            id: "tm-legacy-1",
            name: "Legacy Owner",
            handle: "legacy@fleet-watch.team",
            role: "Owner",
            presence: "online",
            lastSeenLabel: "Active now",
          },
          {
            id: "tm-legacy-invite",
            name: "Pending Invite",
            handle: "pending@fleet-watch.team",
            role: "Reviewer",
            presence: "unknown",
            lastSeenLabel: "Invite pending",
            syncStatus: "host_effective",
          },
        ],
        completedTailscaleSteps: [],
      }),
    );

    const loaded = loadTeamCloudState(storage);
    expect(loaded.roster).toHaveLength(2);
    expect(loaded.roster.every((m) => m.syncStatus === "demo_draft_preview")).toBe(true);

    const html = renderTeamView(loaded, {
      hasHostInviteCallback: true,
      hasHostRoleCallback: true,
      hostAuthReceipt: null,
    });
    expect(html).toContain('data-testid="member-draft-tm-legacy-1"');
    expect(html).toContain('data-testid="member-draft-tm-legacy-invite"');
    expect(html).toContain("Host Callback Connected");
    expect(html).not.toContain("Host Authenticated");
  });

  it("adds a teammate via invite helper, rejects duplicates/invalid input, and updates teammate roles", () => {
    const storage = new MemoryStorage();
    const initial = defaultTeamCloudState();

    // Rejects invalid handle
    const badHandle = inviteTeammate(initial, { name: "Sam", handle: "not-an-email", role: "Reviewer" });
    expect(badHandle.error).toContain("valid email or Tailscale handle");
    expect(badHandle.state.roster).toHaveLength(initial.roster.length);

    // Adds valid teammate
    const added = inviteTeammate(
      initial,
      { name: "Alex Rivera", handle: "alex@fleet-watch.team", role: "Viewer" },
      () => "tm-alex",
    );
    expect(added.error).toBeNull();
    expect(added.state.roster).toHaveLength(initial.roster.length + 1);
    const alex = added.state.roster.find((m) => m.id === "tm-alex");
    expect(alex?.role).toBe("Viewer");
    expect(alex?.presence).toBe("unknown");

    // Rejects duplicate handle (case-insensitive)
    const dup = inviteTeammate(added.state, {
      name: "Alex Duplicate",
      handle: "ALEX@FLEET-WATCH.TEAM",
      role: "Reviewer",
    });
    expect(dup.error).toContain("already in the workspace roster");

    // Updates teammate role and persists across reload
    const promoted = updateTeammateRole(added.state, "tm-alex", "Maintainer");
    expect(promoted.roster.find((m) => m.id === "tm-alex")?.role).toBe("Maintainer");
    saveTeamCloudState(promoted, storage);

    const restored = loadTeamCloudState(storage);
    expect(restored.roster.find((m) => m.id === "tm-alex")?.role).toBe("Maintainer");

    const html = renderTeamView(restored);
    expect(html).toContain("Alex Rivera");
    expect(html).toContain('aria-label="Role for Alex Rivera"');
    expect(html).toContain('data-presence="online"');
  });

  it("enforces human-in-the-loop approval policy matrix for prod deploys and secrets", () => {
    expect(ROLE_APPROVAL_POLICIES.Owner.canApproveProdDeploy).toBe(true);
    expect(ROLE_APPROVAL_POLICIES.Owner.canApproveSecrets).toBe(true);

    for (const role of ["Maintainer", "Reviewer", "Viewer"] as const) {
      expect(ROLE_APPROVAL_POLICIES[role].canApproveProdDeploy).toBe(false);
      expect(ROLE_APPROVAL_POLICIES[role].canApproveSecrets).toBe(false);
    }

    const html = renderToStaticMarkup(<TeamCloudCollaborationPanel storage={new MemoryStorage()} />);
    expect(html).toContain("Human-in-the-loop sign-off");
    expect(html).toContain("Prod deploy sign-off");
    expect(html).toContain("Secrets sign-off");
  });

  it("persists Tailscale 4-step checklist completion under fw_desktop_team_cloud_v1", () => {
    const storage = new MemoryStorage();
    expect(TAILSCALE_ONBOARDING_STEPS).toHaveLength(4);
    const step = onboardingSteps("8447", "39280")[2];
    expect(step.title).toContain(":8447");
    expect(step.command).toBe("tailscale serve --https=8447 http://127.0.0.1:39280");
    for (const bad of ["0", "65536", "80; exit"]) {
      expect(() => onboardingSteps(bad)).toThrow();
      expect(() => onboardingSteps(undefined, bad)).toThrow();
    }

    let state = setTeamCollabMode(defaultTeamCloudState(), "tailscale_team");
    state = toggleTailscaleStep(state, "enable_tailscale");
    state = toggleTailscaleStep(state, "share_acl_tag");
    state = toggleTailscaleStep(state, "serve_magicdns_8444");
    saveTeamCloudState(state, storage);

    const reloaded = loadTeamCloudState(storage);
    expect(reloaded.completedTailscaleSteps).toEqual([
      "enable_tailscale",
      "share_acl_tag",
      "serve_magicdns_8444",
    ]);

    // Unchecking a step updates state cleanly
    const unchecked = toggleTailscaleStep(reloaded, "share_acl_tag");
    saveTeamCloudState(unchecked, storage);
    const reloaded2 = loadTeamCloudState(storage);
    expect(reloaded2.completedTailscaleSteps).toEqual(["enable_tailscale", "serve_magicdns_8444"]);

    const html = renderTeamView(reloaded2, { copiedStepId: "serve_magicdns_8444" });
    expect(html).toContain("Operator guidance");
    expect(html).toContain("2 of 4 steps complete");
    expect(html).toContain('data-tailscale-step="serve_magicdns_8444" data-completed="true"');
    expect(html).toContain('data-tailscale-step="verify_zero_funnel" data-completed="false"');
    expect(html).toContain(">Copied<");
  });

  it("defaults pooled quotas to honest Unknown when live telemetry is absent and syncs live pooledQuotas updates", () => {
    expect(formatHonestQuotaPct(null, false)).toBe("Unknown");
    expect(formatHonestQuotaPct(0, false)).toBe("Unknown");
    expect(formatHonestQuotaPct(Number.NaN, true)).toBe("Unknown");
    expect(formatHonestQuotaPct(undefined, true)).toBe("Unknown");
    expect(formatHonestQuotaPct(62, true)).toBe("62%");

    // Default state must NOT fabricate verified percentages
    const defaultState = defaultTeamCloudState();
    expect(defaultState.pooledQuotas.every((q) => !q.verified && q.usedPct === null)).toBe(true);
    const defaultHtml = renderToStaticMarkup(
      <TeamCloudCollaborationPanel storage={new MemoryStorage()} />,
    );
    expect(defaultHtml).toContain("Unknown");
    expect(defaultHtml).not.toContain("62%");
    expect(defaultHtml).not.toContain(">0%<");

    // Live pooledQuotas sync updates quotas cleanly
    const liveQuotas: PooledProviderQuota[] = [
      { id: "claude", provider: "Claude", usedPct: 62, verified: true, seatCount: 3, resetLabel: "Resets in 2d" },
      { id: "codex", provider: "Codex", usedPct: 0, verified: false, seatCount: 3, resetLabel: null },
      { id: "gemini", provider: "Gemini", usedPct: null, verified: false, seatCount: null, resetLabel: null },
    ];
    const synced = syncTeamCloudPooledQuotas(defaultState, liveQuotas);
    const html = renderTeamView(synced);
    expect(html).toContain("62%");
    expect(html).toContain("Unknown");
    expect(html).not.toContain(">0%<");
    expect(html).toContain("Reset window Unknown");
  });
});

describe("XrealGlassesHudPanel — Optical Preset & Honest Telemetry", () => {
  it("toggles pure #000000 transparent-lens mode and persists under fw_desktop_xreal_hud_v1", () => {
    const storage = new MemoryStorage();
    const initial = defaultXrealHudState();
    expect(initial.transparentLensBlack).toBe(true);

    const onHtml = renderXrealView(initial);
    expect(onHtml).toContain('data-transparent-lens="true"');
    expect(onHtml).toContain('aria-pressed="true"');
    expect(onHtml).toContain("transparent-lens");
    expect(onHtml).toContain("#000000 Transparent ON");

    const disabled = setXrealTransparentLens(initial, false);
    saveXrealHudState(disabled, storage);
    expect(storage.getItem(XREAL_HUD_STORAGE_KEY)).toContain('"transparentLensBlack":false');

    const reloaded = loadXrealHudState(storage);
    expect(reloaded.transparentLensBlack).toBe(false);

    const offHtml = renderXrealView(reloaded);
    expect(offHtml).toContain('data-transparent-lens="false"');
    expect(offHtml).toContain('aria-pressed="false"');
    expect(offHtml).toContain("Standard Dark OFF");
  });

  it("switches between 16:10 Compact and 32:9 Ultrawide Strip presets", () => {
    const storage = new MemoryStorage();
    const initial = defaultXrealHudState();
    expect(initial.aspectPreset).toBe("16:10_compact");

    const compactHtml = renderXrealView(initial);
    expect(compactHtml).toContain("preset-16-10");
    expect(compactHtml).toContain("16:10 Compact (1920×1200 micro-OLED)");

    const ultrawide = setXrealAspectPreset(initial, "32:9_ultrawide");
    saveXrealHudState(ultrawide, storage);
    const reloaded = loadXrealHudState(storage);
    expect(reloaded.aspectPreset).toBe("32:9_ultrawide");

    const wideHtml = renderXrealView(reloaded);
    expect(wideHtml).toContain("preset-32-9");
    expect(wideHtml).toContain("32:9 Ultrawide Strip (3DoF micro-OLED)");
  });

  it("adjusts and clamps center-safe margin guard inset and persists it", () => {
    const storage = new MemoryStorage();
    let state = defaultXrealHudState();
    expect(state.centerSafeInsetPct).toBe(XREAL_SAFE_INSET_DEFAULT);

    // Clamps above max and below min
    expect(setXrealCenterSafeInset(state, 99).centerSafeInsetPct).toBe(XREAL_SAFE_INSET_MAX);
    expect(setXrealCenterSafeInset(state, -5).centerSafeInsetPct).toBe(XREAL_SAFE_INSET_MIN);
    expect(setXrealCenterSafeInset(state, Number.NaN).centerSafeInsetPct).toBe(XREAL_SAFE_INSET_DEFAULT);

    state = setXrealCenterSafeInset(state, 12);
    saveXrealHudState(state, storage);
    const reloaded = loadXrealHudState(storage);
    expect(reloaded.centerSafeInsetPct).toBe(12);

    const html = renderXrealView(reloaded);
    expect(html).toContain('data-safe-inset-pct="12"');
    expect(html).toContain("12% inset");
    expect(html).toContain("--xreal-safe-inset:12%");
  });

  it("renders Unknown across all HUD metrics when live telemetry is absent (never fabricated verified numbers)", () => {
    const fallback = defaultXrealHudTelemetry();
    expect(fallback.activeStreams).toBeNull();
    expect(fallback.ramHeadroomPct).toBeNull();
    expect(fallback.ramVerified).toBe(false);
    expect(fallback.diskHeadroomGb).toBeNull();
    expect(fallback.diskVerified).toBe(false);
    expect(fallback.nextApprovalAlert).toBeNull();
    expect(fallback.providers.every((p) => !p.verified && p.usedPct === null)).toBe(true);

    const html = renderToStaticMarkup(<XrealGlassesHudPanel storage={new MemoryStorage()} />);
    expect(html).toContain("STREAMS: Unknown");
    expect(html).toContain("CLAUDE: Unknown");
    expect(html).toContain("CODEX: Unknown");
    expect(html).toContain("GEMINI: Unknown");
    expect(html).toContain("RAM FREE: Unknown · DISK FREE: Unknown");
    expect(html).toContain("NEXT APPROVAL: Unknown");
    expect(html).not.toContain("58%");
    expect(html).not.toContain("34%");
    expect(html).not.toContain("142 GB");
    expect(html).not.toContain("Prod deploy #412");
  });

  it("renders honest Unknown for unverified Claude/Codex/Gemini and for approval alerts whenever approvalsVerified !== true", () => {
    const unverifiedTelemetry: XrealHudTelemetry = {
      activeStreams: null,
      providers: [
        { provider: "Claude", usedPct: null, verified: false, statusLabel: "Unverified" },
        { provider: "Codex", usedPct: 0, verified: false, statusLabel: "Unverified" },
        { provider: "Gemini", usedPct: 45, verified: true, statusLabel: "Pacing OK" },
      ],
      ramHeadroomPct: null,
      ramVerified: false,
      diskHeadroomGb: null,
      diskVerified: false,
      nextApprovalAlert: null,
    };

    const html = renderToStaticMarkup(
      <XrealGlassesHudPanel storage={new MemoryStorage()} telemetry={unverifiedTelemetry} />,
    );
    expect(html).toContain("STREAMS: Unknown");
    expect(html).toContain("CLAUDE: Unknown");
    expect(html).toContain("CODEX: Unknown");
    expect(html).toContain("GEMINI: 45%");
    expect(html).toContain("RAM FREE: Unknown · DISK FREE: Unknown");
    expect(html).toContain("NEXT APPROVAL: Unknown");
    expect(html).not.toContain("NEXT APPROVAL: None pending");
    expect(html).not.toContain("CODEX: 0%");

    // Even when nextApprovalAlert is populated, approvalsVerified !== true must render Unknown
    const unverifiedWithString = renderToStaticMarkup(
      <XrealGlassesHudPanel
        storage={new MemoryStorage()}
        telemetry={{
          ...unverifiedTelemetry,
          approvalsVerified: false,
          nextApprovalAlert: "Prod deploy #412",
        }}
      />,
    );
    expect(unverifiedWithString).toContain("NEXT APPROVAL: Unknown");
    expect(unverifiedWithString).not.toContain("Prod deploy #412");

    // Only when approvalsVerified === true does null render "None pending" and non-empty render the alert
    const verifiedNoneHtml = renderToStaticMarkup(
      <XrealGlassesHudPanel
        storage={new MemoryStorage()}
        telemetry={{
          ...unverifiedTelemetry,
          approvalsVerified: true,
          nextApprovalAlert: null,
        }}
      />,
    );
    expect(verifiedNoneHtml).toContain("NEXT APPROVAL: None pending");

    const verifiedAlertHtml = renderToStaticMarkup(
      <XrealGlassesHudPanel
        storage={new MemoryStorage()}
        telemetry={{
          ...unverifiedTelemetry,
          approvalsVerified: true,
          nextApprovalAlert: "Prod deploy #412",
        }}
      />,
    );
    expect(verifiedAlertHtml).toContain("NEXT APPROVAL: Prod deploy #412");
  });
});

describe("cloud-hud.css — mobile-first, #000000 lens, and forced-colors safety", () => {
  it("enforces mobile-first stacked flex-direction, min-width: 0, pure #000000 lens, and forced-colors rules", async () => {
    const css = await readCss("components/cloud-hud/cloud-hud.css");
    expect(css).toContain("flex-direction: column;");
    expect(css).toContain("min-width: 0;");
    expect(css).toContain(".xreal-hud-viewport.transparent-lens");
    expect(css).toContain("background: #000000;");
    expect(css).toContain("@media (forced-colors: active)");
    expect(css).toContain("border: 2px solid Highlight;");
    expect(css).toContain("outline: 2px solid CanvasText;");
    expect(css).toContain("font-size: 13px;");
    expect(css).toContain("font-weight: 600;");
    expect(css).toContain("border: 2px solid #57F4EF;");
    expect(css).toContain("color: #F6FBFC;");
  });
});

describe("BL-0095: XREAL HUD disk headroom", () => {
  it("keeps sub-0.5 GB and negative readings distinct from 0 GB", () => {
    const cases: ReadonlyArray<[number, string]> = [
      [0, "0 GB"], [0.2, "<0.5 GB"], [0.5, "1 GB"], [-0.2, "-<0.5 GB"], [-0.5, "-1 GB"], [-1.5, "-2 GB"], [-3.6, "-4 GB"],
    ];
    for (const [diskHeadroomGb, label] of cases) {
      const html = renderToStaticMarkup(
        <XrealGlassesHudPanel
          storage={new MemoryStorage()}
          telemetry={{ ...defaultXrealHudTelemetry(), diskHeadroomGb, diskVerified: true }}
        />,
      ).replace(/&lt;/g, "<");
      expect(html).toContain(`DISK FREE: ${label}`);
    }
  });
});
