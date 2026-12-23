// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type DependencyKind = "child_delegate" | "runtime_request" | "pr_watch";
export type DependencyStatus = "pending" | "delivered" | "consumed" | "cancelled" | "lost";
export type SettlementState = "settled" | "waiting_for_dependencies" | "waiting_for_input";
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
