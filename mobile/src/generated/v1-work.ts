// GENERATED â€” DO NOT EDIT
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
  file_scope?: Array<string>;
  head_sha?: string | null;
  notes?: string | null;
  owner?: string | null;
  parent_id?: string | null;
  pr_number?: number | null;
  priority?: string | null;
  repo: string;
  slice_id?: string | null;
  source?: string | null;
  status?: string | null;
  title: string;
  worktree?: string | null;
};
export type BacklogItem = {
  branch?: string | null;
  claim_expires_at?: string | null;
  claim_owner_host?: string | null;
  claim_pr_url?: string | null;
  claim_worker_id?: string | null;
  created_at: string;
  file_scope?: Array<string>;
  head_sha?: string | null;
  id: string;
  notes?: string | null;
  owner?: string | null;
  parent_id?: string | null;
  pr_number?: number | null;
  priority?: string | null;
  repo: string;
  slice_id?: string | null;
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
export type BgeModelAvailability = {
  mode: string;
  model_dir?: string | null;
  model_file_present: boolean;
  ort_runtime_present: boolean;
  ready: boolean;
  setup_hint?: string | null;
  tokenizer_file_present: boolean;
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
export type ExternalRagAdapter = "generic" | "qdrant" | "chroma";
export type ExternalRagProbeResult = {
  adapter: ExternalRagAdapter;
  error?: string | null;
  latency_ms: number;
  reachable: boolean;
  status_code?: number | null;
};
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
  create_thread?: PromptThreadCreate | null;
  delegate_mode?: string | null;
  delivery_mode?: "steer" | "interrupt";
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
  delivered_mode?: string | null;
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
  delivered_mode: "steered" | "queued";
  delivery: string;
  ok: boolean;
  prompt_id?: string | null;
  queued_count: number;
  schema_version: number;
  steer: unknown;
  steer_id: string;
  target_active: boolean;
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
export type PromptThreadCreate = {
  effort?: string | null;
  id?: string | null;
  initial_message?: string | null;
  model?: string | null;
  project_id?: string | null;
  provider?: string | null;
  title?: string | null;
};
export type RagEngineConfig = {
  bge_model_dir?: string | null;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_timeout_ms?: number | null;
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
  bge_model_dir?: string | null;
  bge_status?: BgeModelAvailability | null;
  choices: Array<RagEngineOption>;
  config: RagEngineConfig;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_health?: ExternalRagProbeResult | null;
  external_timeout_ms?: number | null;
  external_url?: string | null;
  schema_version: number;
  updated_at_ms: number;
};
export type RagEngineType = "hybrid_bge_small" | "binary_compact_1bit" | "fts5_keyword_only" | "external_http" | "tree_index" | "hybrid" | "off";
export type RagEngineUpdate = {
  bge_model_dir?: string | null;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_timeout_ms?: number | null;
  external_url?: string | null;
};
export type RagEngineUpdated = {
  bge_model_dir?: string | null;
  bge_status?: BgeModelAvailability | null;
  choices: Array<RagEngineOption>;
  config: RagEngineConfig;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_health?: ExternalRagProbeResult | null;
  external_timeout_ms?: number | null;
  external_url?: string | null;
  ok: boolean;
  schema_version: number;
  updated_at_ms: number;
};
export type ReceiptKind = "merged_pr" | "already_merged_history" | "dropped_by_owner" | "superseded_by" | "completed_by_claim";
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
export type ThreadCreateRequest = {
  effort?: string | null;
  id?: string | null;
  initial_message?: string | null;
  model?: string;
  project_id?: string | null;
  provider?: string;
  title?: string | null;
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
  effort: string | null;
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
  effort?: string | null;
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
  effort?: string | null;
  host_name?: string | null;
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
