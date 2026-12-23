// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type AuthorProvider = "claude" | "codex" | "antigravity" | "gemini" | "agy" | "bonsai" | "qwen4";
export type CapabilityGrant = {
  delegate?: boolean;
  edit?: boolean;
  merge?: boolean;
  publish?: boolean;
  read?: boolean;
  test?: boolean;
};
export type CheckStatus = "passed" | "failed" | "skipped";
export type Delegate = {
  capability_grant?: CapabilityGrant | null;
  checkpoint?: DelegateCheckpoint | null;
  delegation_depth?: number | null;
  error?: string | null;
  execution_role?: ExecutionRole;
  exit_code?: number | null;
  host_name?: string | null;
  id: string;
  model: string;
  parent_run_id?: string | null;
  parent_thread_id: string;
  peer_receipt?: PeerReceipt | null;
  provider: string;
  remote_id?: string | null;
  restart_continuation?: unknown;
  result_receipt?: ResultReceipt | null;
  root_task_id?: string | null;
  seat_id?: string | null;
  state: string;
  summary?: string | null;
  target_node?: string | null;
  task_packet?: TaskPacket | null;
  transcript?: string | null;
  truncated?: boolean | null;
  updated_at: string;
  worktree?: string | null;
};
export type DelegateCheckpoint = {
  checkpoint_sequence?: number | null;
  checkpoint_tokens?: number | null;
  continued_from?: string | null;
  latest_checkpoint_path?: string | null;
  relaunch_count: number;
  relaunched_as?: string | null;
  terminal_reason?: string | null;
};
export type DelegateRequest = {
  author_provider?: AuthorProvider | null;
  base_branch?: string | null;
  batch_group_id?: string | null;
  batch_size?: number | null;
  capability_grant?: CapabilityGrant | null;
  client_request_id?: string;
  effort?: string | null;
  execution_role?: ExecutionRole | null;
  id?: string | null;
  isolation?: string | null;
  model?: string | null;
  output_schema?: unknown;
  parent_run_id?: string | null;
  parent_thread_id: string;
  permission_mode?: PermissionMode;
  prompt: string;
  prompt_context?: string | null;
  provider: string;
  remote_project_id?: string | null;
  repo_path?: string | null;
  required_capabilities?: Array<string>;
  reviewer_family?: AuthorProvider | null;
  risk_level?: RiskLevel | null;
  scope_size?: ScopeSize | null;
  seat_id?: string | null;
  target_node?: string | null;
  task_kind?: DispatchTaskKind | null;
  task_packet?: TaskPacket | null;
  text_only?: boolean | null;
  touched_paths?: Array<string> | null;
  touches_ml?: boolean | null;
  worktree?: string | null;
};
export type DelegateResponse = {
  command_plan?: unknown;
  delegate: Delegate;
  isolation?: unknown;
  routing?: DelegateRouting | null;
  routing_reason?: string | null;
  schema_version: number;
  target_node?: string | null;
};
export type DelegateRouting = {
  effort?: string | null;
  fallbacks_attempted: Array<string>;
  mode: string;
  model: string;
  provider: string;
  reason: string;
  target_node: string;
};
export type DelegatesResponse = {
  delegates: Array<Delegate>;
  schema_version: number;
};
export type DispatchTaskKind = "review" | "blind_review" | "implementation" | "fix" | "mechanical" | "research" | "verification";
export type ExecutionRole = "orchestrator" | "worker";
export type PeerReceipt = {
  duration_ms?: number | null;
  status: ReceiptStatus;
  summary: string;
};
export type PermissionMode = "read_only" | "supervised" | "auto_accept_edits" | "auto" | "full_access";
export type ReceiptCheck = {
  detail?: string | null;
  name: string;
  status: CheckStatus;
};
export type ReceiptStatus = "completed" | "partial" | "blocked" | "failed";
export type ResultReceipt = {
  attempt: number;
  blockers?: Array<string>;
  changed_paths?: Array<string>;
  checks?: Array<ReceiptCheck>;
  duration_ms?: number | null;
  effort?: string | null;
  evidence_refs?: Array<string>;
  head_sha?: string | null;
  model?: string | null;
  provider?: string | null;
  status: ReceiptStatus;
  summary: string;
  task_id: string;
  unverified?: Array<string>;
  version: number;
};
export type RiskLevel = "low" | "medium" | "high";
export type ScopeSize = "small" | "medium" | "large";
export type TaskBudget = {
  max_attempts?: number;
  timeout_seconds?: number;
};
export type TaskConstraints = {
  capabilities?: CapabilityGrant;
  delegate?: boolean;
  isolation?: TaskIsolation;
  publish?: boolean;
};
export type TaskIsolation = "none" | "worktree";
export type TaskKind = "implement" | "review" | "research" | "test" | "fix";
export type TaskPacket = {
  acceptance?: Array<string>;
  budget?: TaskBudget;
  constraints?: TaskConstraints;
  evidence_refs?: Array<string>;
  objective: string;
  scope?: TaskScope;
  task_id: string;
  task_kind?: TaskKind;
  version: number;
  worker_role?: ExecutionRole;
};
export type TaskScope = {
  base_sha?: string | null;
  project?: string | null;
  write_paths?: Array<string>;
};
