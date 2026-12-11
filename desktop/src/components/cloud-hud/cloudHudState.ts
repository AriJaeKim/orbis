// Pure state, validation, honest-quota formatting, and localStorage persistence
// for Fleet Watch Desktop Slice 8: Team Cloud Collaboration & XREAL 1S Smart Glasses HUD.

export const TEAM_CLOUD_STORAGE_KEY = "fw_desktop_team_cloud_v1";
export const XREAL_HUD_STORAGE_KEY = "fw_desktop_xreal_hud_v1";

export type TeamCollabMode = "cloud_team" | "tailscale_team";
export type TeamRole = "Owner" | "Maintainer" | "Reviewer" | "Viewer";
export type PresenceStatus = "online" | "away" | "offline" | "unknown";

export const TEAM_ROLES: readonly TeamRole[] = ["Owner", "Maintainer", "Reviewer", "Viewer"] as const;

export interface RolePolicy {
  readonly role: TeamRole;
  readonly summary: string;
  readonly canApproveProdDeploy: boolean;
  readonly canApproveSecrets: boolean;
  readonly canApproveStaging: boolean;
  readonly canManageRoster: boolean;
}

export const ROLE_APPROVAL_POLICIES: Record<TeamRole, RolePolicy> = {
  Owner: {
    role: "Owner",
    summary: "Human-in-the-loop sign-off for prod deploys, secrets, and workspace policies.",
    canApproveProdDeploy: true,
    canApproveSecrets: true,
    canApproveStaging: true,
    canManageRoster: true,
  },
  Maintainer: {
    role: "Maintainer",
    summary: "Operates staging runs and gate queues; prod deploys & secrets require Owner sign-off.",
    canApproveProdDeploy: false,
    canApproveSecrets: false,
    canApproveStaging: true,
    canManageRoster: false,
  },
  Reviewer: {
    role: "Reviewer",
    summary: "Reviews PRs, gate evidence, and telemetry; cannot trigger deploys or edit secrets.",
    canApproveProdDeploy: false,
    canApproveSecrets: false,
    canApproveStaging: false,
    canManageRoster: false,
  },
  Viewer: {
    role: "Viewer",
    summary: "Read-only fleet visibility across streams, quotas, and status.",
    canApproveProdDeploy: false,
    canApproveSecrets: false,
    canApproveStaging: false,
    canManageRoster: false,
  },
};

export type TeammateSyncStatus = "host_effective" | "demo_draft_preview";

export interface TeammateRecord {
  id: string;
  name: string;
  handle: string;
  role: TeamRole;
  presence: PresenceStatus;
  lastSeenLabel: string;
  syncStatus?: TeammateSyncStatus;
}

export interface HostAuthReceipt {
  authenticated: boolean;
  actorId: string;
  confirmedAtIso: string;
  requestId?: string;
}

export interface HostInviteResult {
  ok: boolean;
  receipt?: HostAuthReceipt | null;
  teammate?: TeammateRecord;
  error?: string;
}

export interface HostRoleChangeResult {
  ok: boolean;
  receipt?: HostAuthReceipt | null;
  role?: TeamRole;
  error?: string;
}

export interface TeamMutationOutcome {
  state: TeamCloudState;
  effective: boolean;
  mode: "host_authenticated" | "demo_draft_preview";
  status: string | null;
  error: string | null;
}

export interface PooledProviderQuota {
  id: string;
  provider: string;
  usedPct: number | null;
  verified: boolean;
  seatCount: number | null;
  resetLabel: string | null;
}

export interface TailscaleChecklistStep {
  readonly id: string;
  readonly stepNumber: number;
  readonly title: string;
  readonly detail: string;
  readonly command: string;
}

export const TAILSCALE_ONBOARDING_STEPS: readonly TailscaleChecklistStep[] = [
  {
    id: "enable_tailscale",
    stepNumber: 1,
    title: "Enable Tailscale on workstation & phones",
    detail: "Sign every team workstation and companion phone into the same private Tailscale Tailnet.",
    command: "tailscale up --accept-routes",
  },
  {
    id: "share_acl_tag",
    stepNumber: 2,
    title: "Share Tailnet / ACL tag tag:fleet-watch",
    detail: "Apply the ACL tag so only authorized Fleet Watch team devices can reach the daemon.",
    command: "tailscale set --advertise-tags=tag:fleet-watch",
  },
  {
    id: "serve_magicdns_8444",
    stepNumber: 3,
    title: "Serve private MagicDNS HTTPS :8444",
    detail: "Expose the local Fleet Watch daemon privately inside your Tailnet over MagicDNS TLS.",
    command: "tailscale serve --https=8444 http://127.0.0.1:8444",
  },
  {
    id: "verify_zero_funnel",
    stepNumber: 4,
    title: "Verify zero public Funnel exposure",
    detail: "Confirm Tailscale Funnel is disabled so no Fleet Watch endpoint is reachable from the public internet.",
    command: "tailscale funnel status",
  },
] as const;

export interface TeamCloudState {
  mode: TeamCollabMode;
  workspaceName: string;
  roster: TeammateRecord[];
  pooledQuotas: PooledProviderQuota[];
  completedTailscaleSteps: string[];
}

export interface InviteDraft {
  name: string;
  handle: string;
  role: TeamRole;
}

export interface InviteValidationResult {
  ok: boolean;
  error: string | null;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export function getBrowserStorage(): StorageLike | null {
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    return null;
  }
  return null;
}

export function defaultTeamCloudState(): TeamCloudState {
  return {
    mode: "cloud_team",
    workspaceName: "Fleet Watch Workspace",
    roster: [
      {
        id: "tm-founder",
        name: "Ariel",
        handle: "ariel@fleet-watch.team",
        role: "Owner",
        presence: "online",
        lastSeenLabel: "Active now",
        syncStatus: "demo_draft_preview",
      },
      {
        id: "tm-ops",
        name: "Maya Chen",
        handle: "maya@fleet-watch.team",
        role: "Maintainer",
        presence: "online",
        lastSeenLabel: "2m ago",
        syncStatus: "demo_draft_preview",
      },
      {
        id: "tm-rev",
        name: "Devon Park",
        handle: "devon@fleet-watch.team",
        role: "Reviewer",
        presence: "away",
        lastSeenLabel: "18m ago",
        syncStatus: "demo_draft_preview",
      },
    ],
    pooledQuotas: [
      { id: "claude", provider: "Claude", usedPct: null, verified: false, seatCount: null, resetLabel: null },
      { id: "codex", provider: "Codex", usedPct: null, verified: false, seatCount: null, resetLabel: null },
      { id: "gemini", provider: "Gemini", usedPct: null, verified: false, seatCount: null, resetLabel: null },
    ],
    completedTailscaleSteps: [],
  };
}

/**
 * Honest quota formatter: returns "Unknown" whenever a quota reading is missing,
 * non-finite, or unverified — never fabricates 0%.
 */
export function formatHonestQuotaPct(usedPct: number | null | undefined, verified: boolean): string {
  if (!verified || usedPct === null || usedPct === undefined || !Number.isFinite(usedPct)) {
    return "Unknown";
  }
  const clamped = Math.max(0, Math.min(100, Math.round(usedPct)));
  return `${clamped}%`;
}

export function formatHonestCount(value: number | null | undefined, suffix = ""): string {
  if (value === null || value === undefined || !Number.isFinite(value) || value < 0) {
    return "Unknown";
  }
  const rounded = Math.round(value);
  return suffix ? `${rounded}${suffix}` : `${rounded}`;
}

export function validateInviteDraft(draft: InviteDraft, roster: readonly TeammateRecord[]): InviteValidationResult {
  const name = draft.name.trim();
  const handle = draft.handle.trim().toLowerCase();
  if (name.length < 2) {
    return { ok: false, error: "Enter a teammate name (at least 2 characters)." };
  }
  if (!handle || (!handle.includes("@") && !handle.startsWith("ts:"))) {
    return { ok: false, error: "Enter a valid email or Tailscale handle (e.g. alex@team.example or ts:alex)." };
  }
  if (!TEAM_ROLES.includes(draft.role)) {
    return { ok: false, error: "Select a valid approval role." };
  }
  const duplicate = roster.some((m) => m.handle.trim().toLowerCase() === handle);
  if (duplicate) {
    return { ok: false, error: `${draft.handle.trim()} is already in the workspace roster.` };
  }
  return { ok: true, error: null };
}

export function isValidHostAuthReceipt(
  receipt: HostAuthReceipt | null | undefined,
): receipt is HostAuthReceipt {
  if (!receipt || receipt.authenticated !== true) return false;
  if (typeof receipt.actorId !== "string" || receipt.actorId.trim().length === 0) return false;
  if (typeof receipt.confirmedAtIso !== "string" || Number.isNaN(Date.parse(receipt.confirmedAtIso))) {
    return false;
  }
  return true;
}

export function syncTeamCloudPooledQuotas(
  state: TeamCloudState,
  livePooledQuotas?: readonly PooledProviderQuota[],
): TeamCloudState {
  if (livePooledQuotas === undefined) return state;
  return {
    ...state,
    pooledQuotas: [...livePooledQuotas],
  };
}

export function applyRoleChangeOutcome(
  state: TeamCloudState,
  teammateId: string,
  role: TeamRole,
  hostResult?: HostRoleChangeResult | null,
): TeamMutationOutcome {
  const target = state.roster.find((m) => m.id === teammateId);
  if (!target || !TEAM_ROLES.includes(role)) {
    return {
      state,
      effective: false,
      mode: hostResult !== undefined ? "host_authenticated" : "demo_draft_preview",
      status: null,
      error: "Select a valid teammate and approval role.",
    };
  }

  if (hostResult === undefined) {
    const roster = state.roster.map((member) =>
      member.id === teammateId
        ? { ...member, role, syncStatus: "demo_draft_preview" as const }
        : member,
    );
    return {
      state: { ...state, roster },
      effective: false,
      mode: "demo_draft_preview",
      status: `Demo / Draft Preview: approval role for ${target.name} set to ${role} locally only — not applied without an authenticated host callback.`,
      error: null,
    };
  }

  if (hostResult && hostResult.ok && isValidHostAuthReceipt(hostResult.receipt)) {
    const confirmedRole = hostResult.role && TEAM_ROLES.includes(hostResult.role) ? hostResult.role : role;
    const roster = state.roster.map((member) =>
      member.id === teammateId
        ? { ...member, role: confirmedRole, syncStatus: "host_effective" as const }
        : member,
    );
    return {
      state: { ...state, roster },
      effective: true,
      mode: "host_authenticated",
      status: `Applied: ${target.name} approval role updated to ${confirmedRole} (authenticated by ${hostResult.receipt.actorId}).`,
      error: null,
    };
  }

  return {
    state,
    effective: false,
    mode: "host_authenticated",
    status: null,
    error: hostResult?.error ?? "Authenticated host confirmation failed; approval role change was not applied.",
  };
}

export function applyInviteOutcome(
  state: TeamCloudState,
  draft: InviteDraft,
  hostResult?: HostInviteResult | null,
  idFactory: () => string = () => `tm-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
): TeamMutationOutcome {
  const mode = hostResult !== undefined ? "host_authenticated" : "demo_draft_preview";
  const validation = validateInviteDraft(draft, state.roster);
  if (!validation.ok) {
    return { state, effective: false, mode, status: null, error: validation.error };
  }

  const trimmedName = draft.name.trim();
  const normalizedHandle = draft.handle.trim().toLowerCase();

  if (hostResult === undefined) {
    const draftRecord: TeammateRecord = {
      id: idFactory(),
      name: trimmedName,
      handle: normalizedHandle,
      role: draft.role,
      presence: "unknown",
      lastSeenLabel: "Demo / Draft Preview (not sent)",
      syncStatus: "demo_draft_preview",
    };
    return {
      state: { ...state, roster: [...state.roster, draftRecord] },
      effective: false,
      mode: "demo_draft_preview",
      status: `Demo / Draft Preview: ${trimmedName} (${draft.role}) saved in local draft only — invitation not sent without an authenticated host callback.`,
      error: null,
    };
  }

  if (hostResult && hostResult.ok && isValidHostAuthReceipt(hostResult.receipt)) {
    const created: TeammateRecord = hostResult.teammate
      ? { ...hostResult.teammate, syncStatus: "host_effective" }
      : {
          id: idFactory(),
          name: trimmedName,
          handle: normalizedHandle,
          role: draft.role,
          presence: "unknown",
          lastSeenLabel: "Invite sent via host",
          syncStatus: "host_effective",
        };
    return {
      state: { ...state, roster: [...state.roster, created] },
      effective: true,
      mode: "host_authenticated",
      status: `Invited ${created.name} as ${created.role} (authenticated by ${hostResult.receipt.actorId}).`,
      error: null,
    };
  }

  return {
    state,
    effective: false,
    mode: "host_authenticated",
    status: null,
    error: hostResult?.error ?? "Authenticated host confirmation required before sending invitations.",
  };
}

export function setTeamCollabMode(state: TeamCloudState, mode: TeamCollabMode): TeamCloudState {
  if (state.mode === mode) return state;
  return { ...state, mode };
}

export function updateTeammateRole(state: TeamCloudState, teammateId: string, role: TeamRole): TeamCloudState {
  if (!TEAM_ROLES.includes(role)) return state;
  let changed = false;
  const roster = state.roster.map((member) => {
    if (member.id !== teammateId) return member;
    if (member.role === role) return member;
    changed = true;
    return { ...member, role, syncStatus: "demo_draft_preview" as const };
  });
  return changed ? { ...state, roster } : state;
}

export function inviteTeammate(
  state: TeamCloudState,
  draft: InviteDraft,
  idFactory: () => string = () => `tm-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
): { state: TeamCloudState; error: string | null } {
  const validation = validateInviteDraft(draft, state.roster);
  if (!validation.ok) {
    return { state, error: validation.error };
  }
  const created: TeammateRecord = {
    id: idFactory(),
    name: draft.name.trim(),
    handle: draft.handle.trim().toLowerCase(),
    role: draft.role,
    presence: "unknown",
    lastSeenLabel: "Demo / Draft Preview (not sent)",
    syncStatus: "demo_draft_preview",
  };
  return {
    state: { ...state, roster: [...state.roster, created] },
    error: null,
  };
}

export function toggleTailscaleStep(state: TeamCloudState, stepId: string): TeamCloudState {
  const known = TAILSCALE_ONBOARDING_STEPS.some((s) => s.id === stepId);
  if (!known) return state;
  const exists = state.completedTailscaleSteps.includes(stepId);
  const completedTailscaleSteps = exists
    ? state.completedTailscaleSteps.filter((id) => id !== stepId)
    : [...state.completedTailscaleSteps, stepId];
  return { ...state, completedTailscaleSteps };
}

function isTeamRole(v: unknown): v is TeamRole {
  return typeof v === "string" && (TEAM_ROLES as readonly string[]).includes(v);
}

function isPresence(v: unknown): v is PresenceStatus {
  return v === "online" || v === "away" || v === "offline" || v === "unknown";
}

function isTeamCollabMode(v: unknown): v is TeamCollabMode {
  return v === "cloud_team" || v === "tailscale_team";
}

export function loadTeamCloudState(storage: StorageLike | null = getBrowserStorage()): TeamCloudState {
  const fallback = defaultTeamCloudState();
  if (!storage) return fallback;
  try {
    const raw = storage.getItem(TEAM_CLOUD_STORAGE_KEY);
    if (!raw) return fallback;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return fallback;
    const obj = parsed as Record<string, unknown>;

    const mode: TeamCollabMode = isTeamCollabMode(obj.mode) ? obj.mode : fallback.mode;
    const workspaceName =
      typeof obj.workspaceName === "string" && obj.workspaceName.trim().length > 0
        ? obj.workspaceName.trim()
        : fallback.workspaceName;

    const validStepIds = new Set(TAILSCALE_ONBOARDING_STEPS.map((s) => s.id));
    const completedTailscaleSteps = Array.isArray(obj.completedTailscaleSteps)
      ? Array.from(
          new Set(
            obj.completedTailscaleSteps.filter(
              (id): id is string => typeof id === "string" && validStepIds.has(id),
            ),
          ),
        )
      : fallback.completedTailscaleSteps;

    const roster: TeammateRecord[] = Array.isArray(obj.roster)
      ? obj.roster
          .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === "object"))
          .map((item) => ({
            id: typeof item.id === "string" && item.id ? item.id : "",
            name: typeof item.name === "string" ? item.name.trim() : "",
            handle: typeof item.handle === "string" ? item.handle.trim() : "",
            role: isTeamRole(item.role) ? item.role : "Viewer",
            presence: isPresence(item.presence) ? item.presence : "unknown",
            lastSeenLabel: typeof item.lastSeenLabel === "string" ? item.lastSeenLabel : "Unknown",
            // Local/legacy persisted roster rows remain Demo / Draft Preview until reconciled with the host.
            syncStatus: "demo_draft_preview" as const,
          }))
          .filter((m) => m.id.length > 0 && m.name.length > 0 && m.handle.length > 0)
      : fallback.roster;

    return {
      mode,
      workspaceName,
      roster: roster.length > 0 ? roster : fallback.roster,
      pooledQuotas: fallback.pooledQuotas,
      completedTailscaleSteps,
    };
  } catch {
    return fallback;
  }
}

export function saveTeamCloudState(state: TeamCloudState, storage: StorageLike | null = getBrowserStorage()): void {
  if (!storage) return;
  try {
    const payload = {
      mode: state.mode,
      workspaceName: state.workspaceName,
      roster: state.roster,
      completedTailscaleSteps: state.completedTailscaleSteps,
    };
    storage.setItem(TEAM_CLOUD_STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // Ignore storage quota or private-mode errors gracefully.
  }
}

// ---------------------------------------------------------------------------
// XREAL 1S Smart Glasses HUD state & persistence (fw_desktop_xreal_hud_v1)
// ---------------------------------------------------------------------------

export type XrealAspectPreset = "16:10_compact" | "32:9_ultrawide";

export const XREAL_SAFE_INSET_MIN = 0;
export const XREAL_SAFE_INSET_MAX = 20;
export const XREAL_SAFE_INSET_DEFAULT = 6;

export interface XrealProviderHudItem {
  provider: "Claude" | "Codex" | "Gemini";
  usedPct: number | null;
  verified: boolean;
  statusLabel: string;
}

export interface XrealHudTelemetry {
  activeStreams: number | null;
  providers: readonly XrealProviderHudItem[];
  ramHeadroomPct: number | null;
  ramVerified: boolean;
  diskHeadroomGb: number | null;
  diskVerified: boolean;
  nextApprovalAlert: string | null;
  approvalsVerified?: boolean;
}

export interface XrealHudState {
  transparentLensBlack: boolean;
  aspectPreset: XrealAspectPreset;
  centerSafeInsetPct: number;
}

export function clampSafeInsetPct(value: number): number {
  if (!Number.isFinite(value)) return XREAL_SAFE_INSET_DEFAULT;
  return Math.max(XREAL_SAFE_INSET_MIN, Math.min(XREAL_SAFE_INSET_MAX, Math.round(value)));
}

export function defaultXrealHudState(): XrealHudState {
  return {
    transparentLensBlack: true,
    aspectPreset: "16:10_compact",
    centerSafeInsetPct: XREAL_SAFE_INSET_DEFAULT,
  };
}

export function defaultXrealHudTelemetry(): XrealHudTelemetry {
  return {
    activeStreams: null,
    providers: [
      { provider: "Claude", usedPct: null, verified: false, statusLabel: "Unknown" },
      { provider: "Codex", usedPct: null, verified: false, statusLabel: "Unknown" },
      { provider: "Gemini", usedPct: null, verified: false, statusLabel: "Unknown" },
    ],
    ramHeadroomPct: null,
    ramVerified: false,
    diskHeadroomGb: null,
    diskVerified: false,
    nextApprovalAlert: null,
    approvalsVerified: false,
  };
}

export function setXrealTransparentLens(state: XrealHudState, enabled: boolean): XrealHudState {
  if (state.transparentLensBlack === enabled) return state;
  return { ...state, transparentLensBlack: enabled };
}

export function setXrealAspectPreset(state: XrealHudState, preset: XrealAspectPreset): XrealHudState {
  if (state.aspectPreset === preset) return state;
  return { ...state, aspectPreset: preset };
}

export function setXrealCenterSafeInset(state: XrealHudState, insetPct: number): XrealHudState {
  const clamped = clampSafeInsetPct(insetPct);
  if (state.centerSafeInsetPct === clamped) return state;
  return { ...state, centerSafeInsetPct: clamped };
}

function isXrealAspectPreset(v: unknown): v is XrealAspectPreset {
  return v === "16:10_compact" || v === "32:9_ultrawide";
}

export function loadXrealHudState(storage: StorageLike | null = getBrowserStorage()): XrealHudState {
  const fallback = defaultXrealHudState();
  if (!storage) return fallback;
  try {
    const raw = storage.getItem(XREAL_HUD_STORAGE_KEY);
    if (!raw) return fallback;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return fallback;
    const obj = parsed as Record<string, unknown>;
    return {
      transparentLensBlack:
        typeof obj.transparentLensBlack === "boolean" ? obj.transparentLensBlack : fallback.transparentLensBlack,
      aspectPreset: isXrealAspectPreset(obj.aspectPreset) ? obj.aspectPreset : fallback.aspectPreset,
      centerSafeInsetPct:
        typeof obj.centerSafeInsetPct === "number"
          ? clampSafeInsetPct(obj.centerSafeInsetPct)
          : fallback.centerSafeInsetPct,
    };
  } catch {
    return fallback;
  }
}

export function saveXrealHudState(state: XrealHudState, storage: StorageLike | null = getBrowserStorage()): void {
  if (!storage) return;
  try {
    storage.setItem(XREAL_HUD_STORAGE_KEY, JSON.stringify(state));
  } catch {
    // Ignore storage quota or private-mode errors gracefully.
  }
}
