// Plain words for the codes the daemon returns. An unknown code is shown as it is, never hidden.
import type { OnboardingNotice, OnboardingReceipt, OnboardingRole, OnboardingState } from "../../generated/v1-contract";
import { UNREACHABLE, UNSUPPORTED, type OnboardingError } from "./peerOnboardingClient";

export const ROLES: readonly { id: OnboardingRole; label: string; detail: string }[] = [
  { id: "local_only", label: "Local only", detail: "Work stays on this computer. Nothing is sent or received." },
  { id: "peer_only", label: "Link and sync only", detail: "Stay linked and sync settings, without sending or running work." },
  { id: "send_only", label: "Send only", detail: "Send work to linked computers. Accept none here." },
  { id: "receive_read_only", label: "Receive read-only work", detail: "Run read-only work for computers you choose." },
  { id: "send_and_receive", label: "Send and receive", detail: "Send work, and run read-only work for computers you choose." },
];

export const roleLabel = (role: OnboardingRole | null | undefined) =>
  ROLES.find((entry) => entry.id === role)?.label ?? "Not chosen";
export const receives = (role: OnboardingRole) => role === "receive_read_only" || role === "send_and_receive";
export const sends = (role: OnboardingRole) => role === "send_only" || role === "send_and_receive";

export const STATE_TEXT: Record<OnboardingState, string> = {
  unconfigured: "Not set up yet. Your current sharing settings stay in effect until you apply a setup.",
  active: "Set up.",
  denied: "Setup stopped partway. This computer gets no work from others until you finish it.",
  corrupt: "The saved setup cannot be read. This computer gets no work from others until you review it again.",
};

const TEXT: Record<string, string> = {
  // Folders and projects
  root_unavailable: "The folder is missing",
  root_protected: "The folder is protected",
  repository_unavailable: "No Git repository was found",
  repository_not_inspected: "The repository was not checked in time. Check again",
  workspace_roots_missing: "No approved folders are set up",
  project_identity_mismatch: "The folder belongs to a different repository",
  project_remote_untrusted: "The repository is not on GitHub",
  project_archived: "The project is archived",
  project_id_conflict: "Another project uses this ID",
  project_ambiguous_workspace: "More than one project uses this folder",
  project_id_unsupported: "The project ID cannot be used",
  project_tag_conflict: "Another project is tagged with this repository",
  project_id_differs: "An existing project with a different ID will be used",
  project_identity_changed: "The repository of this project changed",
  project_origin_missing: "The repository has no origin remote",
  project_remote_conflict: "The repository remotes disagree",
  project_linked_worktree: "The folder is a linked Git worktree",
  project_multiple_checkouts: "The repository has more than one checkout",
  project_missing: "A project in the setup no longer exists",
  project_not_shared: "The project is not shared",
  project_changed: "A project changed",
  ambiguous_project: "More than one shared project matches",
  // Computers
  peer_links_unavailable: "Linked computers could not be read",
  sender_not_linked: "The computer is not linked",
  sender_not_pinned: "The computer's key is not pinned. Exchange keys under peer security",
  sender_relinked: "This computer was linked again with a new key",
  sender_identity_changed: "The computer's key changed",
  service_sharing_disabled: "Service sharing is off for this computer",
  schedule_sharing_disabled: "Schedule sharing is off for this computer",
  unknown_peer: "The computer is not linked",
  peer_login_required: "Sign in to the linked computer again",
  peer_offline: "The computer is offline",
  peer_unreachable: "The computer did not answer",
  peer_results_unavailable: "The computer cannot return results",
  peer_provider_unavailable: "The provider is not available there",
  peer_model_unavailable: "The model is not available there",
  peer_handoff_not_permitted: "The computer does not accept this work from here",
  preflight_unsupported: "The computer runs a version without this check",
  preflight_failed: "The other computer could not finish the check",
  // Providers and models
  provider_local_only: "Local work only",
  provider_not_installed: "Not installed",
  provider_not_authenticated: "Sign-in needed",
  provider_auth_unknown: "Sign-in state is unknown",
  provider_admission_held: "New work is on hold",
  provider_transport_unavailable: "Cannot run work from other computers",
  managed_provider_denied: "Blocked by your organization's policy",
  managed_setting_locked: "Locked by your organization's policy",
  runner_unavailable: "The runner was not found",
  catalog_missing: "No model list. Refresh models",
  model_not_advertised: "The model is not in the provider's list",
  model_not_verified: "The model could not be confirmed in the provider's list",
  delegation_saturated: "The computer is at its work limit",
  // Consent
  incoming_read_only_work: "Allow the chosen computers to start read-only work on this computer",
  incoming_prompt_disclosure: "I understand their prompts come to this computer and results go back to them",
  incoming_portable: "Also allow work that has no project",
  incoming_schedules: "Also allow scheduled work and failover",
  policy_replaced: "Replace the saved setup that cannot be read",
  legacy_audience_review: "Computers that can see shared projects today will be limited to this setup",
  implicit_local_narrowed: "Also limit what this computer runs for itself to these providers",
  // Setup and roles
  role_send_disabled: "This computer's role does not send work",
  onboarding_incomplete: "Setup is not finished",
  onboarding_policy_unavailable: "The saved setup could not be read or written",
  policy_superseded: "A newer setup replaced this one",
  capability_missing: "A capability in the setup is off",
  thread_archived: "The thread is archived",
  unknown_parent_thread: "The thread was not found",
  // Request problems
  [UNREACHABLE]: "Orbis on this computer did not answer",
  [UNSUPPORTED]: "The Orbis service on this computer is an older version without this feature. Update Orbis, then try again",
  absent: "Orbis is not running on this computer",
  http_disabled: "The local Orbis connection is turned off",
  invalid_input: "This request was not valid and was not sent",
  unauthorized: "This session is signed out. Reload the dashboard",
  local_session_required: "Open Orbis on the computer you are setting up. Setup cannot be changed from another computer",
  onboarding_blocked: "Something blocks this setup",
  onboarding_plan_changed: "Something changed since you reviewed this plan",
  onboarding_changed_during_apply: "Something changed while the setup was being applied",
  onboarding_key_conflict: "This request was already used for a different setup",
  onboarding_busy: "Another setup is running",
  onboarding_unavailable: "Setup is unavailable right now",
  settings_unavailable: "Settings could not be read or written",
  peer_trust_unavailable: "Peer keys could not be read",
  projects_unavailable: "Projects could not be read",
  model_probe_unavailable: "This provider has no model refresh",
  model_probe_budget: "Too many refreshes this hour",
  model_probe_failed: "The provider did not answer",
  model_not_found: "This provider's models refresh on their own",
};

export function codeText(code: string): string {
  const [name, ...rest] = code.split(": ");
  const known = TEXT[name] ?? name;
  return rest.length ? `${known}: ${rest.join(": ")}` : known;
}

export const noticeText = ({ code, subject }: OnboardingNotice) => codeText(subject ? `${code}: ${subject}` : code);
export const noticeKey = ({ code, subject }: OnboardingNotice) => `${code}\u0000${subject ?? ""}`;

const SECTIONS: Record<string, string> = {
  role: "Role",
  runner: "Provider and model",
  project: "Project",
  capability: "Capability",
  shared_project: "Shared project",
  incoming: "Incoming work",
  sender: "Allowed computer",
};
export const sectionText = (section: string) => SECTIONS[section] ?? section;

/** Null means the daemon does not know, which is never the same as "no". */
export function yesNo(value: boolean | null | undefined): string {
  if (value === true) return "Yes";
  return value === false ? "No" : "Unknown";
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

export function ageText(iso: string | null | undefined, nowMs: number): string {
  const at = iso ? Date.parse(iso) : Number.NaN;
  if (!Number.isFinite(at)) return "age unknown";
  const age = Math.max(0, nowMs - at);
  if (age < MINUTE) return "just now";
  if (age < HOUR) return `${Math.floor(age / MINUTE)} min ago`;
  return age < DAY ? `${Math.floor(age / HOUR)} h ago` : `${Math.floor(age / DAY)} d ago`;
}

/** Stages after review have already closed access, so the setup must be finished or reviewed again. */
const PARTIAL_STAGES = new Set(["projects", "capabilities", "shared_projects", "revalidate", "activate"]);
const REPLAN_CODES = new Set([
  "onboarding_plan_changed", "onboarding_changed_during_apply", "onboarding_key_conflict", "project_changed",
  "onboarding_blocked", "invalid_plan_hash",
]);
const NO_ANSWER = new Set([UNREACHABLE, "malformed_response", "response_too_large", "schema_mismatch"]);

export function setupIsActive(receipt: OnboardingReceipt): boolean {
  return receipt.state === "active" && !receipt.drift.some(({ code }) => code === "onboarding_incomplete");
}

export interface ApplyFailure {
  message: string;
  blockers: string[];
  /** Access is closed or its state is unknown until the setup is finished. */
  unfinished: boolean;
  /** The reviewed plan no longer holds. Otherwise the same request can be sent again. */
  replan: boolean;
}

const HTTP_CONFLICT = 409;
const HTTP_UNPROCESSABLE = 422;

export function applyFailure(error: OnboardingError, unfinished = false): ApplyFailure {
  const unknown = error.status === undefined && NO_ANSWER.has(error.code);
  const partial = PARTIAL_STAGES.has(error.stage ?? "");
  const replan = REPLAN_CODES.has(error.code) || error.status === HTTP_CONFLICT || error.status === HTTP_UNPROCESSABLE;
  const outcome = unknown || (unfinished && !partial)
    ? "The setup may or may not be finished. Try again to find out. This is safe to repeat."
    : partial
      ? "The setup stopped partway. This computer gets no work from others until you finish it."
      : "Nothing was changed.";
  const next = replan ? " Review the changes again." : "";
  return {
    message: `${codeText(error.code)}. ${outcome}${next}`,
    blockers: error.blockers.map(codeText),
    unfinished: unfinished || unknown || partial,
    replan,
  };
}
