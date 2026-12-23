// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type { Delegate, TaskPacket } from "./v1-delegation";
export type ActionsMode = "off" | "backlog" | "review";
export type AdHocStatus = "running" | "completed" | "failed";
export type AdHocThreadRecord = {
  category?: string | null;
  created_at_ms: number;
  duration_ms?: number | null;
  effort?: string | null;
  error?: string | null;
  finished_at_ms?: number | null;
  id: string;
  is_high_risk: boolean;
  model?: string | null;
  project?: string | null;
  prompt_id: string;
  prompt_preview: string;
  provider: string;
  reply?: string | null;
  status: AdHocStatus;
  updated_at_ms: number;
};
export type AutoClearTrigger = "after_task_handoff" | "at_95_full" | "manual_only" | {
  after_idle_minutes: number;
};
export type BacklogClosed = {
  id: string;
  ok: boolean;
};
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
export type BindingPatch = {
  branch?: string | null;
  failover_opt_in?: boolean | null;
  mcp_profile?: string | null;
  ml_claude_excluded?: boolean | null;
  project_id?: string | null;
  review_panel?: string | null;
  role?: string | null;
  skills_profile?: string | null;
  workspace_root?: string | null;
  worktree_path?: string | null;
};
export type CloseBacklogRequest = {
  receipt: TerminalReceipt;
  status: CloseStatus;
};
export type CloseStatus = "done" | "dropped";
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
  read_only?: boolean;
  reasoning_effort?: string | null;
  route?: RunRoute;
  status?: InitialScheduleStatus | null;
  target_node?: string | null;
  target_thread_id?: string | null;
  timezone?: string | null;
  use_schedule_provider?: boolean;
};
export type ExecutionMode = "console" | "delegate" | "direct";
export type InitialScheduleStatus = "active" | "paused";
export type OverridePatch = {
  auto_bookmark_enabled?: boolean | null;
  auto_clear_enabled?: boolean | null;
  auto_clear_threshold_pct?: number | null;
  auto_clear_threshold_tokens?: number | null;
  auto_clear_trigger?: AutoClearTrigger | null;
  auto_compact_enabled?: boolean | null;
  auto_compact_threshold_pct?: number | null;
  auto_compact_threshold_tokens?: number | null;
  auto_restore_enabled?: boolean | null;
  compact_rearm_pct?: number | null;
  custom_bookmark_md_path?: string | null;
};
export type PromptRequest = {
  ad_hoc?: boolean | null;
  async?: boolean;
  attachments?: Array<unknown>;
  clarify?: boolean | null;
  client_request_id?: string;
  core_id?: string | null;
  delegate_mode?: string | null;
  device_tier?: string | null;
  effort?: string | null;
  env?: string | null;
  history?: Array<unknown> | null;
  log_in_thread?: boolean;
  max_agents?: string | null;
  mode?: string | null;
  model?: string | null;
  permission_mode?: string | null;
  project?: string | null;
  prompt: string;
  prompt_context?: string | null;
  prompt_id?: string | null;
  provider?: string | null;
  rag_auto_inject?: boolean | null;
  read_only?: boolean | null;
  record_in_thread?: boolean;
  resolved_model?: string | null;
  save_to_backlog?: boolean | null;
  target_node?: string | null;
  task_packet?: TaskPacket | null;
  thread_id?: string | null;
  touched_paths?: Array<string>;
  touches_ml?: boolean | null;
};
export type PromptResponse = {
  ack_required?: boolean | null;
  applied_steers?: Array<unknown> | null;
  attempts?: Array<unknown> | null;
  auto_classification?: unknown;
  carried_steers?: number | null;
  drained_steers?: Array<unknown> | null;
  latency_ms: number;
  model: string;
  ok: boolean;
  pending_steers?: number | null;
  prompt_id?: string | null;
  provider: string;
  rag?: unknown;
  rag_context_preview?: string | null;
  rag_trace?: unknown;
  reply: string;
  thread_id?: string | null;
  thread_reply_truncated?: boolean | null;
  thread_run_settlement_pending?: boolean | null;
  usage?: unknown;
} | {
  backlogged: boolean;
  id: string;
  item: BacklogItem;
  ok: boolean;
} | {
  ad_hoc: boolean;
  detached: boolean;
  model?: string | null;
  ok: boolean;
  prompt_id: string;
  provider: string;
  status: AdHocStatus;
  thread: AdHocThreadRecord;
  thread_id: string;
} | {
  ok?: boolean | null;
  phase: string;
  prompt_id: string;
  replayed: boolean;
  reply?: string | null;
  run_id?: string | null;
  schema_version: number;
};
export type RagEngineConfig = {
  engine: RagEngineType;
  external_url?: string | null;
  schema_version: number;
  updated_at_ms: number;
};
export type RagEngineOption = {
  description: string;
  id: RagEngineType;
  is_default: boolean;
  label: string;
  requires_url: boolean;
};
export type RagEngineResponse = {
  choices: Array<RagEngineOption>;
  config: RagEngineConfig;
  engine: RagEngineType;
  external_url?: string | null;
  schema_version: number;
  updated_at_ms: number;
};
export type RagEngineType = "hybrid_bge_small" | "binary_compact_1bit" | "fts5_keyword_only" | "external_http" | "tree_index" | "hybrid" | "off";
export type RagEngineUpdate = {
  engine: RagEngineType;
  external_url?: string | null;
};
export type RagEngineUpdated = {
  choices: Array<RagEngineOption>;
  config: RagEngineConfig;
  engine: RagEngineType;
  external_url?: string | null;
  ok: boolean;
  schema_version: number;
  updated_at_ms: number;
};
export type ReceiptKind = "merged_pr" | "already_merged_history" | "dropped_by_owner" | "superseded_by";
export type RunRoute = "thread" | "work_thread" | "backlog";
export type RunScheduleRequest = Record<string, never>;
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
export type ScheduleQueued = {
  occurrence_id?: string | null;
  queued: boolean;
  run_status: string;
  schedule: Schedule;
  schema_version: number;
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
export type TerminalReceipt = {
  at: string;
  kind: ReceiptKind;
  note: string;
  reference: string;
};
export type ThreadBindings = {
  branch?: string | null;
  failover_opt_in?: boolean | null;
  mcp_profile?: string | null;
  ml_claude_excluded?: boolean | null;
  project_id?: string | null;
  review_panel?: string | null;
  role?: string | null;
  skills_profile?: string | null;
  workspace_root?: string | null;
  worktree_path?: string | null;
};
export type ThreadClearEvent = {
  cleared_at: string;
  cleared_count: number;
  handoff_message_id: string;
};
export type ThreadDeleted = {
  ok: boolean;
  schema_version: number;
};
export type ThreadHealthResponse = {
  effective_policy: Record<string, unknown>;
  revision: number;
  runtime: ThreadRuntime;
  schema_version: number;
  thread_key: string;
  warnings: Array<string>;
};
export type ThreadMessage = {
  content: string;
  created_at: string;
  finish_reason?: string | null;
  id: string;
  kind?: string | null;
  metadata?: unknown;
  partial?: boolean;
  role: string;
};
export type ThreadMetadata = {
  archived: boolean;
  id: string;
  model: string;
  permission_ceiling?: string | null;
  permission_ceiling_user_selected?: boolean | null;
  pinned: boolean;
  provider: string;
  settled: boolean;
  starred: boolean;
  title: string;
};
export type ThreadOverrides = {
  auto_bookmark_enabled?: boolean | null;
  auto_clear_enabled?: boolean | null;
  auto_clear_threshold_pct?: number | null;
  auto_clear_threshold_tokens?: number | null;
  auto_clear_trigger?: AutoClearTrigger | null;
  auto_compact_enabled?: boolean | null;
  auto_compact_threshold_pct?: number | null;
  auto_compact_threshold_tokens?: number | null;
  auto_restore_enabled?: boolean | null;
  compact_rearm_pct?: number | null;
  custom_bookmark_md_path?: string | null;
};
export type ThreadPatch = {
  archived?: boolean | null;
  model?: string | null;
  permission_ceiling?: string | null;
  pinned?: boolean | null;
  provider?: string | null;
  settled?: boolean | null;
  starred?: boolean | null;
  title?: string | null;
};
export type ThreadPatched = {
  schema_version: number;
  thread: ThreadMetadata;
};
export type ThreadProfilePatch = {
  bindings?: BindingPatch | null;
  overrides?: OverridePatch | null;
} & (
  { "bindings": BindingPatch | null }
  | { "overrides": OverridePatch | null }
);
export type ThreadProfileResponse = {
  bindings: ThreadBindings;
  effective_policy: Record<string, unknown>;
  overridden_fields: Array<string>;
  overrides: ThreadOverrides;
  revision: number;
  runtime: ThreadRuntime;
  schema_version: number;
  thread_key: string;
  updated_at?: string | null;
};
export type ThreadRagHit = {
  archived?: boolean;
  created_at: string;
  delegate_id?: string | null;
  kind: string;
  matched_terms: Array<string>;
  message_id?: string | null;
  pinned?: boolean;
  project_id?: string | null;
  role: string;
  score: number;
  snippet: string;
  source: string;
  starred?: boolean;
  thread_id: string;
  thread_title: string;
};
export type ThreadRagQuery = {
  include_delegates?: boolean | null;
  limit?: number | null;
  project_id?: string | null;
  query: string;
  role?: string | null;
  source?: string | null;
  thread_id?: string | null;
};
export type ThreadRagSearchResult = {
  hits: Array<ThreadRagHit>;
  indexed_delegates: number;
  indexed_messages: number;
  indexed_threads: number;
  ok: boolean;
  query: string;
  schema_version: number;
  total_matches: number;
};
export type ThreadRecord = {
  archived?: boolean;
  clear_events?: Array<ThreadClearEvent>;
  created_at: string;
  id: string;
  messages: Array<ThreadMessage>;
  model: string;
  permission_ceiling?: string | null;
  permission_ceiling_user_selected?: boolean | null;
  pinned?: boolean;
  project_id?: string | null;
  provider: string;
  role?: string | null;
  settled?: boolean;
  starred?: boolean;
  title: string;
  updated_at: string;
};
export type ThreadResponse = {
  content_truncated?: boolean | null;
  delegates?: Array<Delegate> | null;
  delegates_unavailable?: true;
  has_more?: boolean | null;
  older_cursor?: string | null;
  preview?: boolean | null;
  schema_version: number;
  subthread_running?: number | null;
  subthread_total?: number | null;
  subthreads_has_more?: boolean | null;
  subthreads_next_cursor?: string | null;
  thread: ThreadRecord;
};
export type ThreadRuntime = {
  generation?: number;
  hysteresis_armed: boolean;
  last_bookmark?: string | null;
  last_bookmark_sha?: string | null;
  last_bookmark_warning?: string | null;
  last_clear?: string | null;
  last_clear_blocked_reason?: string | null;
  last_compact?: string | null;
  last_compact_snapshot?: string | null;
  last_compact_snapshot_sha?: string | null;
  last_restore?: string | null;
  last_restore_sha?: string | null;
  observed_context_pct?: number | null;
  observed_tokens?: number | null;
  prior_compactions?: number;
  restored_bookmark_sha?: string | null;
  token_source: TokenSource;
};
export type TokenSource = "reported" | "estimated" | "unknown";
