// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type {
  ApprovalDecision, ApprovalsResponse, DecisionInput, DecisionResponse, PendingApproval,
  RuntimeRequestCancel, RuntimeRequestConsume, RuntimeRequestInput, RuntimeRequestKind,
  RuntimeRequestResponse, RuntimeRequestsResponse
} from "./v1-approvals";
export type {
  ApprovalDecision, ApprovalsResponse, DecisionInput, DecisionResponse, PendingApproval,
  RuntimeRequestCancel, RuntimeRequestConsume, RuntimeRequestInput, RuntimeRequestKind,
  RuntimeRequestResponse, RuntimeRequestsResponse
};
import type {
  AuthorProvider, CapabilityGrant, CheckStatus, Delegate, DelegateRequest, DelegateResponse,
  DelegateRouting, DelegatesResponse, DispatchTaskKind, ExecutionRole, PeerReceipt, PermissionMode,
  ReceiptCheck, ReceiptStatus, ResultReceipt, RiskLevel, ScopeSize, TaskBudget, TaskConstraints,
  TaskIsolation, TaskKind, TaskPacket, TaskScope
} from "./v1-delegation";
export type {
  AuthorProvider, CapabilityGrant, CheckStatus, Delegate, DelegateRequest, DelegateResponse,
  DelegateRouting, DelegatesResponse, DispatchTaskKind, ExecutionRole, PeerReceipt, PermissionMode,
  ReceiptCheck, ReceiptStatus, ResultReceipt, RiskLevel, ScopeSize, TaskBudget, TaskConstraints,
  TaskIsolation, TaskKind, TaskPacket, TaskScope
};
import type {
  ThreadLifecycleCacheImpact, ThreadLifecycleCosts, ThreadLifecycleDecision,
  ThreadLifecycleEvaluation, ThreadLifecycleObservation
} from "./v1-lifecycle";
export type {
  ThreadLifecycleCacheImpact, ThreadLifecycleCosts, ThreadLifecycleDecision,
  ThreadLifecycleEvaluation, ThreadLifecycleObservation
};
import type {
  ClientHealth, DoctorCli, DoctorDaemon, DoctorResource, DoctorResponse, EfficiencyApply,
  EfficiencyChange, EfficiencyClaude, EfficiencyCodex, EfficiencyDiff, EfficiencyDrift,
  EfficiencyEffort, EfficiencyInspection, EfficiencyProvider, EfficiencyReport, EfficiencyRestored,
  EfficiencyRollback, EfficiencyStatus, Finding, Health, HealthReport, HookRepairRequest, Issue,
  PairingApproveRequest, PairingApproved, PairingBeginRequest, PairingDisconnectRequest,
  PairingDisconnected, PairingGrant, PairingSession, PairingSessions, RepairChange, RepairError,
  RepairReport, Scope, Unrepairable
} from "./v1-onboarding";
export type {
  ClientHealth, DoctorCli, DoctorDaemon, DoctorResource, DoctorResponse, EfficiencyApply,
  EfficiencyChange, EfficiencyClaude, EfficiencyCodex, EfficiencyDiff, EfficiencyDrift,
  EfficiencyEffort, EfficiencyInspection, EfficiencyProvider, EfficiencyReport, EfficiencyRestored,
  EfficiencyRollback, EfficiencyStatus, Finding, Health, HealthReport, HookRepairRequest, Issue,
  PairingApproveRequest, PairingApproved, PairingBeginRequest, PairingDisconnectRequest,
  PairingDisconnected, PairingGrant, PairingSession, PairingSessions, RepairChange, RepairError,
  RepairReport, Scope, Unrepairable
};
import type {
  CreateProjectMemory, PatchProjectMemory, ProjectMemory, ProjectMemoryDeleted, ProjectMemoryList,
  ProjectMemoryResponse
} from "./v1-project-memory";
export type {
  CreateProjectMemory, PatchProjectMemory, ProjectMemory, ProjectMemoryDeleted, ProjectMemoryList,
  ProjectMemoryResponse
};
import type {
  BookmarkPaths, BookmarkRestoreBundle, BookmarkRestoreState, BookmarkSaveSource, BookmarkSource,
  DependencyKind, DependencyStatus, SettlementState, T3Accepted, T3Attachment, T3CreateRequest,
  T3DetachedSummary, T3Message, T3Output, T3OutputsResponse, T3RecentOutput, T3SendRequest,
  T3Subagent, T3ThreadResponse, T3ThreadSummary, T3ThreadsResponse, T3Timestamp, T3Trace,
  ThreadAppendRequest, ThreadAppendResponse, ThreadAssistantTrace, ThreadBookmark,
  ThreadBookmarkResponse, ThreadBookmarkRestoreRequest, ThreadBookmarkSaveRequest,
  ThreadBookmarkSaveResponse, ThreadInterruptRequest, ThreadInterruptResponse, ThreadListChild,
  ThreadListResponse, ThreadOutputMessage, ThreadOutputResponse, ThreadReceipt, ThreadSummary,
  ThreadToolResult, TurnDependency, TurnEvent, TurnEventKind, TurnEventPayload, TurnEventsResponse,
  TurnSettlementResponse
} from "./v1-threads";
export type {
  BookmarkPaths, BookmarkRestoreBundle, BookmarkRestoreState, BookmarkSaveSource, BookmarkSource,
  DependencyKind, DependencyStatus, SettlementState, T3Accepted, T3Attachment, T3CreateRequest,
  T3DetachedSummary, T3Message, T3Output, T3OutputsResponse, T3RecentOutput, T3SendRequest,
  T3Subagent, T3ThreadResponse, T3ThreadSummary, T3ThreadsResponse, T3Timestamp, T3Trace,
  ThreadAppendRequest, ThreadAppendResponse, ThreadAssistantTrace, ThreadBookmark,
  ThreadBookmarkResponse, ThreadBookmarkRestoreRequest, ThreadBookmarkSaveRequest,
  ThreadBookmarkSaveResponse, ThreadInterruptRequest, ThreadInterruptResponse, ThreadListChild,
  ThreadListResponse, ThreadOutputMessage, ThreadOutputResponse, ThreadReceipt, ThreadSummary,
  ThreadToolResult, TurnDependency, TurnEvent, TurnEventKind, TurnEventPayload, TurnEventsResponse,
  TurnSettlementResponse
};
import type {
  ActionsMode, AdHocStatus, AdHocThreadRecord, AutoClearTrigger, BacklogClosed, BacklogCounts,
  BacklogEntry, BacklogItem, BacklogMutationResponse, BacklogRequest, BacklogResponse, BindingPatch,
  CloseBacklogRequest, CloseStatus, CreateScheduleRequest, ExecutionMode, InitialScheduleStatus,
  OverridePatch, PromptRequest, PromptResponse, RagEngineConfig, RagEngineOption, RagEngineResponse,
  RagEngineType, RagEngineUpdate, RagEngineUpdated, ReceiptKind, RunRoute, RunScheduleRequest,
  Schedule, ScheduleCadence, ScheduleCategory, ScheduleCounts, ScheduleQueued, ScheduleResponse,
  ScheduleStatus, Scheduler, SchedulesResponse, TerminalReceipt, ThreadBindings, ThreadClearEvent,
  ThreadDeleted, ThreadHealthResponse, ThreadMessage, ThreadMetadata, ThreadOverrides, ThreadPatch,
  ThreadPatched, ThreadProfilePatch, ThreadProfileResponse, ThreadRagHit, ThreadRagQuery,
  ThreadRagSearchResult, ThreadRecord, ThreadResponse, ThreadRuntime, TokenSource
} from "./v1-work";
export type {
  ActionsMode, AdHocStatus, AdHocThreadRecord, AutoClearTrigger, BacklogClosed, BacklogCounts,
  BacklogEntry, BacklogItem, BacklogMutationResponse, BacklogRequest, BacklogResponse, BindingPatch,
  CloseBacklogRequest, CloseStatus, CreateScheduleRequest, ExecutionMode, InitialScheduleStatus,
  OverridePatch, PromptRequest, PromptResponse, RagEngineConfig, RagEngineOption, RagEngineResponse,
  RagEngineType, RagEngineUpdate, RagEngineUpdated, ReceiptKind, RunRoute, RunScheduleRequest,
  Schedule, ScheduleCadence, ScheduleCategory, ScheduleCounts, ScheduleQueued, ScheduleResponse,
  ScheduleStatus, Scheduler, SchedulesResponse, TerminalReceipt, ThreadBindings, ThreadClearEvent,
  ThreadDeleted, ThreadHealthResponse, ThreadMessage, ThreadMetadata, ThreadOverrides, ThreadPatch,
  ThreadPatched, ThreadProfilePatch, ThreadProfileResponse, ThreadRagHit, ThreadRagQuery,
  ThreadRagSearchResult, ThreadRecord, ThreadResponse, ThreadRuntime, TokenSource
};
export type AckMessageRequest = Record<string, never>;
export type AckMessageResponse = {
  already_acked: boolean;
  message: MessageEnvelope;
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
export type CoreMode = "bundled" | "custom";
export type CustomCorePatch = {
  endpoint?: string;
  mode: CoreMode;
};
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
export type ExperienceLevel = "default" | "vibe" | "engineer" | "complex";
export type HealthResponse = {
  environment: string;
  ok: boolean;
  schema_version: number;
  service: string;
  version: string;
};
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
export type MessageEnvelope = {
  body: string;
  dedupe_key?: string | null;
  from: string;
  id: string;
  kind: MessageKind;
  refs?: Array<string>;
  refusal_reason?: string | null;
  reply_to?: string | null;
  seq: number;
  state: MessageState;
  subject: string;
  to: string;
  ts: string;
  urgency?: MessageUrgency;
};
export type MessageKind = "note" | "handoff" | "bookmark_ref" | "status" | "completion" | "pr_update";
export type MessageState = "queued" | "delivered" | "acked" | "refused";
export type MessageUrgency = "queue" | "steer";
export type PaceModel = {
  burn_mode: boolean;
  model: string;
  provider: string;
  tier: string;
};
export type PollMessagesResponse = {
  discarded_through: number;
  has_more: boolean;
  latest_sequence: number;
  messages: Array<MessageEnvelope>;
  next_since: number;
  schema_version: number;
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
export type ReadyResponse = {
  max_snapshot_age_s: number;
  ready: boolean;
  ready_reason: string;
  schema_version: number;
  snapshot_age_s?: number | null;
};
export type SafetyGuardrailsPatch = {
  claude_ml_context_isolation?: boolean;
  commit_reveal_blind_review_receipts?: boolean;
  mutation_and_drift_canaries?: boolean;
  protected_path_overlay_and_diff_gate?: boolean;
  signed_junit_merge_receipts?: boolean;
};
export type SendMessageRequest = {
  body: string;
  dedupe_key?: string | null;
  from?: string | null;
  kind: MessageKind;
  ml_tainted?: boolean | null;
  refs?: Array<string>;
  reply_to?: string | null;
  subject: string;
  to: string;
  urgency?: MessageUrgency;
};
export type SendMessageResponse = {
  deduplicated: boolean;
  message: MessageEnvelope;
  schema_version: number;
};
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

export type V1Requests = {
  postApprovalsIdDecide: DecisionInput;
  postAuthInit: AuthInitRequest;
  postAuthLogin: LoginRequest;
  postBacklog: BacklogRequest;
  postBacklogIdClose: CloseBacklogRequest;
  postDelegates: DelegateRequest;
  postHooksRepair: HookRepairRequest;
  postIntegrationsT3Threads: T3CreateRequest;
  postIntegrationsT3ThreadsIdSend: T3SendRequest;
  postLoopsToggle: LoopRequest;
  postMessages: SendMessageRequest;
  postMessagesIdAck: AckMessageRequest;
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
  postThreadsIdBookmark: ThreadBookmarkSaveRequest;
  postThreadsIdInterrupt: ThreadInterruptRequest;
  postThreadsIdLifecycleEvaluate: ThreadLifecycleObservation;
  postThreadsIdMessages: ThreadAppendRequest;
  patchThreadsIdProfile: ThreadProfilePatch;
  postThreadsIdRestore: ThreadBookmarkRestoreRequest;
  patchToggles: TogglePatch;
  postToggles: TogglePatch;
  postTokenEfficiencyApply: EfficiencyApply;
  postTokenEfficiencyRollback: EfficiencyRollback;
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
  getHooksHealth: HealthReport;
  postHooksRepair: RepairReport;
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
  getMessages: PollMessagesResponse;
  postMessages: SendMessageResponse;
  postMessagesIdAck: AckMessageResponse;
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
  getThreadsIdBookmark: ThreadBookmarkResponse;
  postThreadsIdBookmark: ThreadBookmarkSaveResponse;
  getThreadsIdHealth: ThreadHealthResponse;
  postThreadsIdInterrupt: ThreadInterruptResponse;
  postThreadsIdLifecycleEvaluate: ThreadLifecycleEvaluation;
  postThreadsIdMessages: ThreadAppendResponse;
  getThreadsIdProfile: ThreadProfileResponse;
  patchThreadsIdProfile: ThreadProfileResponse;
  postThreadsIdRestore: BookmarkRestoreBundle;
  getToggles: TogglesResponse;
  patchToggles: TogglesResponse;
  postToggles: TogglesResponse;
  postTokenEfficiencyApply: EfficiencyReport;
  postTokenEfficiencyRollback: EfficiencyRestored;
  getTokenEfficiencyStatus: EfficiencyStatus;
  getTurnsEvents: TurnEventsResponse;
  getTurnsSettlement: TurnSettlementResponse;
};
