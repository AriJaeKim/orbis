// GENERATED â€” DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type { ErrorDetail } from "./v1-contract";
export type AckMessageRequest = Record<string, never>;
export type AckMessageResponse = {
  already_acked: boolean;
  message: MessageEnvelope;
  schema_version: number;
};
export type DeadTarget = {
  code: DeliveryCode;
  first_seen_ms: number;
  last_checked_ms: number;
  target: string;
};
export type DeadTargetsClearRequest = {
  target?: string | null;
};
export type DeadTargetsClearResponse = {
  cleared: number;
  schema_version: number;
};
export type DeadTargetsResponse = {
  ledger: DeliveryLedgerStatus;
  schema_version: number;
  targets?: Array<DeadTarget> | null;
};
export type DeliveriesResponse = {
  counts: DeliveryCounts;
  deliveries: Array<DeliveryRecord>;
  ledger: DeliveryLedgerStatus;
  next_before?: number | null;
  schema_version: number;
};
export type DeliveryActionResponse = {
  delivery: DeliveryRecord;
  schema_version: number;
};
export type DeliveryCode =
  | "offline"
  | "waiting_for_answer"
  | "not_authorized"
  | "thread_archived"
  | "thread_deleted"
  | "project_archived"
  | "project_deleted"
  | "restricted"
  | "not_sendable"
  | "request_conflict"
  | "unconfirmed"
  | "send_failed"
  | "owner_lost"
  | "auth_hold"
  | "expired"
  | "message_gone"
  | "discarded"
  | "superseded";
export type DeliveryCounts = {
  attempting?: number | null;
  cancelled?: number | null;
  dead_letter?: number | null;
  delivered?: number | null;
  pending?: number | null;
  retry_wait?: number | null;
  unconfirmed?: number | null;
};
export type DeliveryDiscardRequest = Record<string, never>;
export type DeliveryHold = {
  provider: string;
  reason: DeliveryHoldReason;
  target: string;
  until_ms: number;
};
export type DeliveryHoldReason = "authentication" | "billing";
export type DeliveryLedgerStatus = "ok" | "unavailable";
export type DeliveryRecord = {
  attempts: number;
  created_ms: number;
  generation: number;
  id: string;
  last_code?: DeliveryCode | null;
  message_id: string;
  next_attempt_ms?: number | null;
  possible_duplicate: boolean;
  seq: number;
  state: DeliveryState;
  target: string;
  transport: string;
  updated_ms: number;
};
export type DeliveryReplayRequest = {
  accept_possible_duplicate?: boolean;
};
export type DeliveryState = "pending" | "attempting" | "retry_wait" | "unconfirmed" | "delivered" | "dead_letter" | "cancelled";
export type LoopGuardResponse = {
  holds?: Array<DeliveryHold> | null;
  ledger: DeliveryLedgerStatus;
  schema_version: number;
  settings?: LoopGuardSettings | null;
};
export type LoopGuardSettings = {
  auth_hold_s: number;
  chain_window_s: number;
  max_chain_hops: number;
  max_identical_payloads: number;
  repeat_window_s: number;
};
export type MessageEnvelope = {
  body: string;
  dedupe_key?: string | null;
  delivery_stopped?: boolean;
  from: string;
  id: string;
  kind: MessageKind;
  ml_tainted?: boolean;
  operator_originated?: boolean;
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
export type MessageUrgency = "queue" | "steer" | "urgent";
export type PollMessagesResponse = {
  discarded_through: number;
  has_more: boolean;
  latest_sequence: number;
  messages: Array<MessageEnvelope>;
  next_since: number;
  schema_version: number;
};
export type RefusedMessageResponse = {
  error: ErrorDetail;
  receipt: MessageEnvelope;
  schema_version: number;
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
