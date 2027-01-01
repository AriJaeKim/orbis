// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type {
  ApprovalCheckInput, ApprovalReceipt, ApprovalRespondInput, ApprovalSecretCancel,
  ApprovalSecretReceipt, ApprovalSecretSubmit, ApprovalSecretsResponse, ApprovalsResponse,
  DecisionInput, DecisionResponse, RuntimeRequestCancel, RuntimeRequestConsume, RuntimeRequestInput,
  RuntimeRequestResponse, RuntimeRequestsResponse
} from "./v1-approvals";
export type {
  ApprovalAnswer, ApprovalAvailability, ApprovalBody, ApprovalCard, ApprovalCardState,
  ApprovalCheckInput, ApprovalChoice, ApprovalDecision, ApprovalDelivery, ApprovalExternalDelivery,
  ApprovalInputMode, ApprovalOption, ApprovalOutcome, ApprovalQuestion, ApprovalReceipt,
  ApprovalReply, ApprovalRespondInput, ApprovalSecretCancel, ApprovalSecretMetadata,
  ApprovalSecretReceipt, ApprovalSecretStatus, ApprovalSecretSubmit, ApprovalSecretsResponse,
  ApprovalSection, ApprovalsResponse, DecisionInput, DecisionResponse, PendingApproval,
  RuntimeRequestCancel, RuntimeRequestConsume, RuntimeRequestInput, RuntimeRequestKind,
  RuntimeRequestResponse, RuntimeRequestsResponse
} from "./v1-approvals";
import type {
  BacklogDismissal, BacklogHeartbeatResponse, BacklogLeaseEnded, BacklogLeaseResponse,
  BacklogMutationResponse, BacklogPromotion, BacklogProposal, BacklogProposalResponse,
  BacklogReviewResponse, ClaimBacklogRequest, ClaimNextBacklogRequest, CompleteBacklogRequest,
  HeartbeatBacklogRequest, ReleaseBacklogRequest, SplitSliceRequest, SplitSliceResponse
} from "./v1-backlog";
export type {
  BacklogDismissal, BacklogHeartbeatResponse, BacklogLeaseConflict, BacklogLeaseEnded,
  BacklogLeaseResponse, BacklogMutationResponse, BacklogPromotion, BacklogProposal,
  BacklogProposalResponse, BacklogReviewResponse, ClaimBacklogRequest, ClaimNextBacklogRequest,
  CompleteBacklogRequest, HeartbeatBacklogRequest, ReleaseBacklogRequest, SliceChild,
  SplitSliceRequest, SplitSliceResponse
} from "./v1-backlog";
import type {
  DelegateRequest, DelegateResponse, DelegatesResponse
} from "./v1-delegation";
export type {
  AuthorProvider, CapabilityGrant, CheckStatus, Delegate, DelegateCheckpoint, DelegateRequest,
  DelegateResponse, DelegateRouting, DelegatesResponse, DispatchTaskKind, ExecutionRole,
  PeerReceipt, PermissionMode, ReceiptCheck, ReceiptStatus, ResultReceipt, RiskLevel, ScopeSize,
  TaskBudget, TaskConstraints, TaskIsolation, TaskKind, TaskPacket, TaskScope
} from "./v1-delegation";
import type {
  EstopRequest, EstopStatus, EstopSummary, HtmlPreviewPrepareRequest, HtmlPreviewPrepareResponse,
  MediaProbeResponse, PreviewFetchRequest, PreviewFetchResponse, PreviewSnapshotRequest,
  PreviewSnapshotResponse, PushRegister, PushResponse, PushUnregister, ThreadContextRequest,
  ThreadContextResponse, ThreadLifecycleEvaluation, ThreadLifecycleObservation,
  TraceDeletedResponse, TraceDetailResponse, TraceListResponse, TracePolicyResponse,
  TraceRetentionPolicy, TurnEventsResponse, TurnSettlementResponse, WorkspaceFileResponse
} from "./v1-lifecycle";
export type {
  DependencyKind, DependencyStatus, EstopRequest, EstopStatus, EstopSummary,
  HtmlPreviewPrepareRequest, HtmlPreviewPrepareResponse, MediaKind, MediaProbeResponse,
  PreviewFetchRequest, PreviewFetchResponse, PreviewSnapshotRequest, PreviewSnapshotResponse,
  PreviewViewport, PushRegister, PushResponse, PushUnregister, SettlementState, ThreadContextAction,
  ThreadContextRequest, ThreadContextResponse, ThreadLifecycleCacheImpact, ThreadLifecycleCosts,
  ThreadLifecycleDecision, ThreadLifecycleEvaluation, ThreadLifecycleObservation,
  TraceDeletedResponse, TraceDetailResponse, TraceListResponse, TracePolicyResponse,
  TraceRetentionPolicy, TraceSummaryRow, TurnDependency, TurnEvent, TurnEventKind, TurnEventPayload,
  TurnEventsResponse, TurnSettlementResponse, WorkspaceFileResponse
} from "./v1-lifecycle";
import type {
  AckMessageRequest, AckMessageResponse, DeadTargetsClearRequest, DeadTargetsClearResponse,
  DeadTargetsResponse, DeliveriesResponse, DeliveryActionResponse, DeliveryDiscardRequest,
  DeliveryReplayRequest, LoopGuardResponse, LoopGuardSettings, PollMessagesResponse,
  SendMessageRequest, SendMessageResponse
} from "./v1-mailbox";
export type {
  AckMessageRequest, AckMessageResponse, DeadTarget, DeadTargetsClearRequest,
  DeadTargetsClearResponse, DeadTargetsResponse, DeliveriesResponse, DeliveryActionResponse,
  DeliveryCode, DeliveryCounts, DeliveryDiscardRequest, DeliveryHold, DeliveryHoldReason,
  DeliveryLedgerStatus, DeliveryRecord, DeliveryReplayRequest, DeliveryState, LoopGuardResponse,
  LoopGuardSettings, MessageEnvelope, MessageKind, MessageState, MessageUrgency,
  PollMessagesResponse, RefusedMessageResponse, SendMessageRequest, SendMessageResponse
} from "./v1-mailbox";
import type {
  AuthInitRequest, AuthInitResponse, AuthStatus, BinaryDiagnostics, DoctorResponse, EfficiencyApply,
  EfficiencyReport, EfficiencyRestored, EfficiencyRollback, EfficiencyStatus, HealthReport,
  HealthResponse, HookRepairRequest, LoginRequest, PaceModel, PairingApproveRequest,
  PairingApproved, PairingBeginRequest, PairingDeviceIssued, PairingDeviceRequest,
  PairingDisconnectRequest, PairingDisconnected, PairingGrant, PairingSessions,
  ProviderAuthResponse, ProviderPacingRequest, ProviderPacingResponse, ProviderSettings,
  ProvidersResponse, ReadyResponse, RepairReport, SessionResponse
} from "./v1-onboarding";
export type {
  AuthInitRequest, AuthInitResponse, AuthStatus, BinaryDiagnostic, BinaryDiagnostics, ClientHealth,
  DoctorAuditChain, DoctorCli, DoctorDaemon, DoctorResource, DoctorResponse, EfficiencyApply,
  EfficiencyChange, EfficiencyClaude, EfficiencyCodex, EfficiencyDiff, EfficiencyDrift,
  EfficiencyEffort, EfficiencyInspection, EfficiencyProvider, EfficiencyReport, EfficiencyRestored,
  EfficiencyRollback, EfficiencyStatus, Finding, Health, HealthReport, HealthResponse,
  HookRepairRequest, Issue, LoginRequest, PaceModel, PairingApproveRequest, PairingApproved,
  PairingBeginRequest, PairingDevice, PairingDeviceIssued, PairingDeviceRequest,
  PairingDisconnectRequest, PairingDisconnected, PairingGrant, PairingSession, PairingSessions,
  Provider, ProviderAuth, ProviderAuthResponse, ProviderPacingMode, ProviderPacingRequest,
  ProviderPacingResponse, ProviderRegistry, ProviderSettings, ProvidersResponse, ReadyResponse,
  RepairChange, RepairError, RepairReport, Scope, SessionResponse, Unrepairable
} from "./v1-onboarding";
import type {
  OnboardingApply, OnboardingDesired, OnboardingDiscovery, OnboardingPlan, OnboardingReceipt,
  OnboardingVerifyRequest, OnboardingVerifyResponse, PeerReadinessView, PeerVerifyMode
} from "./v1-peers";
export type {
  OnboardingApply, OnboardingApplyStatus, OnboardingChange, OnboardingChangeAction,
  OnboardingDesired, OnboardingDiscovery, OnboardingIdentity, OnboardingIncoming, OnboardingModel,
  OnboardingNotice, OnboardingPlan, OnboardingProject, OnboardingProjectAction,
  OnboardingProjectCandidate, OnboardingProvider, OnboardingReceipt, OnboardingResolvedProject,
  OnboardingRole, OnboardingRoot, OnboardingRunner, OnboardingRunnerCandidate, OnboardingRunnerKind,
  OnboardingState, OnboardingVerifyRequest, OnboardingVerifyResponse, PeerCapacity, PeerReadiness,
  PeerReadinessView, PeerRun, PeerRunner, PeerSharedProject, PeerVerifyMode
} from "./v1-peers";
import type {
  EngineSettings, ProjectPoolsResponse
} from "./v1-pools";
export type {
  ElasticPoolsReason, EngineLimits, EngineSettings, HostGuard, HostPlacement, PoolHost, ProjectPool,
  ProjectPoolReason, ProjectPoolStatus, ProjectPoolsResponse, RefillMode, SlotRefill
} from "./v1-pools";
import type {
  CreateProjectMemory, PatchProjectMemory, ProjectMemoryDeleted, ProjectMemoryList,
  ProjectMemoryResponse
} from "./v1-project-memory";
export type {
  CreateProjectMemory, PatchProjectMemory, ProjectMemory, ProjectMemoryDeleted, ProjectMemoryList,
  ProjectMemoryResponse
} from "./v1-project-memory";
import type {
  CreateScheduleRequest, LoopCatalogResponse, LoopRequest, LoopResponse, RunScheduleRequest,
  ScheduleIncidentResponse, ScheduleIncidentsResponse, ScheduleNotepadResponse, ScheduleQueued,
  ScheduleResponse, SchedulesResponse, SetScheduleNote, UpdateScheduleIncident
} from "./v1-schedules";
export type {
  CreateScheduleRequest, ExecutionMode, InitialScheduleStatus, LoopCatalogResponse, LoopCategory,
  LoopEdit, LoopEntry, LoopGroups, LoopRequest, LoopResponse, NotepadEntry, RunRoute,
  RunScheduleRequest, Schedule, ScheduleCadence, ScheduleCategory, ScheduleCounts, ScheduleIncident,
  ScheduleIncidentKind, ScheduleIncidentResolution, ScheduleIncidentResponse,
  ScheduleIncidentStatus, ScheduleIncidentUpdate, ScheduleIncidentsResponse, ScheduleMonitor,
  ScheduleNotepad, ScheduleNotepadResponse, ScheduleQueued, ScheduleResponse, ScheduleStatus,
  Scheduler, SchedulesResponse, SetScheduleNote, UpdateScheduleIncident
} from "./v1-schedules";
import type {
  BookmarkRestoreBundle, ClearThreadBody, T3Accepted, T3CreateRequest, T3Message, T3OutputsResponse,
  T3SendRequest, T3ThreadResponse, T3ThreadsResponse, ThreadAppendRequest, ThreadAppendResponse,
  ThreadBookmarkResponse, ThreadBookmarkRestoreRequest, ThreadBookmarkSaveRequest,
  ThreadBookmarkSaveResponse, ThreadClearResponse, ThreadInterruptRequest, ThreadInterruptResponse,
  ThreadListResponse, ThreadOutputResponse
} from "./v1-threads";
export type {
  BookmarkPaths, BookmarkRestoreBundle, BookmarkRestoreState, BookmarkSaveSource, BookmarkSource,
  ClearThreadBody, T3Accepted, T3Attachment, T3CreateRequest, T3DetachedSummary, T3Message,
  T3Output, T3OutputsResponse, T3RecentOutput, T3SendRequest, T3Subagent, T3ThreadResponse,
  T3ThreadSummary, T3ThreadsResponse, T3Timestamp, T3Trace, ThreadAppendRequest,
  ThreadAppendResponse, ThreadAssistantTrace, ThreadBookmark, ThreadBookmarkResponse,
  ThreadBookmarkRestoreRequest, ThreadBookmarkSaveRequest, ThreadBookmarkSaveResponse,
  ThreadClearResponse, ThreadInterruptRequest, ThreadInterruptResponse, ThreadListChild,
  ThreadListResponse, ThreadOutputMessage, ThreadOutputResponse, ThreadReceipt, ThreadSummary,
  ThreadToolResult
} from "./v1-threads";
import type {
  BacklogClosed, BacklogRequest, BacklogResponse, CloseBacklogRequest, PromptRequest,
  PromptResponse, RagEngineResponse, RagEngineUpdate, RagEngineUpdated, ThreadCreateRequest,
  ThreadDeleted, ThreadHealthResponse, ThreadPatch, ThreadPatched, ThreadProfilePatch,
  ThreadProfileResponse, ThreadRagQuery, ThreadRagSearchResult, ThreadResponse
} from "./v1-work";
export type {
  ActionsMode, AdHocStatus, AdHocThreadRecord, AutoClearTrigger, BacklogClosed, BacklogCounts,
  BacklogEntry, BacklogItem, BacklogRequest, BacklogResponse, BgeModelAvailability, BindingPatch,
  CloseBacklogRequest, CloseStatus, ExternalRagAdapter, ExternalRagProbeResult, OverridePatch,
  PromptRequest, PromptResponse, PromptThreadCreate, RagEngineConfig, RagEngineOption,
  RagEngineResponse, RagEngineType, RagEngineUpdate, RagEngineUpdated, ReceiptKind, TerminalReceipt,
  ThreadBindings, ThreadClearEvent, ThreadCreateRequest, ThreadDeleted, ThreadHealthResponse,
  ThreadMessage, ThreadMetadata, ThreadOverrides, ThreadPatch, ThreadPatched, ThreadProfilePatch,
  ThreadProfileResponse, ThreadRagHit, ThreadRagQuery, ThreadRagSearchResult, ThreadRecord,
  ThreadResponse, ThreadRuntime, TokenSource
} from "./v1-work";
export type CoreMode = "bundled" | "custom";
export type CustomCorePatch = {
  endpoint?: string;
  mode: CoreMode;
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
export type FleetScorecardResponse = {
  breakdown: Array<unknown>;
  cycle_time_minutes: unknown;
  data_completeness: unknown;
  kpis: unknown;
  review_turnaround_minutes: unknown;
  schema_version: number;
  window: unknown;
};
export type SafetyGuardrailsPatch = {
  claude_ml_context_isolation?: boolean;
  commit_reveal_blind_review_receipts?: boolean;
  mutation_and_drift_canaries?: boolean;
  protected_path_overlay_and_diff_gate?: boolean;
  signed_junit_merge_receipts?: boolean;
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
  agy_warm_sessions_enabled?: boolean | null;
  air_gap_mode?: boolean;
  auto_clear?: boolean | null;
  auto_delegation?: unknown;
  auto_dispatch_feature_requests?: boolean | null;
  auto_restore?: boolean | null;
  auto_routing_rules?: Array<Record<string, unknown>>;
  build_tempo?: string | null;
  burn_goals?: Record<string, unknown> | null;
  burn_mode?: Record<string, boolean> | null;
  burn_mode_models?: Record<string, boolean | null> | null;
  custom_core?: CustomCorePatch;
  default_schedule_model?: string | null;
  default_schedule_provider?: string | null;
  engine_settings?: EngineSettings | null;
  expected_maximize_usage?: unknown;
  experience_level?: ExperienceLevel;
  fleet_sharing?: unknown;
  gate_queue_enabled?: boolean | null;
  maximize_usage?: unknown;
  multi_family_approval?: unknown;
  oss_reuse_check?: boolean;
  oss_reuse_licenses?: Array<string>;
  pace_goal?: unknown;
  peer_verify_mode?: PeerVerifyMode | null;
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
  agy_warm_sessions_enabled: boolean;
  air_gap_mode: boolean;
  auto_clear?: boolean | null;
  auto_restore?: boolean | null;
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
  postApprovalsIdCheck: ApprovalCheckInput;
  postApprovalsIdDecide: DecisionInput;
  postApprovalsIdRespond: ApprovalRespondInput;
  postAuthInit: AuthInitRequest;
  postAuthLogin: LoginRequest;
  postBacklog: BacklogRequest;
  postBacklogClaimNext: ClaimNextBacklogRequest;
  postBacklogPropose: BacklogProposal;
  postBacklogSplitSlice: SplitSliceRequest;
  postBacklogIdClaim: ClaimBacklogRequest;
  postBacklogIdClose: CloseBacklogRequest;
  postBacklogIdComplete: CompleteBacklogRequest;
  postBacklogIdDismiss: BacklogDismissal;
  postBacklogIdHeartbeat: HeartbeatBacklogRequest;
  postBacklogIdPromote: BacklogPromotion;
  postBacklogIdRelease: ReleaseBacklogRequest;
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
  postOnboardingApply: OnboardingApply;
  postOnboardingPlan: OnboardingDesired;
  postOnboardingVerify: OnboardingVerifyRequest;
  postPairingApprove: PairingApproveRequest;
  postPairingBegin: PairingBeginRequest;
  postPairingDevice: PairingDeviceRequest;
  postPairingDisconnect: PairingDisconnectRequest;
  postPeersEstop: EstopRequest;
  postPreviewFetch: PreviewFetchRequest;
  postPreviewHtmlPrepare: HtmlPreviewPrepareRequest;
  postPreviewSnapshot: PreviewSnapshotRequest;
  postProjectsProjectIdMemory: CreateProjectMemory;
  patchProjectsProjectIdMemoryId: PatchProjectMemory;
  postPrompt: PromptRequest;
  postProvidersPacingMode: ProviderPacingRequest;
  postPushRegister: PushRegister;
  postPushUnregister: PushUnregister;
  postRagEngine: RagEngineUpdate;
  postRagThreadsSearch: ThreadRagQuery;
  postRuntimeRequests: RuntimeRequestInput;
  postRuntimeRequestsIdCancel: RuntimeRequestCancel;
  postRuntimeRequestsIdConsume: RuntimeRequestConsume;
  postSchedules: CreateScheduleRequest;
  patchSchedulesIncidentsId: UpdateScheduleIncident;
  putSchedulesIdNotepad: SetScheduleNote;
  postSchedulesIdRun: RunScheduleRequest;
  postSecretsIdCancel: ApprovalSecretCancel;
  postSecretsIdSubmit: ApprovalSecretSubmit;
  postThreads: ThreadCreateRequest;
  patchThreadsId: ThreadPatch;
  postThreadsIdBookmark: ThreadBookmarkSaveRequest;
  postThreadsIdClear: ClearThreadBody;
  postThreadsIdContext: ThreadContextRequest;
  postThreadsIdInterrupt: ThreadInterruptRequest;
  postThreadsIdLifecycleEvaluate: ThreadLifecycleObservation;
  postThreadsIdMessages: ThreadAppendRequest;
  patchThreadsIdProfile: ThreadProfilePatch;
  postThreadsIdRestore: ThreadBookmarkRestoreRequest;
  patchToggles: TogglePatch;
  postToggles: TogglePatch;
  postTokenEfficiencyApply: EfficiencyApply;
  postTokenEfficiencyRollback: EfficiencyRollback;
  putTracesPolicy: TraceRetentionPolicy;
} & import("./v1-onboarding").HygieneV1Requests;

export type V1Responses = {
  getAnalyticsDigestWeekly: string;
  getAnalyticsExport: FleetScorecardResponse | string;
  getAnalyticsFleetScorecard: FleetScorecardResponse;
  getApprovals: ApprovalsResponse;
  postApprovalsIdCheck: ApprovalReceipt;
  postApprovalsIdDecide: DecisionResponse;
  postApprovalsIdRespond: ApprovalReceipt;
  postAuthInit: AuthInitResponse;
  postAuthLogin: SessionResponse;
  postAuthLogout: SessionResponse;
  getAuthStatus: AuthStatus;
  getBacklog: BacklogResponse;
  postBacklog: BacklogMutationResponse;
  postBacklogClaimNext: BacklogLeaseResponse;
  postBacklogPropose: BacklogProposalResponse;
  postBacklogSplitSlice: SplitSliceResponse;
  postBacklogIdClaim: BacklogLeaseResponse;
  postBacklogIdClose: BacklogClosed;
  postBacklogIdComplete: BacklogLeaseEnded;
  postBacklogIdDismiss: BacklogReviewResponse;
  postBacklogIdHeartbeat: BacklogHeartbeatResponse;
  postBacklogIdPromote: BacklogReviewResponse;
  postBacklogIdRelease: BacklogLeaseEnded;
  getDelegates: DelegatesResponse;
  postDelegates: DelegateResponse;
  getDiagnosticsBinaries: BinaryDiagnostics;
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
  getMediaProbe: MediaProbeResponse;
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
  postOnboardingApply: OnboardingReceipt;
  getOnboardingDiscover: OnboardingDiscovery;
  postOnboardingPlan: OnboardingPlan;
  postOnboardingVerify: OnboardingVerifyResponse;
  postPairingApprove: PairingApproved;
  postPairingBegin: PairingGrant;
  postPairingDevice: PairingDeviceIssued;
  postPairingDisconnect: PairingDisconnected;
  getPairingSessions: PairingSessions;
  getPeers: PeerReadinessView | Record<string, unknown>;
  postPeersEstop: EstopStatus;
  postPreviewFetch: PreviewFetchResponse;
  postPreviewHtmlPrepare: HtmlPreviewPrepareResponse;
  postPreviewSnapshot: PreviewSnapshotResponse;
  getProjectsProjectIdMemory: ProjectMemoryList;
  postProjectsProjectIdMemory: ProjectMemoryResponse;
  deleteProjectsProjectIdMemoryId: ProjectMemoryDeleted;
  patchProjectsProjectIdMemoryId: ProjectMemoryResponse;
  postPrompt: PromptResponse;
  getProviders: ProvidersResponse;
  getProvidersAuth: ProviderAuthResponse;
  postProvidersPacingMode: ProviderPacingResponse;
  postPushRegister: PushResponse;
  postPushUnregister: PushResponse;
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
  getSchedulesIncidents: ScheduleIncidentsResponse;
  patchSchedulesIncidentsId: ScheduleIncidentResponse;
  deleteSchedulesIdNotepad: ScheduleNotepadResponse;
  getSchedulesIdNotepad: ScheduleNotepadResponse;
  putSchedulesIdNotepad: ScheduleNotepadResponse;
  postSchedulesIdRun: ScheduleQueued;
  getSecretsPending: ApprovalSecretsResponse;
  postSecretsIdCancel: ApprovalSecretReceipt;
  postSecretsIdSubmit: ApprovalSecretReceipt;
  getSlotRefillPools: ProjectPoolsResponse;
  getStatus: StatusResponse;
  getThreadOutput: ThreadOutputResponse;
  getThreads: ThreadListResponse;
  postThreads: ThreadClearResponse;
  deleteThreadsId: ThreadDeleted;
  getThreadsId: ThreadResponse;
  patchThreadsId: ThreadPatched;
  getThreadsIdBookmark: ThreadBookmarkResponse;
  postThreadsIdBookmark: ThreadBookmarkSaveResponse;
  postThreadsIdClear: ThreadClearResponse;
  postThreadsIdContext: ThreadContextResponse;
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
  deleteTraces: TraceDeletedResponse;
  getTraces: TraceListResponse;
  getTracesPolicy: TracePolicyResponse;
  putTracesPolicy: TracePolicyResponse;
  getTracesId: TraceDetailResponse;
  getTurnsEvents: TurnEventsResponse;
  getTurnsSettlement: TurnSettlementResponse;
  getWorkspaceFile: WorkspaceFileResponse;
} & import("./v1-onboarding").HygieneV1Responses;
