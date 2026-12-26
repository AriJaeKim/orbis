import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import {
  browserDaemonFetchJson, DAEMON_API_SCHEMA_VERSION, isValidResourceId, shouldUseBrowserDaemonTransport,
} from "./browserDaemonTransport";
import { isObj } from "./daemonValues";
import { V1_ROUTES } from "./generated/v1-client";

const MAX_AUTO_CHARS = 160;
const MAX_MESSAGE_BYTES = 4096;
const MAX_BODY_BYTES = 8192;
const MAX_QUEUED_STEERS = 16;

/** The composer may also request history recovery without sending its draft. */
export type SendMode = "steer" | "queue" | { refreshReceipt: string };

/** Auto only. An explicit steer can be longer or span multiple lines. */
export function shouldSteer(text: string, hasAttachments: boolean): boolean {
  // A code point takes at most two UTF-16 units. Avoid splitting large pastes.
  return !hasAttachments && text.length <= MAX_AUTO_CHARS * 2
    && text.trim().length > 0 && !/[\r\n\u0085\u2028\u2029]/u.test(text)
    && Array.from(text).length <= MAX_AUTO_CHARS;
}

/** "steered" only when the runner acknowledged it mid-turn. "queued" is accepted but may not be read yet. */
export interface SteerReceipt {
  status: "steered" | "queued";
  threadId: string;
  requestId: string;
  steerId: string;
  queuedCount: number;
}

const errors = {
  invalid_input: "Check the thread, request ID and message size.",
  idle: "The turn has ended. Send as a new turn.",
  mismatch: "A different turn is active. The follow-up was not queued.",
  busy: "The daemon is busy. Wait before trying again.",
  conflict: "This request ID was already used. Check the thread before resending.",
  queue: "The steer queue is full or unavailable.",
  stopped: "Emergency stop is on. Message not sent.",
  stop_unknown: "Orbis could not check the emergency stop. Message not sent.",
  unauthorized: "The daemon refused this session.",
  malformed: "Invalid steer receipt. Check the thread before resending.",
  delivery_unknown: "Delivery is unknown. Check the thread before resending.",
};
export type SteerErrorCode = keyof typeof errors;

export class SteerError extends Error {
  readonly deliveryUnknown: boolean;

  constructor(readonly code: SteerErrorCode) {
    super(errors[code]);
    this.name = "SteerError";
    this.deliveryUnknown = code === "malformed" || code === "delivery_unknown" || code === "conflict";
  }
}

function classify(error: unknown): SteerErrorCode {
  if (!isObj(error)) return "delivery_unknown";
  switch (error.code) {
    case "invalid_input": case "unauthorized": return error.code;
    case "malformed_response": case "schema_mismatch": case "response_too_large": return "malformed";
    case "http_error":
      switch (error.daemon_code) {
        case "thread_idle": case "run_finished": return "idle";
        case "steer_turn_mismatch": return "mismatch";
        case "thread_prompt_already_running":
        case "prompt_busy": case "thread_busy": case "harness_busy":
        case "rate_limited": case "too_many_requests": return "busy";
        case "duplicate_request_id": case "client_request_id_conflict": return "conflict";
        case "estop_active": return "stopped";
        case "estop_unavailable": return "stop_unknown";
        case "steer_queue_full": case "steer_queue_unavailable": case "steer_store_unavailable": return "queue";
        case "invalid_request": case "invalid_request_id": case "invalid_id":
        case "empty_steer": case "invalid_steer": case "payload_too_large": return "invalid_input";
      }
  }
  return "delivery_unknown";
}

/** Use one stable requestId per logical send. Reject idle targets and never replay an ambiguous POST.
 * Throws SteerError. A conflict can reflect an earlier successful submission. */
export async function steerThread(
  threadId: string, message: string, requestId: string, expectedRequestId?: string,
): Promise<SteerReceipt> {
  // Bind to the prompt's client_request_id when supplied. Never retry without it.
  const binding = expectedRequestId === undefined ? {} : { expectedRequestId };
  // The steer route accepts thread-output IDs (including T3 namespaced IDs).
  const body = { thread_id: threadId, message, requestId, whenIdle: "reject", ...binding };
  const utf8 = new TextEncoder();
  if (typeof threadId !== "string" || !/^[a-zA-Z0-9:_.-]{1,128}$/.test(threadId)
    || threadId === "." || threadId.includes("..")
    || typeof requestId !== "string" || !isValidResourceId(requestId)
    || (expectedRequestId !== undefined && (typeof expectedRequestId !== "string"
      || !/^[a-zA-Z0-9._-]{1,128}$/.test(expectedRequestId)))
    || typeof message !== "string" || message.length > MAX_BODY_BYTES || !message.trim() || message.includes("\0")
    || utf8.encode(message.trim()).length > MAX_MESSAGE_BYTES
    || utf8.encode(JSON.stringify(body)).length > MAX_BODY_BYTES) {
    throw new SteerError("invalid_input");
  }

  let raw: unknown;
  try {
    raw = shouldUseBrowserDaemonTransport(isLiveTauri())
      ? await browserDaemonFetchJson({ method: "POST", path: V1_ROUTES.postPrompt + "/steer", body })
      : await invoke<unknown>("daemon_steer_thread", { threadId, message, requestId, ...binding });
  } catch (error) {
    throw new SteerError(classify(error));
  }

  // A daemon without delivered_mode never confirmed a mid-turn delivery.
  const status = isObj(raw) ? raw.delivered_mode ?? "queued" : undefined;
  if (!isObj(raw) || (status !== "steered" && status !== "queued") || raw.schema_version !== DAEMON_API_SCHEMA_VERSION || raw.ok !== true
    || raw.delivery !== "active_turn" || raw.target_active !== true
    || typeof raw.queued_count !== "number" || !Number.isSafeInteger(raw.queued_count)
    || raw.queued_count < 1 || raw.queued_count > MAX_QUEUED_STEERS
    || !isObj(raw.steer) || raw.steer.target_id !== threadId || raw.steer.requestId !== requestId
    || raw.steer.status !== "waiting" || typeof raw.steer.id !== "string"
    || !/^steer_.+/.test(raw.steer.id) || !isValidResourceId(raw.steer.id)) {
    throw new SteerError("malformed");
  }
  return { status, threadId, requestId, steerId: raw.steer.id, queuedCount: raw.queued_count };
}
