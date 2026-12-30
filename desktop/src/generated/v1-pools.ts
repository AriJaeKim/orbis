// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type ElasticPoolsReason = "ok" | "ram_gated" | "ram_unknown" | "cpu_gated" | "provider_held" | "global_limit";
export type EngineLimits = {
  max_backlog_items?: number | null;
  max_concurrent_agents?: number | null;
  max_open_prs?: number | null;
};
export type EngineSettings = {
  disk_free_gb?: number | null;
  limits: EngineLimits;
  parallel_streams?: number | null;
  phone_https_bridge: boolean;
  prefix_stagger_ms?: number | null;
  slot_refill: SlotRefill;
  tailscale_enabled: boolean;
  tailscale_hosts: string;
};
export type HostGuard = {
  host: string;
  max_cpu_pct?: number | null;
  max_ram_pct?: number | null;
};
export type HostPlacement = {
  host_id: string;
  workers: number;
};
export type PoolHost = {
  active_jobs?: number | null;
  available_slots: number;
  blocked_by?: string | null;
  cpu_gated: boolean;
  cpu_pct?: number | null;
  host_id: string;
  label: string;
  max_cpu_pct: number;
  max_jobs?: number | null;
  max_ram_pct: number;
  online: boolean;
  ram_gated: boolean;
  ram_pct?: number | null;
};
export type ProjectPool = {
  enabled?: boolean;
  label?: string;
  max_workers?: number | null;
  min_workers?: number;
  preferred_hosts?: Array<string>;
  priority_weight?: number;
  project_id: string;
  refill_mode?: RefillMode;
  stretch_enabled?: boolean;
};
export type ProjectPoolReason =
  | "disabled"
  | "no_demand"
  | "demand_met"
  | "at_max_workers"
  | "stretch_disabled"
  | "global_limit"
  | "draining"
  | "ram_gated"
  | "cpu_gated"
  | "provider_held"
  | "no_eligible_host"
  | "no_launchable_work"
  | "empty_backlog_paused";
export type ProjectPoolStatus = {
  active_workers: number;
  allocated_budget: number;
  configured: boolean;
  new_starts: number;
  placements: Array<HostPlacement>;
  queued_demand: number;
  reason: ProjectPoolReason;
  runs_locally: boolean;
  settings: ProjectPool;
  stretched_slots: number;
  unplaced_slots: number;
};
export type ProjectPoolsResponse = {
  active_workers: number;
  cpu_gated: boolean;
  cpu_pct?: number | null;
  empty_backlog_paused?: boolean;
  global_available_slots: number;
  hosts: Array<PoolHost>;
  max_active_streams: number;
  max_cpu_pct: number;
  max_ram_pct: number;
  pools_configured: boolean;
  projects: Array<ProjectPoolStatus>;
  ram_gated: boolean;
  ram_pct?: number | null;
  reason: ElasticPoolsReason;
  refill_enabled: boolean;
  schema_version: number;
  unattributed_workers: number;
};
export type RefillMode = "always" | "burn_until_on_pace";
export type SlotRefill = {
  burn_min_streams?: number | null;
  enabled: boolean;
  host_guards?: Array<HostGuard> | null;
  max_active_streams?: number | null;
  max_ram_pct?: number | null;
  min_active_streams: number;
  project_pools?: Array<ProjectPool> | null;
};
