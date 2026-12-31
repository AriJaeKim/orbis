import type { HostGuard, ProjectPool, ProjectPoolsResponse, ProjectPoolStatus, RefillMode } from "../../generated/v1-contract";

/** Drafts, limits and wording for project pools and computer limits. No I/O, no React. */

export interface PoolSettings {
  pools: ProjectPool[];
  guards: HostGuard[];
}

/** Number inputs stay text until Save, so a half-typed value is never replaced. */
export interface PoolDraft {
  key: number;
  projectId: string;
  label: string;
  enabled: boolean;
  min: string;
  max: string;
  weight: string;
  stretch: boolean;
  hosts: string;
  refillMode: RefillMode;
}

export interface GuardDraft {
  key: number;
  host: string;
  cpu: string;
  ram: string;
}

export interface PoolsDraft {
  pools: PoolDraft[];
  guards: GuardDraft[];
}

export const ANY_HOST = "*";
/** The slug has only ASCII characters, so this is also the daemon's limit in bytes. */
const MAX_ID = 128;
const MAX_WORKERS = 100_000;
const MAX_WEIGHT = 10_000;
const DEFAULT_WEIGHT = 100;
const HOST = /^[A-Za-z0-9._-]{1,253}$/;

let nextKey = 0;
const key = () => ++nextKey;

/** The daemon identifies a project by its lowercase repository name. */
export function projectSlug(name: string): string {
  return name.trim().toLowerCase().replace(/[^a-z0-9._/-]+/g, "-").replace(/^-+|-+$/g, "")
    .replace(/\/+/g, "/").replace(/^\/+|\/+$/g, "");
}

export function newPool(projectId: string, label = projectId): PoolDraft {
  return {
    key: key(), projectId, label, enabled: true, min: "0", max: "", weight: String(DEFAULT_WEIGHT), stretch: true, hosts: "",
    refillMode: "always",
  };
}

export const newGuard = (host = "", cpu = ""): GuardDraft => ({ key: key(), host, cpu, ram: "" });

const text = (value: number | null | undefined) => (value == null ? "" : String(value));

export function toDraft({ pools, guards }: PoolSettings): PoolsDraft {
  return {
    pools: pools.map((pool) => ({
      key: key(), projectId: pool.project_id, label: pool.label ?? "", enabled: pool.enabled ?? true,
      min: String(pool.min_workers ?? 0), max: text(pool.max_workers), weight: String(pool.priority_weight ?? DEFAULT_WEIGHT),
      stretch: pool.stretch_enabled ?? true, hosts: (pool.preferred_hosts ?? []).join(", "),
      refillMode: pool.refill_mode ?? "always",
    })),
    guards: guards.map((guard) => ({
      key: key(), host: guard.host, cpu: text(guard.max_cpu_pct), ram: text(guard.max_ram_pct),
    })),
  };
}

function whole(value: string, min: number, max: number, what: string): number {
  const parsed = Number(value);
  if (!/^\d+$/.test(value.trim()) || parsed < min || parsed > max) throw new Error(`${what} must be a whole number from ${min} to ${max}.`);
  return parsed;
}

const optional = (value: string, min: number, max: number, what: string) =>
  value.trim() === "" ? null : whole(value, min, max, what);

/** Convert the draft to saved settings. Throws a message for the first invalid value. */
export function fromDraft(draft: PoolsDraft): PoolSettings {
  const ids = new Set<string>();
  const pools = draft.pools.map((pool): ProjectPool => {
    const id = pool.projectId;
    if (!id || ids.has(id)) throw new Error(id ? `${id} is listed twice.` : "Enter a repository name.");
    ids.add(id);
    if (id.length > MAX_ID) throw new Error(`Shorten the repository name to ${MAX_ID} characters: ${id}`);
    const label = pool.label.trim();
    // The daemon counts UTF-8 bytes in a label.
    if (new TextEncoder().encode(label).length > MAX_ID) throw new Error(`${id}: shorten the label to ${MAX_ID} bytes.`);
    const min = whole(pool.min, 0, MAX_WORKERS, `${id}: minimum workers`);
    const max = optional(pool.max, 1, MAX_WORKERS, `${id}: maximum workers`);
    if (max !== null && max < min) throw new Error(`${id}: maximum workers must be at least the minimum.`);
    const hosts = pool.hosts.split(",").map((host) => host.trim()).filter(Boolean);
    const bad = hosts.find((host) => !HOST.test(host));
    if (bad) throw new Error(`${id}: ${bad} is not a computer name.`);
    return {
      project_id: id, label, enabled: pool.enabled, min_workers: min, max_workers: max,
      priority_weight: whole(pool.weight, 1, MAX_WEIGHT, `${id}: priority`),
      stretch_enabled: pool.stretch, preferred_hosts: hosts, refill_mode: pool.refillMode,
    };
  });
  const names = new Set<string>();
  const guards = draft.guards.map((guard): HostGuard => {
    const host = guard.host.trim();
    if (host !== ANY_HOST && !HOST.test(host)) throw new Error("Enter a computer name for each limit, or * for any other computer.");
    if (names.has(host.toLowerCase())) throw new Error(`${host} has two limits.`);
    names.add(host.toLowerCase());
    const cpu = optional(guard.cpu, 10, 100, `${host}: CPU limit`);
    const ram = optional(guard.ram, 10, 95, `${host}: RAM limit`);
    if (cpu === null && ram === null) throw new Error(`${host}: set a CPU or RAM limit.`);
    return { host, max_cpu_pct: cpu, max_ram_pct: ram };
  });
  return { pools, guards };
}

const REASONS: Record<ProjectPoolStatus["reason"], string> = {
  disabled: "Paused",
  no_demand: "No queued work",
  demand_met: "All queued work has a slot",
  at_max_workers: "At its maximum",
  stretch_disabled: "At its minimum. Stretching is off",
  global_limit: "Waiting for a free slot",
  draining: "Over budget. Extra workers finish normally",
  ram_gated: "Waiting for RAM",
  cpu_gated: "Waiting for CPU",
  provider_held: "Waiting for provider quota",
  no_eligible_host: "No allowed computer can take work",
  no_launchable_work: "Queued work cannot start. Check its worktree",
  empty_backlog_paused: "Paused (empty backlog)",
};

export function projectSummary(project: ProjectPoolStatus): string {
  const counts = `${project.active_workers} active / ${project.allocated_budget} allocated / ${project.stretched_slots} stretched, ${project.queued_demand} queued`;
  const hosts = project.placements.map((place) => `${place.workers} on ${place.host_id}`).join(", ");
  return [counts, REASONS[project.reason], hosts && `Next: ${hosts}`, !project.runs_locally && "Not started by this computer's automatic refill"]
    .filter(Boolean).join(". ");
}

const percent = (value: number | null | undefined) => (value == null ? "unknown" : `${Math.round(value * 10) / 10}%`);

export function hostSummary(host: ProjectPoolsResponse["hosts"][number]): string {
  if (!host.online) return "Offline";
  return `CPU ${percent(host.cpu_pct)} of ${host.max_cpu_pct}%${host.cpu_gated ? " (holding new work)" : ""}, ` +
    `RAM ${percent(host.ram_pct)} of ${host.max_ram_pct}%${host.ram_gated ? " (holding new work)" : ""}, ` +
    `${host.available_slots} free ${host.available_slots === 1 ? "slot" : "slots"}`;
}

/** Running or queued projects that have no saved or drafted pool. */
export function unlistedProjects(live: ProjectPoolsResponse | null, draft: PoolsDraft): ProjectPoolStatus[] {
  const listed = new Set(draft.pools.map((pool) => pool.projectId));
  return (live?.projects ?? []).filter((project) => !listed.has(project.settings.project_id));
}
