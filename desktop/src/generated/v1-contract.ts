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
  AuthorProvider, CapabilityGrant, CheckStatus, Delegate, DelegateCheckpoint,
  DelegateRequest, DelegateResponse, DelegateRouting, DelegatesResponse,
  DispatchTaskKind, ExecutionRole, PeerReceipt, PermissionMode, ReceiptCheck,
  ReceiptStatus, ResultReceipt, RiskLevel, ScopeSize, TaskBudget, TaskConstraints,
  TaskIsolation, TaskKind, TaskPacket, TaskScope
} from "./v1-delegation";
export type {
  AuthorProvider, CapabilityGrant, CheckStatus, Delegate, DelegateCheckpoint,
  DelegateRequest, DelegateResponse, DelegateRouting, DelegatesResponse,
  DispatchTaskKind, ExecutionRole, PeerReceipt, PermissionMode, ReceiptCheck,
  ReceiptStatus, ResultReceipt, RiskLevel, ScopeSize, TaskBudget, TaskConstraints,
  TaskIsolation, TaskKind, TaskPacket, TaskScope
};
import type {
  DependencyKind, DependencyStatus, SettlementState, ThreadLifecycleCacheImpact,
  ThreadLifecycleCosts, ThreadLifecycleDecision, ThreadLifecycleEvaluation,
  ThreadLifecycleObservation, TurnDependency, TurnEvent, TurnEventKind,
  TurnEventPayload, TurnEventsResponse, TurnSettlementResponse
} from "./v1-lifecycle";
export type {
  DependencyKind, DependencyStatus, SettlementState, ThreadLifecycleCacheImpact,
  ThreadLifecycleCosts, ThreadLifecycleDecision, ThreadLifecycleEvaluation,
  ThreadLifecycleObservation, TurnDependency, TurnEvent, TurnEventKind,
  TurnEventPayload, TurnEventsResponse, TurnSettlementResponse
};
import type {
  AckMessageRequest, AckMessageResponse, DeadTarget, DeadTargetsClearRequest,
  DeadTargetsClearResponse, DeadTargetsResponse, DeliveriesResponse,
  DeliveryActionResponse, DeliveryCode, DeliveryCounts, DeliveryDiscardRequest,
  DeliveryHold, DeliveryHoldReason, DeliveryLedgerStatus, DeliveryRecord,
  DeliveryReplayRequest, DeliveryState, LoopGuardResponse, LoopGuardSettings,
  MessageEnvelope, MessageKind, MessageState, MessageUrgency, PollMessagesResponse,
  RefusedMessageResponse, SendMessageRequest, SendMessageResponse
} from "./v1-mailbox";
export type {
  AckMessageRequest, AckMessageResponse, DeadTarget, DeadTargetsClearRequest,
  DeadTargetsClearResponse, DeadTargetsResponse, DeliveriesResponse,
  DeliveryActionResponse, DeliveryCode, DeliveryCounts, DeliveryDiscardRequest,
  DeliveryHold, DeliveryHoldReason, DeliveryLedgerStatus, DeliveryRecord,
  DeliveryReplayRequest, DeliveryState, LoopGuardResponse, LoopGuardSettings,
  MessageEnvelope, MessageKind, MessageState, MessageUrgency, PollMessagesResponse,
  RefusedMessageResponse, SendMessageRequest, SendMessageResponse
};
import type {
  AuthInitRequest, AuthInitResponse, AuthStatus, ClientHealth, DoctorCli, DoctorDaemon,
  DoctorResource, DoctorResponse, EfficiencyApply, EfficiencyChange, EfficiencyClaude,
  EfficiencyCodex, EfficiencyDiff, EfficiencyDrift, EfficiencyEffort,
  EfficiencyInspection, EfficiencyProvider, EfficiencyReport, EfficiencyRestored,
  EfficiencyRollback, EfficiencyStatus, Finding, Health, HealthReport,
  HookRepairRequest, Issue, LoginRequest, PaceModel, PairingApproveRequest,
  PairingApproved, PairingBeginRequest, PairingDisconnectRequest, PairingDisconnected,
  PairingGrant, PairingSession, PairingSessions, Provider, ProviderAuth,
  ProviderAuthResponse, ProviderPacingMode, ProviderPacingRequest,
  ProviderPacingResponse, ProviderRegistry, ProviderSettings, ProvidersResponse,
  RepairChange, RepairError, RepairReport, Scope, SessionResponse, Unrepairable
} from "./v1-onboarding";
export type {
  AuthInitRequest, AuthInitResponse, AuthStatus, ClientHealth, DoctorCli, DoctorDaemon,
  DoctorResource, DoctorResponse, EfficiencyApply, EfficiencyChange, EfficiencyClaude,
  EfficiencyCodex, EfficiencyDiff, EfficiencyDrift, EfficiencyEffort,
  EfficiencyInspection, EfficiencyProvider, EfficiencyReport, EfficiencyRestored,
  EfficiencyRollback, EfficiencyStatus, Finding, Health, HealthReport,
  HookRepairRequest, Issue, LoginRequest, PaceModel, PairingApproveRequest,
  PairingApproved, PairingBeginRequest, PairingDisconnectRequest, PairingDisconnected,
  PairingGrant, PairingSession, PairingSessions, Provider, ProviderAuth,
  ProviderAuthResponse, ProviderPacingMode, ProviderPacingRequest,
  ProviderPacingResponse, ProviderRegistry, ProviderSettings, ProvidersResponse,
  RepairChange, RepairError, RepairReport, Scope, SessionResponse, Unrepairable
};
import type {
  CreateProjectMemory, PatchProjectMemory, ProjectMemory, ProjectMemoryDeleted,
  ProjectMemoryList, ProjectMemoryResponse
} from "./v1-project-memory";
export type {
  CreateProjectMemory, PatchProjectMemory, ProjectMemory, ProjectMemoryDeleted,
  ProjectMemoryList, ProjectMemoryResponse
};
import type {
  CreateScheduleRequest, ExecutionMode, InitialScheduleStatus, NotepadEntry, RunRoute,
  RunScheduleRequest, Schedule, ScheduleCadence, ScheduleCategory, ScheduleCounts,
  ScheduleMonitor, ScheduleNotepad, ScheduleNotepadResponse, ScheduleQueued,
  ScheduleResponse, ScheduleStatus, Scheduler, SchedulesResponse, SetScheduleNote
} from "./v1-schedules";
export type {
  CreateScheduleRequest, ExecutionMode, InitialScheduleStatus, NotepadEntry, RunRoute,
  RunScheduleRequest, Schedule, ScheduleCadence, ScheduleCategory, ScheduleCounts,
  ScheduleMonitor, ScheduleNotepad, ScheduleNotepadResponse, ScheduleQueued,
  ScheduleResponse, ScheduleStatus, Scheduler, SchedulesResponse, SetScheduleNote
};
import type {
  BookmarkPaths, BookmarkRestoreBundle, BookmarkRestoreState, BookmarkSaveSource,
  BookmarkSource, ClearThreadBody, T3Accepted, T3Attachment, T3CreateRequest,
  T3DetachedSummary, T3Message, T3Output, T3OutputsResponse, T3RecentOutput,
  T3SendRequest, T3Subagent, T3ThreadResponse, T3ThreadSummary, T3ThreadsResponse,
  T3Timestamp, T3Trace, ThreadAppendRequest, ThreadAppendResponse, ThreadAssistantTrace,
  ThreadBookmark, ThreadBookmarkResponse, ThreadBookmarkRestoreRequest,
  ThreadBookmarkSaveRequest, ThreadBookmarkSaveResponse, ThreadClearResponse,
  ThreadInterruptRequest, ThreadInterruptResponse, ThreadListChild, ThreadListResponse,
  ThreadOutputMessage, ThreadOutputResponse, ThreadReceipt, ThreadSummary,
  ThreadToolResult
} from "./v1-threads";
export type {
  BookmarkPaths, BookmarkRestoreBundle, BookmarkRestoreState, BookmarkSaveSource,
  BookmarkSource, ClearThreadBody, T3Accepted, T3Attachment, T3CreateRequest,
  T3DetachedSummary, T3Message, T3Output, T3OutputsResponse, T3RecentOutput,
  T3SendRequest, T3Subagent, T3ThreadResponse, T3ThreadSummary, T3ThreadsResponse,
  T3Timestamp, T3Trace, ThreadAppendRequest, ThreadAppendResponse, ThreadAssistantTrace,
  ThreadBookmark, ThreadBookmarkResponse, ThreadBookmarkRestoreRequest,
  ThreadBookmarkSaveRequest, ThreadBookmarkSaveResponse, ThreadClearResponse,
  ThreadInterruptRequest, ThreadInterruptResponse, ThreadListChild, ThreadListResponse,
  ThreadOutputMessage, ThreadOutputResponse, ThreadReceipt, ThreadSummary,
  ThreadToolResult
};
import type {
  ActionsMode, AdHocStatus, AdHocThreadRecord, AutoClearTrigger, BacklogClosed,
  BacklogCounts, BacklogEntry, BacklogItem, BacklogMutationResponse, BacklogRequest,
  BacklogResponse, BindingPatch, CloseBacklogRequest, CloseStatus, OverridePatch,
  PromptRequest, PromptResponse, RagEngineConfig, RagEngineOption, RagEngineResponse,
  RagEngineType, RagEngineUpdate, RagEngineUpdated, ReceiptKind, TerminalReceipt,
  ThreadBindings, ThreadClearEvent, ThreadDeleted, ThreadHealthResponse, ThreadMessage,
  ThreadMetadata, ThreadOverrides, ThreadPatch, ThreadPatched, ThreadProfilePatch,
  ThreadProfileResponse, ThreadRagHit, ThreadRagQuery, ThreadRagSearchResult,
  ThreadRecord, ThreadResponse, ThreadRuntime, TokenSource
} from "./v1-work";
export type {
  ActionsMode, AdHocStatus, AdHocThreadRecord, AutoClearTrigger, BacklogClosed,
  BacklogCounts, BacklogEntry, BacklogItem, BacklogMutationResponse, BacklogRequest,
  BacklogResponse, BindingPatch, CloseBacklogRequest, CloseStatus, OverridePatch,
  PromptRequest, PromptResponse, RagEngineConfig, RagEngineOption, RagEngineResponse,
  RagEngineType, RagEngineUpdate, RagEngineUpdated, ReceiptKind, TerminalReceipt,
  ThreadBindings, ThreadClearEvent, ThreadDeleted, ThreadHealthResponse, ThreadMessage,
  ThreadMetadata, ThreadOverrides, ThreadPatch, ThreadPatched, ThreadProfilePatch,
  ThreadProfileResponse, ThreadRagHit, ThreadRagQuery, ThreadRagSearchResult,
  ThreadRecord, ThreadResponse, ThreadRuntime, TokenSource
};
export type CoreMode = "bundled" | "custom";
export type CustomCorePatch = {
  endpoint?: string;
  mode: CoreMode;
};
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
export type ErrorDetail = {
  code: string;
  message?: string | null;
};
export type ErrorEnvelope = {
  error: ErrorDetail;
  retry_after_seconds?: number | null;
  schema_version: number;
};
export type EstopRequest = {
  reason?: string | null;
};
export type EstopStatus = {
  activated_at?: string | null;
  activated_by?: string | null;
  active: boolean;
  corrupt: boolean;
  reason?: string | null;
  scope: string;
};
export type EstopSummary = {
  active: boolean;
};
export type ExperienceLevel = "default" | "vibe" | "engineer" | "complex";
export type HealthResponse = {
  environment: string;
  ok: boolean;
  schema_version: number;
  service: string;
  version: string;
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
  | "no_launchable_work";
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
export type SlotRefill = {
  burn_min_streams?: number | null;
  enabled: boolean;
  host_guards?: Array<HostGuard> | null;
  max_active_streams?: number | null;
  max_ram_pct?: number | null;
  min_active_streams: number;
  project_pools?: Array<ProjectPool> | null;
};
export type StatusResponse = {
  environment: string;
  estop?: EstopSummary | null;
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
  postEstop: EstopRequest;
  postHooksRepair: HookRepairRequest;
  postIntegrationsT3Threads: T3CreateRequest;
  postIntegrationsT3ThreadsIdSend: T3SendRequest;
  postLoopsToggle: LoopRequest;
  postMessages: SendMessageRequest;
  postMessagesDeadTargetsClear: DeadTargetsClearRequest;
  postMessagesDeliveriesIdDiscard: DeliveryDiscardRequest;
  postMessagesDeliveriesIdReplay: DeliveryReplayRequest;
  putMessagesLoopGuard: LoopGuardSettings;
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
  putSchedulesIdNotepad: SetScheduleNote;
  postSchedulesIdRun: RunScheduleRequest;
  patchThreadsId: ThreadPatch;
  postThreadsIdBookmark: ThreadBookmarkSaveRequest;
  postThreadsIdClear: ClearThreadBody;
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
  deleteEstop: EstopStatus;
  getEstop: EstopStatus;
  postEstop: EstopStatus;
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
  getMessagesDeadTargets: DeadTargetsResponse;
  postMessagesDeadTargetsClear: DeadTargetsClearResponse;
  getMessagesDeliveries: DeliveriesResponse;
  postMessagesDeliveriesIdDiscard: DeliveryActionResponse;
  postMessagesDeliveriesIdReplay: DeliveryActionResponse;
  getMessagesLoopGuard: LoopGuardResponse;
  putMessagesLoopGuard: LoopGuardResponse;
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
  deleteSchedulesIdNotepad: ScheduleNotepadResponse;
  getSchedulesIdNotepad: ScheduleNotepadResponse;
  putSchedulesIdNotepad: ScheduleNotepadResponse;
  postSchedulesIdRun: ScheduleQueued;
  getSlotRefillPools: ProjectPoolsResponse;
  getStatus: StatusResponse;
  getThreadOutput: ThreadOutputResponse;
  getThreads: ThreadListResponse;
  deleteThreadsId: ThreadDeleted;
  getThreadsId: ThreadResponse;
  patchThreadsId: ThreadPatched;
  getThreadsIdBookmark: ThreadBookmarkResponse;
  postThreadsIdBookmark: ThreadBookmarkSaveResponse;
  postThreadsIdClear: ThreadClearResponse;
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
