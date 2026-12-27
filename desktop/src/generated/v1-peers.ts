// GENERATED â€” DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type OnboardingApply = {
  client_request_id: string;
  desired: OnboardingDesired;
  plan_hash: string;
};
export type OnboardingApplyStatus = "applied" | "unchanged";
export type OnboardingChange = {
  action: OnboardingChangeAction;
  section: string;
  value: string;
};
export type OnboardingChangeAction = "set" | "add" | "remove";
export type OnboardingDesired = {
  incoming?: OnboardingIncoming;
  projects?: Array<OnboardingProject>;
  role: OnboardingRole;
  runners?: Array<OnboardingRunner>;
  schema_version: number;
};
export type OnboardingDiscovery = {
  host: string;
  identities: Array<OnboardingIdentity>;
  incoming?: OnboardingIncoming | null;
  projects: Array<OnboardingProjectCandidate>;
  providers: Array<OnboardingProvider>;
  reasons: Array<string>;
  revision: string;
  role?: OnboardingRole | null;
  roots: Array<OnboardingRoot>;
  runners: Array<OnboardingRunnerCandidate>;
  schema_version: number;
  state: OnboardingState;
};
export type OnboardingIdentity = {
  eligible: boolean;
  node_id: string;
  pinned: boolean;
  reasons: Array<string>;
  schedules_allowed: boolean;
  services_allowed: boolean;
};
export type OnboardingIncoming = {
  allow: boolean;
  portable?: boolean;
  providers?: Array<string>;
  roots?: Array<string>;
  schedules?: boolean;
  senders?: Array<string>;
};
export type OnboardingModel = {
  context_window_tokens?: number | null;
  id: string;
  label: string;
  max_output_tokens?: number | null;
  retired: boolean;
  supports_tools?: boolean | null;
  supports_vision?: boolean | null;
};
export type OnboardingNotice = {
  code: string;
  subject?: string | null;
};
export type OnboardingPlan = {
  audience: Array<string>;
  blockers: Array<OnboardingNotice>;
  changes: Array<OnboardingChange>;
  confirmations: Array<OnboardingNotice>;
  desired: OnboardingDesired;
  host: string;
  plan_hash: string;
  projects: Array<OnboardingResolvedProject>;
  revision: string;
  schema_version: number;
  unchanged: boolean;
};
export type OnboardingProject = {
  name: string;
  preferred_id: string;
  repo: string;
  root: string;
};
export type OnboardingProjectAction = "create" | "reuse" | "tag";
export type OnboardingProjectCandidate = {
  archived: boolean;
  id: string;
  name: string;
  repo_tag?: string | null;
  root?: string | null;
  shared: boolean;
};
export type OnboardingProvider = {
  admitted: boolean;
  authenticated?: boolean | null;
  catalog_fetched_at?: string | null;
  catalog_id: string;
  installed?: boolean | null;
  instance: string;
  local_eligible: boolean;
  models: Array<OnboardingModel>;
  policy_allowed: boolean;
  provider: string;
  reasons: Array<string>;
  remote_eligible: boolean;
  transport_ready: boolean;
};
export type OnboardingReceipt = {
  drift: Array<OnboardingNotice>;
  host: string;
  plan_hash: string;
  policy_revision: number;
  projects: Array<OnboardingResolvedProject>;
  role: OnboardingRole;
  schema_version: number;
  sender_verification_pending: boolean;
  state: OnboardingState;
  status: OnboardingApplyStatus;
};
export type OnboardingResolvedProject = {
  action: OnboardingProjectAction;
  id: string;
  repo: string;
  root: string;
};
export type OnboardingRole = "local_only" | "send_only" | "receive_read_only" | "send_and_receive" | "peer_only";
export type OnboardingRoot = {
  linked_worktree: boolean;
  name: string;
  project_id?: string | null;
  reasons: Array<string>;
  repo?: string | null;
};
export type OnboardingRunner = {
  instance: string;
  models: Array<string>;
  provider: string;
};
export type OnboardingRunnerCandidate = {
  enabled?: boolean | null;
  id: string;
  installed?: boolean | null;
  kind: OnboardingRunnerKind;
  name: string;
  reasons: Array<string>;
  remote_eligible: boolean;
};
export type OnboardingRunnerKind = "builtin" | "custom_harness" | "local_llm";
export type OnboardingState = "active" | "unconfigured" | "denied" | "corrupt";
export type OnboardingVerifyRequest = {
  dry_run: boolean;
  model: string;
  parent_thread_id: string;
  permission_mode: string;
  provider: string;
  repo: string;
  target_node: string;
  task_kind: string;
};
export type OnboardingVerifyResponse = {
  blockers: Array<string>;
  checked_at: number;
  eligible: boolean;
  launched: boolean;
  model: string;
  provider: string;
  receiver_checked: boolean;
  remote_project_id?: string | null;
  schema_version: number;
  stage?: string | null;
  target_node: string;
  version: string;
};
export type PeerCapacity = {
  active_heavy_jobs?: number | null;
  capabilities: Array<string>;
  cpu_pct?: number | null;
  ram_pct?: number | null;
};
export type PeerReadiness = {
  agents: Array<PeerRunner>;
  capacity?: PeerCapacity | null;
  models: Record<string, Array<string>>;
  node_id: string;
  projects: Array<PeerSharedProject>;
  results: boolean;
  runs: Array<PeerRun>;
  status: string;
};
export type PeerReadinessView = {
  peers: Array<PeerReadiness>;
  schema_version: number;
};
export type PeerRun = {
  id: string;
  model: string;
  parent_thread_id: string;
  provider: string;
  state: string;
  updated_at: string;
};
export type PeerRunner = {
  models: Array<string>;
  provider: string;
};
export type PeerSharedProject = {
  id: string;
  name: string;
  repo_tag: string;
};
export type PeerVerifyMode = "observe" | "require";
