// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type AuthInitRequest = {
  confirmation_code: string;
  password: string;
  username: string;
};
export type AuthInitResponse = {
  enabled: boolean;
  recovery_codes: Array<string>;
};
export type AuthStatus = {
  authenticated: boolean;
  enabled: boolean;
  lockout_remaining_s: number;
  owner_confirmation_available?: boolean;
};
export type BinaryDiagnostic = {
  clean?: boolean | null;
  commit_sha?: string | null;
  exists?: boolean | null;
  name: string;
  path?: string | null;
  running_commit_sha?: string | null;
  running_from_path?: boolean | null;
  sha256?: string | null;
};
export type BinaryDiagnostics = {
  all_match: boolean;
  binaries: Array<BinaryDiagnostic>;
  schema_version: number;
};
export type ClientHealth = {
  checked: number;
  client: string;
  error?: string | null;
  exists: boolean;
  file: string;
  findings: number;
  scope: Scope;
  status: Health;
};
export type DoctorAuditChain = {
  estop: string;
  operator: string;
};
export type DoctorCli = {
  id: string;
  label: string;
  status: string;
};
export type DoctorDaemon = {
  environment: string;
  snapshot: string;
  started_at_ms?: number | null;
  status: string;
  version: string;
};
export type DoctorResource = {
  available_bytes?: number | null;
  level: string;
  status: string;
  total_bytes?: number | null;
  used_percent?: number | null;
};
export type DoctorResponse = {
  audit_chain: DoctorAuditChain;
  daemon: DoctorDaemon;
  disk: DoctorResource;
  memory: DoctorResource;
  os: string;
  provider_clis: Array<DoctorCli>;
  schema_version: number;
};
export type EfficiencyApply = {
  claude?: EfficiencyClaude;
  codex?: EfficiencyCodex;
  dry_run: boolean;
  providers: Array<EfficiencyProvider>;
};
export type EfficiencyChange = {
  backup_id?: string | null;
  diff: Array<EfficiencyDiff>;
  provider: EfficiencyProvider;
};
export type EfficiencyClaude = {
  auto_compact_window?: number;
  enable_tool_search?: boolean;
  max_mcp_output_tokens?: number;
};
export type EfficiencyCodex = {
  model_auto_compact_token_limit?: number;
  model_reasoning_effort?: EfficiencyEffort;
  tool_output_token_limit?: number;
};
export type EfficiencyDiff = {
  after: unknown;
  before: unknown;
  field: string;
};
export type EfficiencyDrift = "aligned" | "drifted" | "missing_file";
export type EfficiencyEffort = "low" | "medium" | "high" | "xhigh";
export type EfficiencyInspection = {
  backups: Array<string>;
  current: Record<string, unknown>;
  drift: EfficiencyDrift;
  error?: string | null;
  provider: EfficiencyProvider;
  recommended: Record<string, unknown>;
};
export type EfficiencyProvider = "claude" | "codex" | "gemini";
export type EfficiencyReport = {
  changes: Array<EfficiencyChange>;
  dry_run: boolean;
};
export type EfficiencyRestored = {
  backup_id: string;
  pre_rollback_backup_id: string;
  provider: EfficiencyProvider;
};
export type EfficiencyRollback = {
  backup_id?: string | null;
  provider: EfficiencyProvider;
};
export type EfficiencyStatus = {
  providers: Array<EfficiencyInspection>;
  rtk_available: boolean;
};
export type Finding = {
  client: string;
  event: string;
  field: string;
  file: string;
  group?: string | null;
  issue: Issue;
  path: string;
  repair_target?: string | null;
  scope: Scope;
};
export type Health = "healthy" | "degraded" | "broken";
export type HealthReport = {
  advisories: Array<Finding>;
  canonical_hooks_dir: string;
  canonical_hooks_dir_exists: boolean;
  clients: Array<ClientHealth>;
  commands_checked: number;
  findings: Array<Finding>;
  ok: boolean;
  schema_version: number;
  skill_dir: string;
  status: Health;
};
export type HealthResponse = {
  environment: string;
  ok: boolean;
  schema_version: number;
  service: string;
  version: string;
};
export type HookRepairRequest = {
  apply?: boolean;
};
export type Issue = "ephemeral_worktree" | "outside_canonical" | "missing";
export type LoginRequest = {
  password: string;
  stay_logged_in?: boolean;
  username: string;
};
export type PaceModel = {
  burn_mode: boolean;
  model: string;
  provider: string;
  tier: string;
};
export type PairingApproveRequest = {
  grant_id: string;
  remember?: boolean | null;
};
export type PairingApproved = {
  expires_at?: number | null;
  origin: string;
  remembered: boolean;
  session_id: string;
  token: string;
};
export type PairingBeginRequest = {
  origin: string;
  remember?: boolean;
};
export type PairingDevice = {
  created_at: number;
  device_id: string;
  expires_at: number;
  fixed_expiry?: boolean;
  last_used_at: number;
  name: string;
};
export type PairingDeviceIssued = {
  device: PairingDevice;
  token: string;
};
export type PairingDeviceRequest = {
  client_id: string;
  name: string;
};
export type PairingDisconnectRequest = {
  session_id?: string | null;
};
export type PairingDisconnected = {
  disconnected: boolean;
};
export type PairingGrant = {
  expires_at: number;
  grant_id: string;
  origin: string;
  remember: boolean;
};
export type PairingSession = {
  created_at: number;
  expires_at?: number | null;
  origin: string;
  remembered: boolean;
  session_id: string;
};
export type PairingSessions = {
  devices?: Array<PairingDevice>;
  pending: Array<PairingGrant>;
  sessions: Array<PairingSession>;
};
export type Provider = {
  auth_mode?: string | null;
  display_name?: string | null;
  enabled?: boolean | null;
  [key: string]: unknown;
};
export type ProviderAuth = {
  auth_method?: string | null;
  auth_ready: boolean;
  authenticated?: boolean | null;
  enabled: boolean;
  endpoint?: string | null;
  installed?: boolean | null;
  status: string;
};
export type ProviderAuthResponse = {
  ok: boolean;
  providers: Record<string, ProviderAuth>;
  schema_version: number;
};
export type ProviderPacingMode = "auto" | "normal" | "catch_up" | "slow" | "burn" | "hold" | "never_hold" | "never_hold_slow" | "never_hold_auto";
export type ProviderPacingRequest = {
  mode: ProviderPacingMode;
  provider_id: string;
};
export type ProviderPacingResponse = {
  provider_pacing_modes: Record<string, string>;
};
export type ProviderRegistry = {
  anthropic?: Provider | null;
  antigravity?: Provider | null;
  claude?: Provider | null;
  codex?: Provider | null;
  gemini?: Provider | null;
  openai?: Provider | null;
  [key: string]: unknown;
};
export type ProviderSettings = {
  always_active?: boolean | null;
  burn_mode?: boolean | null;
  daily_cu_cap?: number | null;
  step_down_enabled?: boolean | null;
};
export type ProvidersResponse = {
  providers: ProviderRegistry;
  schema_version: number;
};
export type ReadyResponse = {
  max_snapshot_age_s: number;
  ready: boolean;
  ready_reason: string;
  schema_version: number;
  snapshot_age_s?: number | null;
};
export type RepairChange = {
  client: string;
  event: string;
  field: string;
  file: string;
  from: string;
  group?: string | null;
  to: string;
};
export type RepairError = {
  error: string;
  file: string;
};
export type RepairReport = {
  applied: boolean;
  backups: Array<string>;
  changes: Array<RepairChange>;
  errors: Array<RepairError>;
  files_changed: number;
  health: HealthReport;
  unrepairable: Array<Unrepairable>;
};
export type Scope = "host" | "t3_provider";
export type SessionResponse = {
  authenticated: boolean;
};
export type Unrepairable = {
  client: string;
  event: string;
  field: string;
  file: string;
  group?: string | null;
  issues: Array<Issue>;
  path: string;
  reason: string;
};
export type HygieneV1Requests = {
  patchHygieneConfig: {
  enabled?: boolean;
  excluded_dirs?: Array<string>;
  interval_minutes?: number;
  low_disk_target_min_age_minutes?: number;
  min_free_gb?: number;
  roots?: Array<string>;
  target_min_age_minutes?: number;
  worktree_min_age_minutes?: number;
};
  postHygieneRun: {
  dry_run: boolean;
  reason: string;
  scope: "all" | "worktrees" | "targets";
};
};
export type HygieneV1Responses = {
  patchHygieneConfig: {
  enabled?: boolean;
  excluded_dirs?: Array<string>;
  interval_minutes?: number;
  low_disk_target_min_age_minutes?: number;
  min_free_gb?: number;
  roots?: Array<string>;
  target_min_age_minutes?: number;
  worktree_min_age_minutes?: number;
};
  postHygieneRun: {
  accepted: true;
  dry_run: boolean;
  reason: string;
  run_id: string;
  status_url: string;
};
  getHygieneStatus: {
  config?: {
  enabled?: boolean;
  excluded_dirs?: Array<string>;
  interval_minutes?: number;
  low_disk_target_min_age_minutes?: number;
  min_free_gb?: number;
  roots?: Array<string>;
  target_min_age_minutes?: number;
  worktree_min_age_minutes?: number;
};
  disk_free_gb?: number | null;
  estop?: boolean;
  last_report?: {
  after_free_bytes?: number | null;
  before_free_bytes?: number | null;
  budget_exhausted?: boolean;
  candidates?: Array<string>;
  child_cursors?: Record<string, string>;
  dry_run?: boolean;
  error?: Record<string, unknown> | null;
  finished_at?: number;
  last_attempt?: number | null;
  last_full_sweep?: number | null;
  next_root?: number | null;
  partially_removed?: Array<{
  path?: string;
  reason?: string;
}>;
  reason?: string;
  reclaimed_bytes?: number;
  removed_targets?: Array<string>;
  removed_worktrees?: Array<string>;
  run_id?: string;
  skipped?: Array<{
  path?: string;
  reason?: string;
}>;
} | null;
  next_scheduled_sweep?: number | null;
  root_errors?: Array<{
  path?: string;
  reason?: string;
}>;
};
};

type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function onboardingClient(V1_ROUTES: typeof import("./v1-client").V1_ROUTES) {
  return {
    async postAuthInit<T>(request: Request<"POST", typeof V1_ROUTES.postAuthInit, T>) {
      return request("POST", V1_ROUTES.postAuthInit); },
    async postAuthLogin<T>(request: Request<"POST", typeof V1_ROUTES.postAuthLogin, T>) {
      return request("POST", V1_ROUTES.postAuthLogin); },
    async postAuthLogout<T>(request: Request<"POST", typeof V1_ROUTES.postAuthLogout, T>) {
      return request("POST", V1_ROUTES.postAuthLogout); },
    async getAuthStatus<T>(request: Request<"GET", typeof V1_ROUTES.getAuthStatus, T>) {
      return request("GET", V1_ROUTES.getAuthStatus); },
    async getCutoverReadiness<T>(request: Request<"GET", typeof V1_ROUTES.getCutoverReadiness, T>) {
      return request("GET", V1_ROUTES.getCutoverReadiness); },
    async getDoctor<T>(request: Request<"GET", typeof V1_ROUTES.getDoctor, T>) {
      return request("GET", V1_ROUTES.getDoctor); },
    async deleteEstop<T>(request: Request<"DELETE", typeof V1_ROUTES.deleteEstop, T>) {
      return request("DELETE", V1_ROUTES.deleteEstop); },
    async getEstop<T>(request: Request<"GET", typeof V1_ROUTES.getEstop, T>) {
      return request("GET", V1_ROUTES.getEstop); },
    async postEstop<T>(request: Request<"POST", typeof V1_ROUTES.postEstop, T>) {
      return request("POST", V1_ROUTES.postEstop); },
    async getHooksHealth<T>(request: Request<"GET", typeof V1_ROUTES.getHooksHealth, T>) {
      return request("GET", V1_ROUTES.getHooksHealth); },
    async postHooksRepair<T>(request: Request<"POST", typeof V1_ROUTES.postHooksRepair, T>) {
      return request("POST", V1_ROUTES.postHooksRepair); },
    async getHooksWriteScan<T>(request: Request<"GET", typeof V1_ROUTES.getHooksWriteScan, T>) {
      return request("GET", V1_ROUTES.getHooksWriteScan); },
    async putHooksWriteScan<T>(request: Request<"PUT", typeof V1_ROUTES.putHooksWriteScan, T>) {
      return request("PUT", V1_ROUTES.putHooksWriteScan); },
    async patchHygieneConfig<T>(request: Request<"PATCH", typeof V1_ROUTES.patchHygieneConfig, T>) {
      return request("PATCH", V1_ROUTES.patchHygieneConfig); },
    async postHygieneRun<T>(request: Request<"POST", typeof V1_ROUTES.postHygieneRun, T>) {
      return request("POST", V1_ROUTES.postHygieneRun); },
    async getHygieneStatus<T>(request: Request<"GET", typeof V1_ROUTES.getHygieneStatus, T>) {
      return request("GET", V1_ROUTES.getHygieneStatus); },
    async postPairingApprove<T>(request: Request<"POST", typeof V1_ROUTES.postPairingApprove, T>) {
      return request("POST", V1_ROUTES.postPairingApprove); },
    async postPairingBegin<T>(request: Request<"POST", typeof V1_ROUTES.postPairingBegin, T>) {
      return request("POST", V1_ROUTES.postPairingBegin); },
    async postPairingDevice<T>(request: Request<"POST", typeof V1_ROUTES.postPairingDevice, T>) {
      return request("POST", V1_ROUTES.postPairingDevice); },
    async postPairingDisconnect<T>(request: Request<"POST", typeof V1_ROUTES.postPairingDisconnect, T>) {
      return request("POST", V1_ROUTES.postPairingDisconnect); },
    async getPairingSessions<T>(request: Request<"GET", typeof V1_ROUTES.getPairingSessions, T>) {
      return request("GET", V1_ROUTES.getPairingSessions); },
    async postPeersEstop<T>(request: Request<"POST", typeof V1_ROUTES.postPeersEstop, T>) {
      return request("POST", V1_ROUTES.postPeersEstop); },
    async getPeersIdentity<T>(request: Request<"GET", typeof V1_ROUTES.getPeersIdentity, T>) {
      return request("GET", V1_ROUTES.getPeersIdentity); },
    async postPeersIdentityHost<T>(request: Request<"POST", typeof V1_ROUTES.postPeersIdentityHost, T>) {
      return request("POST", V1_ROUTES.postPeersIdentityHost); },
    async postPeersIdentityPin<T>(request: Request<"POST", typeof V1_ROUTES.postPeersIdentityPin, T>) {
      return request("POST", V1_ROUTES.postPeersIdentityPin); },
    async postPeersIdentityRevoke<T>(request: Request<"POST", typeof V1_ROUTES.postPeersIdentityRevoke, T>) {
      return request("POST", V1_ROUTES.postPeersIdentityRevoke); },
    async postPeersIdentityRotate<T>(request: Request<"POST", typeof V1_ROUTES.postPeersIdentityRotate, T>) {
      return request("POST", V1_ROUTES.postPeersIdentityRotate); },
    async getStandaloneCutover<T>(request: Request<"GET", typeof V1_ROUTES.getStandaloneCutover, T>) {
      return request("GET", V1_ROUTES.getStandaloneCutover); },
    async postTokenEfficiencyApply<T>(request: Request<"POST", typeof V1_ROUTES.postTokenEfficiencyApply, T>) {
      return request("POST", V1_ROUTES.postTokenEfficiencyApply); },
    async postTokenEfficiencyRollback<T>(request: Request<"POST", typeof V1_ROUTES.postTokenEfficiencyRollback, T>) {
      return request("POST", V1_ROUTES.postTokenEfficiencyRollback); },
    async getTokenEfficiencyStatus<T>(request: Request<"GET", typeof V1_ROUTES.getTokenEfficiencyStatus, T>) {
      return request("GET", V1_ROUTES.getTokenEfficiencyStatus); },
    async postUpdaterCheck<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterCheck, T>) {
      return request("POST", V1_ROUTES.postUpdaterCheck); },
    async postUpdaterRemove<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterRemove, T>) {
      return request("POST", V1_ROUTES.postUpdaterRemove); },
    async postUpdaterRestartCancel<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterRestartCancel, T>) {
      return request("POST", V1_ROUTES.postUpdaterRestartCancel); },
    async postUpdaterRestartForce<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterRestartForce, T>) {
      return request("POST", V1_ROUTES.postUpdaterRestartForce); },
    async postUpdaterRestartWhenIdle<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterRestartWhenIdle, T>) {
      return request("POST", V1_ROUTES.postUpdaterRestartWhenIdle); },
    async postUpdaterRestore<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterRestore, T>) {
      return request("POST", V1_ROUTES.postUpdaterRestore); },
    async getUpdaterStatus<T>(request: Request<"GET", typeof V1_ROUTES.getUpdaterStatus, T>) {
      return request("GET", V1_ROUTES.getUpdaterStatus); },
  };
}
