// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type * as Memory from "./v1-project-memory";
import type * as Delegation from "./v1-delegation";
import type * as Work from "./v1-work";
import type * as Onboarding from "./v1-onboarding";
import type * as Approvals from "./v1-approvals";
import type * as Threads from "./v1-threads";
export type ActionsMode = Work.ActionsMode;
export type AdHocStatus = Work.AdHocStatus;
export type AdHocThreadRecord = Work.AdHocThreadRecord;
export type ApprovalDecision = Approvals.ApprovalDecision;
export type ApprovalsResponse = Approvals.ApprovalsResponse;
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
export type BacklogClosed = Work.BacklogClosed;
export type BacklogCounts = Work.BacklogCounts;
export type BacklogEntry = Work.BacklogEntry;
export type BacklogItem = Work.BacklogItem;
export type BacklogMutationResponse = Work.BacklogMutationResponse;
export type BacklogRequest = Work.BacklogRequest;
export type BacklogResponse = Work.BacklogResponse;
export type CapabilityGrant = Delegation.CapabilityGrant;
export type CheckStatus = Delegation.CheckStatus;
export type CloseBacklogRequest = Work.CloseBacklogRequest;
export type CloseStatus = Work.CloseStatus;
export type CoreMode = "bundled" | "custom";
export type CreateProjectMemory = Memory.CreateProjectMemory;
export type CreateScheduleRequest = Work.CreateScheduleRequest;
export type CustomCorePatch = {
  endpoint?: string;
  mode: CoreMode;
};
export type DecisionInput = Approvals.DecisionInput;
export type DecisionResponse = Approvals.DecisionResponse;
export type Delegate = Delegation.Delegate;
export type DelegateRequest = Delegation.DelegateRequest;
export type DelegateResponse = Delegation.DelegateResponse;
export type DelegateRouting = Delegation.DelegateRouting;
export type DelegatesResponse = Delegation.DelegatesResponse;
export type DependencyKind = Threads.DependencyKind;
export type DependencyStatus = Threads.DependencyStatus;
export type DispatchTaskKind = Delegation.DispatchTaskKind;
export type DoctorCli = Onboarding.DoctorCli;
export type DoctorDaemon = Onboarding.DoctorDaemon;
export type DoctorResource = Onboarding.DoctorResource;
export type DoctorResponse = Onboarding.DoctorResponse;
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
export type ExecutionMode = Work.ExecutionMode;
export type ExecutionRole = Delegation.ExecutionRole;
export type ExperienceLevel = "default" | "vibe" | "engineer" | "complex";
export type HealthResponse = {
  environment: string;
  ok: boolean;
  schema_version: number;
  service: string;
  version: string;
};
export type InitialScheduleStatus = Work.InitialScheduleStatus;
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
export type PairingApproveRequest = Onboarding.PairingApproveRequest;
export type PairingApproved = Onboarding.PairingApproved;
export type PairingBeginRequest = Onboarding.PairingBeginRequest;
export type PairingDisconnectRequest = Onboarding.PairingDisconnectRequest;
export type PairingDisconnected = Onboarding.PairingDisconnected;
export type PairingGrant = Onboarding.PairingGrant;
export type PairingSession = Onboarding.PairingSession;
export type PairingSessions = Onboarding.PairingSessions;
export type PatchProjectMemory = Memory.PatchProjectMemory;
export type PeerReceipt = Delegation.PeerReceipt;
export type PendingApproval = Approvals.PendingApproval;
export type PermissionMode = Delegation.PermissionMode;
export type ProjectMemory = Memory.ProjectMemory;
export type ProjectMemoryDeleted = Memory.ProjectMemoryDeleted;
export type ProjectMemoryList = Memory.ProjectMemoryList;
export type ProjectMemoryResponse = Memory.ProjectMemoryResponse;
export type PromptRequest = Work.PromptRequest;
export type PromptResponse = Work.PromptResponse;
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
export type ProviderPacingMode = "auto" | "normal" | "catch_up" | "slow" | "burn" | "hold" | "never_hold" | "never_hold_slow";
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
export type RagEngineConfig = Work.RagEngineConfig;
export type RagEngineOption = Work.RagEngineOption;
export type RagEngineResponse = Work.RagEngineResponse;
export type RagEngineType = Work.RagEngineType;
export type RagEngineUpdate = Work.RagEngineUpdate;
export type RagEngineUpdated = Work.RagEngineUpdated;
export type ReadyResponse = {
  max_snapshot_age_s: number;
  ready: boolean;
  ready_reason: string;
  schema_version: number;
  snapshot_age_s?: number | null;
};
export type ReceiptCheck = Delegation.ReceiptCheck;
export type ReceiptKind = Work.ReceiptKind;
export type ReceiptStatus = Delegation.ReceiptStatus;
export type ResultReceipt = Delegation.ResultReceipt;
export type RiskLevel = Delegation.RiskLevel;
export type RunRoute = Work.RunRoute;
export type RunScheduleRequest = Work.RunScheduleRequest;
export type RuntimeRequestCancel = Approvals.RuntimeRequestCancel;
export type RuntimeRequestConsume = Approvals.RuntimeRequestConsume;
export type RuntimeRequestInput = Approvals.RuntimeRequestInput;
export type RuntimeRequestKind = Approvals.RuntimeRequestKind;
export type RuntimeRequestResponse = Approvals.RuntimeRequestResponse;
export type RuntimeRequestsResponse = Approvals.RuntimeRequestsResponse;
export type SafetyGuardrailsPatch = {
  claude_ml_context_isolation?: boolean;
  commit_reveal_blind_review_receipts?: boolean;
  mutation_and_drift_canaries?: boolean;
  protected_path_overlay_and_diff_gate?: boolean;
  signed_junit_merge_receipts?: boolean;
};
export type Schedule = Work.Schedule;
export type ScheduleCadence = Work.ScheduleCadence;
export type ScheduleCategory = Work.ScheduleCategory;
export type ScheduleCounts = Work.ScheduleCounts;
export type ScheduleQueued = Work.ScheduleQueued;
export type ScheduleResponse = Work.ScheduleResponse;
export type ScheduleStatus = Work.ScheduleStatus;
export type Scheduler = Work.Scheduler;
export type SchedulesResponse = Work.SchedulesResponse;
export type ScopeSize = Delegation.ScopeSize;
export type SessionResponse = {
  authenticated: boolean;
};
export type SettlementState = Threads.SettlementState;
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
export type T3Accepted = Threads.T3Accepted;
export type T3Attachment = Threads.T3Attachment;
export type T3CreateRequest = Threads.T3CreateRequest;
export type T3DetachedSummary = Threads.T3DetachedSummary;
export type T3Message = Threads.T3Message;
export type T3Output = Threads.T3Output;
export type T3OutputsResponse = Threads.T3OutputsResponse;
export type T3RecentOutput = Threads.T3RecentOutput;
export type T3SendRequest = Threads.T3SendRequest;
export type T3Subagent = Threads.T3Subagent;
export type T3ThreadResponse = Threads.T3ThreadResponse;
export type T3ThreadSummary = Threads.T3ThreadSummary;
export type T3ThreadsResponse = Threads.T3ThreadsResponse;
export type T3Timestamp = Threads.T3Timestamp;
export type T3Trace = Threads.T3Trace;
export type TaskBudget = Delegation.TaskBudget;
export type TaskConstraints = Delegation.TaskConstraints;
export type TaskIsolation = Delegation.TaskIsolation;
export type TaskKind = Delegation.TaskKind;
export type TaskPacket = Delegation.TaskPacket;
export type TaskScope = Delegation.TaskScope;
export type TerminalReceipt = Work.TerminalReceipt;
export type ThreadAppendRequest = Threads.ThreadAppendRequest;
export type ThreadAppendResponse = Threads.ThreadAppendResponse;
export type ThreadAssistantTrace = Threads.ThreadAssistantTrace;
export type ThreadClearEvent = Work.ThreadClearEvent;
export type ThreadDeleted = Work.ThreadDeleted;
export type ThreadInterruptRequest = Threads.ThreadInterruptRequest;
export type ThreadInterruptResponse = Threads.ThreadInterruptResponse;
export type ThreadListChild = Threads.ThreadListChild;
export type ThreadListResponse = Threads.ThreadListResponse;
export type ThreadMessage = Work.ThreadMessage;
export type ThreadMetadata = Work.ThreadMetadata;
export type ThreadOutputMessage = Threads.ThreadOutputMessage;
export type ThreadOutputResponse = Threads.ThreadOutputResponse;
export type ThreadPatch = Work.ThreadPatch;
export type ThreadPatched = Work.ThreadPatched;
export type ThreadRagHit = Work.ThreadRagHit;
export type ThreadRagQuery = Work.ThreadRagQuery;
export type ThreadRagSearchResult = Work.ThreadRagSearchResult;
export type ThreadReceipt = Threads.ThreadReceipt;
export type ThreadRecord = Work.ThreadRecord;
export type ThreadResponse = Work.ThreadResponse;
export type ThreadSummary = Threads.ThreadSummary;
export type ThreadToolResult = Threads.ThreadToolResult;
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
  oss_reuse_check?: boolean;
  oss_reuse_licenses?: Array<string>;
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
  oss_reuse_check?: boolean;
  oss_reuse_licenses?: Array<string>;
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
export type TurnDependency = Threads.TurnDependency;
export type TurnEvent = Threads.TurnEvent;
export type TurnEventKind = Threads.TurnEventKind;
export type TurnEventPayload = Threads.TurnEventPayload;
export type TurnEventsResponse = Threads.TurnEventsResponse;
export type TurnSettlementResponse = Threads.TurnSettlementResponse;

export type V1Requests = {
  postApprovalsIdDecide: DecisionInput;
  postAuthInit: AuthInitRequest;
  postAuthLogin: LoginRequest;
  postBacklog: BacklogRequest;
  postBacklogIdClose: CloseBacklogRequest;
  postDelegates: DelegateRequest;
  postIntegrationsT3Threads: T3CreateRequest;
  postIntegrationsT3ThreadsIdSend: T3SendRequest;
  postLoopsToggle: LoopRequest;
  postPairingApprove: PairingApproveRequest;
  postPairingBegin: PairingBeginRequest;
  postPairingDisconnect: PairingDisconnectRequest;
  postProjectsProjectIdMemory: CreateProjectMemory;
  patchProjectsProjectIdMemoryId: PatchProjectMemory;
  postPrompt: PromptRequest;
  postProvidersPacingMode: ProviderPacingRequest;
  postRagEngine: RagEngineUpdate;
  postRagThreadsSearch: ThreadRagQuery;
  postRuntimeRequests: RuntimeRequestInput;
  postRuntimeRequestsIdCancel: RuntimeRequestCancel;
  postRuntimeRequestsIdConsume: RuntimeRequestConsume;
  postSchedules: CreateScheduleRequest;
  postSchedulesIdRun: RunScheduleRequest;
  patchThreadsId: ThreadPatch;
  postThreadsIdInterrupt: ThreadInterruptRequest;
  postThreadsIdMessages: ThreadAppendRequest;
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
  postBacklogIdClose: BacklogClosed;
  getDelegates: DelegatesResponse;
  postDelegates: DelegateResponse;
  getDoctor: DoctorResponse;
  getHealth: HealthResponse;
  getIntegrationsT3AttachmentsId: Uint8Array;
  getIntegrationsT3Outputs: T3OutputsResponse;
  getIntegrationsT3Threads: T3ThreadsResponse;
  postIntegrationsT3Threads: T3Accepted;
  getIntegrationsT3ThreadsId: T3ThreadResponse;
  getIntegrationsT3ThreadsIdMessagesMessageId: T3Message;
  postIntegrationsT3ThreadsIdSend: T3Accepted;
  getLoopsCatalog: LoopCatalogResponse;
  postLoopsToggle: LoopResponse;
  getMediaLocal: Uint8Array;
  postPairingApprove: PairingApproved;
  postPairingBegin: PairingGrant;
  postPairingDisconnect: PairingDisconnected;
  getPairingSessions: PairingSessions;
  getProjectsProjectIdMemory: ProjectMemoryList;
  postProjectsProjectIdMemory: ProjectMemoryResponse;
  deleteProjectsProjectIdMemoryId: ProjectMemoryDeleted;
  patchProjectsProjectIdMemoryId: ProjectMemoryResponse;
  postPrompt: PromptResponse;
  getProviders: ProvidersResponse;
  getProvidersAuth: ProviderAuthResponse;
  postProvidersPacingMode: ProviderPacingResponse;
  getRagEngine: RagEngineResponse;
  postRagEngine: RagEngineUpdated;
  getRagThreadsSearch: ThreadRagSearchResult;
  postRagThreadsSearch: ThreadRagSearchResult;
  getReady: ReadyResponse;
  getRuntimeRequests: RuntimeRequestsResponse;
  postRuntimeRequests: RuntimeRequestResponse;
  postRuntimeRequestsIdCancel: RuntimeRequestResponse;
  postRuntimeRequestsIdConsume: RuntimeRequestResponse;
  getSchedules: SchedulesResponse;
  postSchedules: ScheduleResponse;
  postSchedulesIdRun: ScheduleQueued;
  getStatus: StatusResponse;
  getThreadOutput: ThreadOutputResponse;
  getThreads: ThreadListResponse;
  deleteThreadsId: ThreadDeleted;
  getThreadsId: ThreadResponse;
  patchThreadsId: ThreadPatched;
  postThreadsIdInterrupt: ThreadInterruptResponse;
  postThreadsIdMessages: ThreadAppendResponse;
  getToggles: TogglesResponse;
  patchToggles: TogglesResponse;
  postToggles: TogglesResponse;
  getTurnsEvents: TurnEventsResponse;
  getTurnsSettlement: TurnSettlementResponse;
};
