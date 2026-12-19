// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type ApprovalDecision = "approve" | "reject" | "expire";
export type ApprovalsResponse = {
  count: number;
  ok: boolean;
  pending: Array<PendingApproval>;
  schema_version: number;
};
export type DecisionInput = {
  action_sha256?: string | null;
  actor: string;
  attemptId: string;
  decision: ApprovalDecision;
  note?: string | null;
  response?: string | null;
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
export type PendingApproval = {
  action_sha256?: string | null;
  category: string;
  expires_at?: string | null;
  id: string;
  kind?: RuntimeRequestKind | null;
  prompt_id?: string | null;
  requested_at: string;
  requested_by: string;
  revision: string;
  risk: string;
  run_id?: string | null;
  state?: string | null;
  summary: string;
  thread_id?: string | null;
  title: string;
};
export type RuntimeRequestCancel = {
  reason: string;
};
export type RuntimeRequestConsume = {
  action_sha256?: string | null;
  prompt_id?: string | null;
  run_id?: string | null;
};
export type RuntimeRequestInput = {
  action_sha256?: string | null;
  category: string;
  kind: RuntimeRequestKind;
  prompt_id?: string | null;
  requested_by: string;
  risk: string;
  run_id?: string | null;
  summary?: string;
  thread_id?: string | null;
  title: string;
  ttl_seconds?: number | null;
};
export type RuntimeRequestKind = "approval" | "clarification" | "plan_decision";
export type RuntimeRequestResponse = {
  decision?: ApprovalDecision | null;
  ok: boolean;
  request: PendingApproval;
  response?: string | null;
  schema_version: number;
};
export type RuntimeRequestsResponse = {
  count: number;
  ok: boolean;
  requests: Array<PendingApproval>;
  schema_version: number;
};
