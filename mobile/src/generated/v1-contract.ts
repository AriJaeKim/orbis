// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type * as Memory from "./v1-project-memory";
import type * as Delegation from "./v1-delegation";
export type ActionsMode = "off" | "backlog" | "review";
export type ApprovalDecision = "approve" | "reject" | "expire";
export type ApprovalsResponse = {
  count: number;
  ok: boolean;
  pending: Array<PendingApproval>;
  schema_version: number;
};
export type AuthInitRequest = {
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
};
export type AuthorProvider = Delegation.AuthorProvider;
export type BacklogCounts = {
  by_priority: Record<string, number>;
  by_status: Record<string, number>;
  total: number;
};
export type BacklogEntry = {
  branch?: string | null;
  head_sha?: string | null;
  notes?: string | null;
  owner?: string | null;
  pr_number?: number | null;
  priority?: string | null;
  repo: string;
  source?: string | null;
  status?: string | null;
  title: string;
  worktree?: string | null;
};
export type BacklogItem = {
  branch?: string | null;
  created_at: string;
  head_sha?: string | null;
  id: string;
  notes?: string | null;
  owner?: string | null;
  pr_number?: number | null;
  priority?: string | null;
  repo: string;
  source?: string | null;
  status?: string | null;
  terminal_receipt_json?: unknown;
  title: string;
  updated_at: string;
  worktree?: string | null;
};
export type BacklogMutationResponse = {
  backlogged?: boolean | null;
  id: string;
  item?: BacklogItem | null;
  ok: boolean;
};
export type BacklogRequest = BacklogEntry | {
  action: string;
  id: string;
};
export type BacklogResponse = {
  counts: BacklogCounts;
  items: Array<BacklogItem>;
};
export type CapabilityGrant = Delegation.CapabilityGrant;
export type CheckStatus = Delegation.CheckStatus;
export type CoreMode = "bundled" | "custom";
export type CreateProjectMemory = Memory.CreateProjectMemory;
export type CreateScheduleRequest = {
  actions_mode?: ActionsMode;
  auto_retire?: boolean;
  backlog_repo?: string | null;
  cadence: ScheduleCadence;
  category?: ScheduleCategory | null;
  client_request_id?: string;
  compute?: Record<string, unknown> | null;
  core_id?: string | null;
  execution_mode?: ExecutionMode;
  max_iterations?: number | null;
  model?: string | null;
  name: string;
  prompt: string;
  provider?: string | null;
  reasoning_effort?: string | null;
  route?: RunRoute;
  status?: InitialScheduleStatus | null;
  target_thread_id?: string | null;
  timezone?: string | null;
  use_schedule_provider?: boolean;
};
export type CustomCorePatch = {
  endpoint?: string;
  mode: CoreMode;
};
export type DecisionInput = {
  actor: string;
  attemptId: string;
  decision: ApprovalDecision;
  note?: string | null;
  revision: string;
};
export type DecisionResponse = {
  attemptId: string;
  decision: ApprovalDecision;
  id: string;
  ok: boolean;
  revision: string;
  schema_version: number;
  status: string;
};
export type Delegate = Delegation.Delegate;
export type DelegateRequest = Delegation.DelegateRequest;
export type DelegateResponse = Delegation.DelegateResponse;
export type DelegatesResponse = Delegation.DelegatesResponse;
export type DispatchTaskKind = Delegation.DispatchTaskKind;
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
  slot_refill: SlotRefill;
  tailscale_enabled: boolean;
  tailscale_hosts: string;
};
export type ErrorDetail = {
  code: string;
  message?: string | null;
};
export type ErrorEnvelope = {
  error: ErrorDetail;
  retry_after_seconds?: number | null;
  schema_version: number;
};
export type ExecutionMode = "console" | "delegate" | "direct";
export type ExecutionRole = Delegation.ExecutionRole;
export type ExperienceLevel = "default" | "vibe" | "engineer" | "complex";
export type HealthResponse = {
  environment: string;
  ok: boolean;
  schema_version: number;
  service: string;
  version: string;
};
export type InitialScheduleStatus = "active" | "paused";
export type LoginRequest = {
  password: string;
  stay_logged_in?: boolean;
  username: string;
};
export type LoopCatalogResponse = {
  calibration: unknown;
  groups: LoopGroups;
  loops: Array<LoopEntry>;
  scheduler: Scheduler;
  schema_version: number;
  updated_at_ms: number;
};
export type LoopCategory = "improvement" | "autopilot";
export type LoopEdit = {
  actions_mode?: ActionsMode;
  cadence?: string | null;
  category?: LoopCategory;
  compute?: Record<string, unknown> | null;
  enabled?: boolean;
  id: string;
  name?: string;
  prompt?: string;
  provider?: string | null;
} & (
  { "actions_mode": ActionsMode }
  | { "cadence": string | null }
  | { "category": LoopCategory }
  | { "compute": Record<string, unknown> | null }
  | { "enabled": boolean }
  | { "name": string }
  | { "prompt": string }
  | { "provider": string | null }
);
export type LoopEntry = {
  cadence: string;
  category: string;
  effective_active: boolean;
  enabled: boolean;
  id: string;
  name: string;
  opted_in: boolean;
  prompt: string;
  provider: string;
  updated_at_ms: number;
  [key: string]: unknown;
};
export type LoopGroups = {
  autopilot: Array<LoopEntry>;
  improvement: Array<LoopEntry>;
};
export type LoopRequest = {
  id: string;
  run_now: true;
} | {
  id: string;
  reset: true;
} | LoopEdit;
export type LoopResponse = {
  id: string;
  occurrence_id: string;
  ok: boolean;
  queued: boolean;
  schema_version: number;
} | {
  groups: LoopGroups;
  loop: LoopEntry;
  ok: boolean;
  scheduler: Scheduler;
  schema_version: number;
  updated_at_ms: number;
};
export type PaceModel = {
  burn_mode: boolean;
  model: string;
  provider: string;
  tier: string;
};
export type PatchProjectMemory = Memory.PatchProjectMemory;
export type PeerReceipt = Delegation.PeerReceipt;
export type PendingApproval = {
  category: string;
  id: string;
  requested_at: string;
  requested_by: string;
  revision: string;
  risk: string;
  summary: string;
  title: string;
};
export type PermissionMode = Delegation.PermissionMode;
export type ProjectMemory = Memory.ProjectMemory;
export type ProjectMemoryDeleted = Memory.ProjectMemoryDeleted;
export type ProjectMemoryList = Memory.ProjectMemoryList;
export type ProjectMemoryResponse = Memory.ProjectMemoryResponse;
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
export type ReceiptCheck = Delegation.ReceiptCheck;
export type ReceiptStatus = Delegation.ReceiptStatus;
export type ResultReceipt = Delegation.ResultReceipt;
export type RiskLevel = Delegation.RiskLevel;
export type RunRoute = "thread" | "work_thread" | "backlog";
export type SafetyGuardrailsPatch = {
  claude_ml_context_isolation?: boolean;
  commit_reveal_blind_review_receipts?: boolean;
  mutation_and_drift_canaries?: boolean;
  protected_path_overlay_and_diff_gate?: boolean;
  signed_junit_merge_receipts?: boolean;
};
export type Schedule = {
  cadence: ScheduleCadence;
  category: ScheduleCategory;
  created_at_ms: number;
  execution_mode: ExecutionMode;
  id: string;
  model?: string | null;
  name: string;
  next_run_at_ms?: number | null;
  prompt?: string | null;
  prompt_len?: number | null;
  prompt_preview?: string | null;
  provider?: string | null;
  run_count: number;
  status: ScheduleStatus;
  [key: string]: unknown;
};
export type ScheduleCadence = {
  interval_secs: number;
  kind: "interval";
} | {
  expression: string;
  kind: "cron";
};
export type ScheduleCategory = "autopilot" | "custom_loop_improvement" | "custom_loop_autopilot" | "model_calibration" | "custom";
export type ScheduleCounts = {
  active: number;
  completed: number;
  paused: number;
  total: number;
};
export type ScheduleResponse = {
  schedule: Schedule;
  schema_version: number;
};
export type ScheduleStatus = "active" | "paused" | "completed";
export type Scheduler = {
  degraded: boolean;
  executes: boolean;
  last_tick?: unknown;
  mode: string;
  reason?: string | null;
};
export type SchedulesResponse = {
  compact?: boolean | null;
  counts: ScheduleCounts;
  scheduler: Scheduler;
  schedules: Array<Schedule>;
  schema_version: number;
};
export type ScopeSize = Delegation.ScopeSize;
export type SessionResponse = {
  authenticated: boolean;
};
export type SlotRefill = {
  enabled: boolean;
  max_active_streams?: number | null;
  max_ram_pct?: number | null;
  min_active_streams: number;
};
export type StatusResponse = {
  environment: string;
  schema_version: number;
  status?: StatusSnapshot | null;
};
export type StatusSnapshot = {
  level?: string | null;
  pace_line?: string | null;
  session_pct?: number | null;
  snapshot_at?: string | null;
  updated_at?: string | null;
  weekly_pct?: number | null;
  [key: string]: unknown;
};
export type TaskBudget = Delegation.TaskBudget;
export type TaskConstraints = Delegation.TaskConstraints;
export type TaskIsolation = Delegation.TaskIsolation;
export type TaskKind = Delegation.TaskKind;
export type TaskPacket = Delegation.TaskPacket;
export type TaskScope = Delegation.TaskScope;
export type TlsMode = "hybrid_preferred" | "hybrid_required" | "standard";
export type TogglePatch = {
  ad_hoc_mode?: boolean | null;
  air_gap_mode?: boolean;
  auto_clear?: boolean | null;
  auto_delegation?: unknown;
  auto_dispatch_feature_requests?: boolean | null;
  auto_restore?: boolean | null;
  auto_routing_rules?: Array<Record<string, unknown>>;
  build_tempo?: string | null;
  burn_mode?: Record<string, boolean> | null;
  burn_mode_models?: Record<string, boolean | null> | null;
  custom_core?: CustomCorePatch;
  default_schedule_model?: string | null;
  default_schedule_provider?: string | null;
  engine_settings?: EngineSettings | null;
  experience_level?: ExperienceLevel;
  fleet_sharing?: unknown;
  gate_queue_enabled?: boolean | null;
  maximize_usage?: unknown;
  multi_family_approval?: unknown;
  pace_goal?: unknown;
  pq_tls?: TlsMode;
  prefer_local_colab_mesh_delegates?: boolean | null;
  provider_granularity?: Record<string, Record<string, unknown> | null>;
  provider_pacing?: unknown;
  providers?: Record<string, ProviderSettings | null> | null;
  quick_connect?: Record<string, boolean>;
  safety_guardrails?: SafetyGuardrailsPatch;
  share_tailscale_local_llms?: boolean | null;
  token_cache_economics_enabled?: boolean | null;
};
export type ToggleSettings = {
  ad_hoc_mode: boolean;
  air_gap_mode: boolean;
  auto_clear: boolean;
  auto_restore: boolean;
  engine_settings?: EngineSettings | null;
  gate_queue_enabled: boolean;
  pq_tls: string;
  providers: Record<string, ProviderSettings>;
  schema_version: number;
  token_cache_economics_enabled: boolean;
  [key: string]: unknown;
};
export type TogglesResponse = {
  auto_routing_models: Record<string, Array<string>>;
  ok?: boolean | null;
  pace_models?: Array<PaceModel> | null;
  provider_pacing: Record<string, unknown>;
  schema_version: number;
  tls_group?: string | null;
  toggles: ToggleSettings;
};

export type V1Requests = {
  postApprovalsIdDecide: DecisionInput;
  postAuthInit: AuthInitRequest;
  postAuthLogin: LoginRequest;
  postBacklog: BacklogRequest;
  postDelegates: DelegateRequest;
  postLoopsToggle: LoopRequest;
  postProjectsProjectIdMemory: CreateProjectMemory;
  patchProjectsProjectIdMemoryId: PatchProjectMemory;
  postSchedules: CreateScheduleRequest;
  patchToggles: TogglePatch;
  postToggles: TogglePatch;
};

export type V1Responses = {
  getApprovals: ApprovalsResponse;
  postApprovalsIdDecide: DecisionResponse;
  postAuthInit: AuthInitResponse;
  postAuthLogin: SessionResponse;
  postAuthLogout: SessionResponse;
  getAuthStatus: AuthStatus;
  getBacklog: BacklogResponse;
  postBacklog: BacklogMutationResponse;
  getDelegates: DelegatesResponse;
  postDelegates: DelegateResponse;
  getHealth: HealthResponse;
  getLoopsCatalog: LoopCatalogResponse;
  postLoopsToggle: LoopResponse;
  getProjectsProjectIdMemory: ProjectMemoryList;
  postProjectsProjectIdMemory: ProjectMemoryResponse;
  deleteProjectsProjectIdMemoryId: ProjectMemoryDeleted;
  patchProjectsProjectIdMemoryId: ProjectMemoryResponse;
  getProviders: ProvidersResponse;
  getProvidersAuth: ProviderAuthResponse;
  getReady: ReadyResponse;
  getSchedules: SchedulesResponse;
  postSchedules: ScheduleResponse;
  getStatus: StatusResponse;
  getToggles: TogglesResponse;
  patchToggles: TogglesResponse;
  postToggles: TogglesResponse;
};
