// GENERATED â€” DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type ApprovalAnswer = {
  kind: "single";
  option_id: string;
  question_id: string;
} | {
  kind: "multiple";
  option_ids: Array<string>;
  question_id: string;
} | {
  kind: "text";
  question_id: string;
  text: string;
};
export type ApprovalAvailability = "ok" | "offline" | "unsupported" | "unavailable" | "needs_enrollment";
export type ApprovalBody = {
  action: string;
  allowed: Array<ApprovalChoice>;
  effect: string;
  kind: "approval";
  scope: string;
  target: string;
  title: string;
} | {
  kind: "question";
  questions: Array<ApprovalQuestion>;
} | {
  delivery: ApprovalExternalDelivery;
  hint: string;
  kind: "secret";
  label: string;
};
export type ApprovalCard = {
  action_sha256: string;
  body: ApprovalBody;
  expires_at?: string | null;
  id: string;
  project_id: string;
  requested_at: string;
  requested_by: string;
  revision: string;
  run_id: string;
  state: ApprovalCardState;
  thread_id: string;
};
export type ApprovalCardState = "pending" | "sending" | "recorded" | "unconfirmed" | "unavailable";
export type ApprovalCheckInput = {
  action_sha256: string;
  attemptId: string;
  revision: string;
};
export type ApprovalChoice = "accept" | "decline" | "cancel";
export type ApprovalDecision = "approve" | "reject" | "expire";
export type ApprovalDelivery = "file" | "token";
export type ApprovalExternalDelivery = "t3_only";
export type ApprovalInputMode = "single" | "multiple" | "text";
export type ApprovalOption = {
  description: string;
  id: string;
  label: string;
};
export type ApprovalOutcome = "recorded" | "sending" | "unconfirmed" | "resolved_elsewhere" | "unknown";
export type ApprovalQuestion = {
  allow_text: boolean;
  id: string;
  mode: ApprovalInputMode;
  options: Array<ApprovalOption>;
  required: boolean;
  text: string;
};
export type ApprovalReceipt = {
  action_sha256: string;
  attemptId: string;
  id: string;
  ok: boolean;
  revision: string;
  schema_version: number;
  sequence?: string | null;
  status: ApprovalOutcome;
};
export type ApprovalReply = {
  decision: ApprovalChoice;
  feedback?: string | null;
  kind: "approval";
} | {
  answers: Array<ApprovalAnswer>;
  kind: "question";
};
export type ApprovalRespondInput = {
  action_sha256: string;
  attemptId: string;
  reply: ApprovalReply;
  revision: string;
};
export type ApprovalSecretCancel = Record<string, never>;
export type ApprovalSecretMetadata = {
  created_at: string;
  delivery: ApprovalDelivery;
  expires_at: string;
  hint: string;
  label: string;
  request_id: string;
  run_id?: string | null;
  thread_id?: string | null;
};
export type ApprovalSecretReceipt = {
  delivery?: ApprovalDelivery | null;
  ok: boolean;
  request_id: string;
  schema_version: number;
  status: ApprovalSecretStatus;
};
export type ApprovalSecretStatus = "submitted" | "cancelled";
export type ApprovalSecretSubmit = {
  value: string;
};
export type ApprovalSecretsResponse = {
  count: number;
  ok: boolean;
  pending: Array<ApprovalSecretMetadata>;
  schema_version: number;
};
export type ApprovalSection = {
  items: Array<ApprovalCard>;
  status: ApprovalAvailability;
  truncated: boolean;
};
export type ApprovalsResponse = {
  count: number;
  ok: boolean;
  pending: Array<PendingApproval>;
  schema_version: number;
  t3?: ApprovalSection | null;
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
