// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type { ErrorDetail } from "./v1-contract";
export type AckMessageRequest = Record<string, never>;
export type AckMessageResponse = {
  already_acked: boolean;
  message: MessageEnvelope;
  schema_version: number;
};
export type MessageEnvelope = {
  body: string;
  dedupe_key?: string | null;
  from: string;
  id: string;
  kind: MessageKind;
  ml_tainted?: boolean;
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
