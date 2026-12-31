// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type DependencyKind = "child_delegate" | "runtime_request" | "pr_watch";
export type DependencyStatus = "pending" | "delivered" | "consumed" | "cancelled" | "lost";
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
export type HtmlPreviewPrepareRequest = {
  html?: string | null;
  path?: string | null;
  title?: string | null;
};
export type HtmlPreviewPrepareResponse = {
  byte_len: number;
  csp: string;
  ok: boolean;
  sandbox: string;
  schema_version: number;
  source: string;
  srcdoc: string;
  title: string;
  warnings?: Array<string>;
};
export type MediaKind = "image" | "svg" | "video" | "audio" | "pdf" | "html" | "document";
export type MediaProbeResponse = {
  bytes: number;
  duration_ms?: number | null;
  etag?: string | null;
  filename: string;
  height?: number | null;
  kind: MediaKind;
  mime: string;
  ok: boolean;
  page_count?: number | null;
  previewable: boolean;
  range_supported: boolean;
  refusal_reason?: string | null;
  schema_version: number;
  width?: number | null;
};
export type PreviewFetchRequest = {
  max_chars?: number | null;
  timeout_ms?: number | null;
  url: string;
};
export type PreviewFetchResponse = {
  content_notice: string;
  content_type?: string | null;
  final_url: string;
  ok: boolean;
  schema_version: number;
  status: number;
  text: string;
  title?: string | null;
  truncated: boolean;
  untrusted_external_content: boolean;
  url: string;
};
export type PreviewSnapshotRequest = {
  height?: number | null;
  max_chars?: number | null;
  timeout_ms?: number | null;
  url?: string | null;
  width?: number | null;
};
export type PreviewSnapshotResponse = {
  content_notice: string;
  final_url: string;
  ok: boolean;
  schema_version: number;
  text: string;
  title?: string | null;
  truncated: boolean;
  untrusted_external_content: boolean;
  url: string;
  viewport: PreviewViewport;
};
export type PreviewViewport = {
  height: number;
  width: number;
};
export type PushRegister = {
  device_id: string;
  endpoint_url: string;
  token: string;
};
export type PushResponse = {
  ok: boolean;
};
export type PushUnregister = {
  device_id: string;
};
export type SettlementState = "settled" | "waiting_for_dependencies" | "waiting_for_input";
export type ThreadContextAction = "clear_and_restore" | "clear_context";
export type ThreadContextRequest = {
  action: ThreadContextAction;
};
export type ThreadContextResponse = {
  action: ThreadContextAction;
  bookmark_sha256?: string | null;
  run_id?: string | null;
  schema_version: number;
  thread_key: string;
};
export type ThreadLifecycleCacheImpact = {
  cold_rebuild_tokens: number;
  prefix_bust_tokens: number;
  read_multiplier: number;
  write_multiplier: number;
};
export type ThreadLifecycleCosts = {
  cache_impact: ThreadLifecycleCacheImpact;
  clear_restore_effective_tokens: number;
  compact_effective_tokens: number;
  drift_score: number;
  estimated_savings_pct: number;
  estimated_savings_tokens: number;
};
export type ThreadLifecycleDecision = "compact" | "clear_bookmark_restore" | "defer";
export type ThreadLifecycleEvaluation = {
  cost_comparison: ThreadLifecycleCosts;
  decision: ThreadLifecycleDecision;
  hard_clear_tokens: number;
  ideal_trigger_tokens: number;
  next_armed: boolean;
  rearm_tokens: number;
  reason_codes: Array<string>;
  require_bookmark_verified: boolean;
  trigger_hit: boolean;
};
export type ThreadLifecycleObservation = {
  active_multi_file_diff?: boolean;
  active_uncommitted_edit?: boolean;
  avg_turn_growth_tokens?: number;
  bookmark_tokens?: number;
  bookmark_unavailable?: boolean;
  cache_state?: string;
  cache_ttl_seconds?: number | null;
  compact_mutates_prefix?: boolean;
  context_window: number;
  current_tokens: number;
  effort?: string | null;
  horizon_turns?: number;
  live_subagent_wait?: boolean;
  max_compactions_before_clear?: number;
  mid_tool_chain?: boolean;
  model: string;
  prefix_tokens?: number;
  provider: string;
  stale_turn_ratio?: number;
  summary_tokens?: number;
  task_handoff_complete?: boolean;
  task_profile?: string;
  tool_output_bloat_ratio?: number;
};
export type TraceDeletedResponse = {
  deleted: number;
  schema_version: number;
};
export type TraceDetailResponse = {
  duration_ms?: number | null;
  finished_at?: number | null;
  has_more: boolean;
  host: string;
  id: number;
  limit: number;
  offset: number;
  output_bytes?: number | null;
  output_chunk: string;
  run_id: string;
  schema_version: number;
  started_at?: number | null;
  state: string;
  thread_id: string;
  tool_name: string;
  total_bytes?: number | null;
};
export type TraceListResponse = {
  next_before_id?: number | null;
  schema_version: number;
  traces: Array<TraceSummaryRow>;
};
export type TracePolicyResponse = {
  policy: TraceRetentionPolicy;
  removed: number;
  schema_version: number;
};
export type TraceRetentionPolicy = {
  enabled: boolean;
  max_bytes: number;
  retention_days: number;
};
export type TraceSummaryRow = {
  duration_ms?: number | null;
  finished_at?: number | null;
  host: string;
  id: number;
  output_bytes?: number | null;
  run_id: string;
  started_at?: number | null;
  state: string;
  thread_id: string;
  tool_name: string;
};
export type TurnDependency = {
  created_at: string;
  dep_id: string;
  dep_kind: DependencyKind;
  parent_prompt_id: string;
  parent_thread_id: string;
  status: DependencyStatus;
  updated_at: string;
};
export type TurnEvent = {
  created_at: string;
  kind: TurnEventKind;
  payload?: TurnEventPayload | null;
  prompt_id?: string | null;
  seq: number;
  thread_id?: string | null;
};
export type TurnEventKind = "accepted" | "running" | "completed" | "failed" | "cancelled" | "interrupted" | "continuation_scheduled" | "continuation_halted";
export type TurnEventPayload = {
  consecutive_restarts?: number | null;
  error?: string | null;
  provider?: string | null;
  quota_pct?: number | null;
  reason?: string | null;
};
export type TurnEventsResponse = {
  events: Array<TurnEvent>;
  has_more: boolean;
  next_after_seq: number;
  ok: boolean;
  schema_version: number;
};
export type TurnSettlementResponse = {
  can_settle: boolean;
  dependencies: Array<TurnDependency>;
  ok: boolean;
  prompt_id?: string | null;
  schema_version: number;
  state: SettlementState;
  thread_id: string;
  truncated: boolean;
  waiting_runtime_requests: Array<string>;
};
export type WorkspaceFileResponse = {
  binary: boolean;
  content: string;
  mime: string | null;
  ok: true;
  path: string;
  root: string;
  schema_version: number;
  size: number;
  size_bytes: number;
  truncated: boolean;
};
