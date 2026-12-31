// The choices a person makes before review. A draft lives only in memory. It is not consent.
import type {
  OnboardingDesired, OnboardingDiscovery, OnboardingNotice, OnboardingPlan, OnboardingProject, OnboardingRole,
  OnboardingRoot,
} from "../../generated/v1-contract";
import { noticeKey, receives } from "./onboardingText";

export interface SetupDraft {
  role: OnboardingRole;
  /** Provider or runner ID to the exact models chosen for it. */
  runners: Record<string, string[]>;
  roots: string[];
  /** The four lists below apply only to roles that receive work. */
  senders: string[];
  providers: string[];
  incomingRoots: string[];
  portable: boolean;
  schedules: boolean;
}

export type ListField = "roots" | "senders" | "providers" | "incomingRoots";

/**
 * Starts from the saved setup where the daemon reports it. Saved models are not reported, so none are guessed.
 * Entries that no longer exist here cannot be shown, so they are left out and the review lists their removal.
 */
export function draftFrom(discovery: OnboardingDiscovery): SetupDraft {
  const incoming = discovery.incoming?.allow ? discovery.incoming : null;
  const shared = new Set(discovery.projects.filter((p) => p.shared && !p.archived).map((p) => p.id));
  const listed = discovery.state === "unconfigured" ? [] : discovery.roots
    .filter((root) => root.repo && root.project_id && shared.has(root.project_id)).map((root) => root.name);
  const present = (saved: string[] | undefined, here: string[]) => (saved ?? []).filter((item) => here.includes(item));
  const incomingRoots = present(incoming?.roots, discovery.roots.map((root) => root.name));
  const providers = present(incoming?.providers, discovery.providers.map((entry) => entry.provider));
  return {
    role: discovery.role ?? "local_only",
    runners: Object.fromEntries(providers.map((provider) => [provider, []])),
    roots: [...new Set([...listed, ...incomingRoots])],
    senders: present(incoming?.senders, discovery.identities.map((entry) => entry.node_id)),
    providers,
    incomingRoots,
    portable: incoming?.portable ?? false,
    schedules: incoming?.schedules ?? false,
  };
}

const without = (list: string[], value: string) => list.filter((item) => item !== value);
const toggled = (list: string[], value: string, on: boolean) => (on ? [...without(list, value), value] : without(list, value));

/** Turning a folder or runner off also withdraws it from incoming work. */
export function toggleItem(draft: SetupDraft, field: ListField, value: string, on: boolean): SetupDraft {
  const next = { ...draft, [field]: toggled(draft[field], value, on) };
  if (field === "roots" && !on) next.incomingRoots = without(draft.incomingRoots, value);
  return next;
}

export function toggleRunner(draft: SetupDraft, id: string, on: boolean): SetupDraft {
  const runners = { ...draft.runners };
  if (on) runners[id] = runners[id] ?? [];
  else delete runners[id];
  return { ...draft, runners, providers: on ? draft.providers : without(draft.providers, id) };
}

export function toggleModel(draft: SetupDraft, id: string, model: string, on: boolean): SetupDraft {
  return { ...draft, runners: { ...draft.runners, [id]: toggled(draft.runners[id] ?? [], model, on) } };
}

const PROJECT_ID_MAX = 64;
export const projectId = (root: OnboardingRoot) => root.project_id
  ?? (root.name.toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^[-_]+|-+$/g, "").slice(0, PROJECT_ID_MAX) || "project");

function projectsOf(draft: SetupDraft, discovery: OnboardingDiscovery): OnboardingProject[] {
  return discovery.roots.flatMap((root) => {
    if (!root.repo || !draft.roots.includes(root.name)) return [];
    const id = projectId(root);
    const name = discovery.projects.find((project) => project.id === root.project_id)?.name ?? root.name;
    return [{ root: root.name, repo: root.repo, preferred_id: id, name }];
  });
}

export function desiredFrom(draft: SetupDraft, discovery: OnboardingDiscovery): OnboardingDesired {
  const base = {
    schema_version: 1,
    role: draft.role,
    runners: Object.entries(draft.runners).map(([provider, models]) => ({
      provider,
      instance: discovery.providers.find((entry) => entry.provider === provider)?.instance ?? provider,
      models,
    })),
    projects: projectsOf(draft, discovery),
  };
  if (!receives(draft.role)) return { ...base, incoming: { allow: false } };
  return {
    ...base,
    incoming: {
      allow: true, senders: draft.senders, providers: draft.providers, roots: draft.incomingRoots,
      portable: draft.portable, schedules: draft.schedules,
    },
  };
}

/** Stops incoming work. Sending is kept only for a role that already sends. */
export function revokeDraft(role: OnboardingRole | null | undefined): SetupDraft {
  return {
    role: role === "send_and_receive" ? "send_only" : "local_only",
    runners: {}, roots: [], senders: [], providers: [], incomingRoots: [], portable: false, schedules: false,
  };
}

/** What is missing before a plan can be asked for. The daemon checks all of this again. */
export function draftProblems(draft: SetupDraft, discovery: OnboardingDiscovery): string[] {
  const problems: string[] = [];
  const repos = new Map<string, string>();
  for (const name of draft.roots) {
    const repo = discovery.roots.find((root) => root.name === name)?.repo;
    if (!repo) problems.push(`Folder ${name} has no GitHub repository that Orbis can match. Clear it or check again.`);
    else if (repos.has(repo)) problems.push(`Folders ${repos.get(repo)} and ${name} hold the same repository. Choose one.`);
    else repos.set(repo, name);
  }
  if (!receives(draft.role)) return problems;
  if (!draft.senders.length) problems.push("Choose at least one computer that may send work here.");
  if (!draft.providers.length) problems.push("Choose at least one provider for incoming work.");
  for (const provider of draft.providers) {
    if (!draft.runners[provider]?.length) problems.push(`Choose at least one ${provider} model for incoming work.`);
  }
  if (!draft.incomingRoots.length && !draft.portable && !draft.schedules) {
    problems.push("Choose what incoming work may use: a project, work without a project, or scheduled work.");
  }
  return problems;
}

/**
 * Everything the person must tick before Apply. Incoming scopes are always asked for, even if the daemon
 * did not list them, so a plan can never open access without its own consent.
 */
export function requiredConsents(plan: OnboardingPlan): OnboardingNotice[] {
  const incoming = plan.desired.incoming;
  const implied: OnboardingNotice[] = !incoming?.allow ? [] : [
    { code: "incoming_read_only_work" },
    ...(incoming.portable ? [{ code: "incoming_portable" }] : []),
    ...(incoming.schedules ? [{ code: "incoming_schedules" }] : []),
  ];
  const listed = new Set(plan.confirmations.map(noticeKey));
  return [...implied.filter((notice) => !listed.has(noticeKey(notice))), ...plan.confirmations];
}

/** The opt-out only hides the first-run offer. It says nothing about sharing and never leaves this browser. */
export const OPT_OUT_KEY = "fw_desktop_peer_setup_prompt_v1";

export function loadOptOut(): boolean {
  try { return window.localStorage.getItem(OPT_OUT_KEY) === "hidden"; } catch { return false; }
}

export function saveOptOut(hidden: boolean): void {
  try {
    if (hidden) window.localStorage.setItem(OPT_OUT_KEY, "hidden");
    else window.localStorage.removeItem(OPT_OUT_KEY);
  } catch { /* Storage is blocked, so the offer shows again next time. */ }
}
